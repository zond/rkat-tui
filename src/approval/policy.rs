//! Tier classification: decides, without any LLM call, whether a tool call is
//! denied by a user rule (Tier 0), always allowed (Tier 1), an in-project edit
//! (Tier 2), a write to a protected path the user must answer for
//! ([`Tier::AskUser`]), or must be reviewed by the classifier (Tier 3).
//!
//! # The tiers and the OS confinement
//!
//! The tiers do not change with `--confinement`: the sandbox is defense in
//! depth under the gate, not a reason to review less. What the shell's
//! confinement ([`crate::bootstrap::confinement`]) already contains, for a
//! Tier-3 shell command the classifier allows (or wrongly allows):
//!
//! - **Writes outside the workspace** (`rm -rf ~/…`, editing `~/.bashrc`,
//!   `~/.ssh`, `/etc`): refused by the backend in `workspace` and `strict`
//!   mode, except in the temp dir, the Cargo home and the user cache dir,
//!   which the workspace mode grants.
//! - **Reading secrets outside the workspace** (`~/.aws`, browser
//!   profiles, the credential store): not visible to the process at all;
//!   only the workspace, the granted extras and the platform baseline are.
//!   `~/.ssh` is the exception the user's `sandbox.ssh_keys` makes (on by
//!   default, read-only): a default read grant, so a file tool's read of
//!   a key there is still reviewed (it is not a directory the user named)
//!   and the classifier's D4 holds for the shell's.
//! - **Exfiltration and downloads** (`curl … | sh`, posting files to a
//!   remote host): contained only in `strict` mode, which denies IP network
//!   access; the default `workspace` mode keeps the network so `cargo fetch`
//!   works, so the classifier remains the only guard there.
//! - **Lingering processes** (`nohup`, daemons): every shell launch runs in
//!   durable process custody, so an interrupted or crashed run's processes
//!   are stopped, whatever the mode.
//!
//! Not contained by any mode: anything inside the workspace (deleting the
//! project, rewriting git history, editing `.rkat/` state; protected paths
//! keep Tier 2 off them and put file-tool writes to them to the user, and on Linux the backend has no deny lists), and
//! everything the model does through the network in `workspace` mode.
//!
//! The file tools are held apart from the shell: `write_file`, `edit_file`
//! and the engine's `blob_save_file` meet the sealed paths at Tier 0
//! ([`crate::paths::SEALED_PATTERNS`]: every `.rkat` and `.git` in the
//! workspace, the realm and the config directory wherever they lie), and
//! the engine's own file tools refuse `.rkat` at any depth and the state
//! `bootstrap` declares to the factory a second time, whatever the gate
//! decided.

use super::catalog::{ToolFamily, ToolOrigin};
use super::rules::{RuleId, RuleSet};
use super::shell;
use crate::memory::{NOTE_FORGET, NOTE_LIST, NOTE_READ, NOTE_SAVE, Scope, slug};
use crate::paths::ProjectRoot;
use crate::tools::{EDIT_FILE, GLOB, GREP, READ_FILE, WRITE_FILE};
use meerkat_core::ToolMutationClass;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use std::fmt;

/// Policy tier, first match wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Tier 0: this user deny rule matched.
    UserDeny(RuleId),
    /// Tier 0: a file tool targets a sealed path (the gate's own `.rkat/`
    /// state, the realm and user config directories, or a git directory
    /// governing the project, inside it or not; see
    /// [`crate::paths::ResolvedPath::sealed`]), or the call is to a builtin
    /// every session's tool policy withholds ([`TUI_OWNED_BUILTINS`]);
    /// denied before any rule or classifier.
    Sealed,
    /// Tier 0: a call that cannot be served here (`no_action` where the
    /// user waits for an answer, a message to an agent whose daemon is not
    /// running), refused with what to do instead before any rule or
    /// classifier.
    Unavailable,
    /// Tier 1: read-only builtin, in-project read, allowlisted shell, or narrow allow rule.
    AlwaysAllow,
    /// Tier 2: write/edit/patch where every target is inside the project and unprotected.
    InProjectEdit,
    /// Between tiers 2 and 3: a write/edit/patch with a protected target
    /// inside the project ([`crate::paths::PROTECTED_PATTERNS`]: secrets,
    /// build scripts, toolchain and agent configuration). The classifier is
    /// never asked; the human is, every time, unless a user rule decides.
    AskUser,
    /// Tier 3: needs classifier review.
    Classifier,
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UserDeny(_) => "user deny rule",
            Self::Sealed => "sealed",
            Self::Unavailable => "unavailable",
            Self::AlwaysAllow => "always allow",
            Self::InProjectEdit => "in-project edit",
            Self::AskUser => "ask the user",
            Self::Classifier => "classifier",
        })
    }
}

/// Who made the final call on an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decider {
    /// Static policy (tiers 0–2, user rules, auto mode disabled).
    Policy,
    /// The LLM classifier (including cached allows).
    Classifier,
    /// The human, via escalation.
    Human,
}

/// Compact verdict record for the UI and the approval transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum VerdictSummary {
    Allowed {
        tier: Tier,
        /// Who allowed it.
        by: Decider,
    },
    Denied {
        tier: Tier,
        /// Who denied it.
        by: Decider,
    },
}

impl VerdictSummary {
    pub fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed { .. })
    }
}

/// Builtins every member and helper is denied through its tool access policy: the
/// TUI owns model switching (`/model`, the picker) and file writes (its own
/// diff-reporting file tools, gated by the approval policy).
pub const TUI_OWNED_BUILTINS: [&str; 2] = ["brain_swap", "apply_patch"];

/// The shell's job controls: list, read and cancel the caller's own
/// background jobs (`shell` with `background`). The engine answers each for
/// the calling session's own jobs only (a job of another session reads as
/// an id never submitted), so they are free at the gate
/// ([`ActionKind::ShellJob`]): what starting a job runs was judged when its
/// `shell` call was, exactly as the same command in the foreground.
pub const SHELL_JOB_TOOLS: [&str; 3] = ["shell_jobs", "shell_job_status", "shell_job_cancel"];

/// Whether the daemon's shell runs background jobs (`shell` with
/// `background` and the [`SHELL_JOB_TOOLS`]): decided once from the
/// shell's confinement
/// (`crate::bootstrap::confinement::ConfinementPlan::background_jobs`),
/// held by the approval engine
/// (`crate::approval::engine::ApprovalEngine::background_jobs`), and read
/// from there by the gate, every member's tool access policy, the tool
/// texts and the agents' instructions.
///
/// Meerkat 0.9.21 takes every value of the shell's configured environment
/// for credential material: a background command or its standard input
/// holding one is refused, and the values are replaced in the job's
/// output. A confined shell's environment is the curated set rkat-tui
/// passes (`HOME`, `LANG`, `GIT_CONFIG_VALUE_0=false`, ...), so under the
/// sandbox almost no background command would start, and the engine's
/// refusal would speak of credentials (`docs/evidence.md`, "Background
/// shell jobs on Meerkat 0.9.21").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundJobs {
    /// The shell is unconfined (`--no-confinement`,
    /// `--confinement=external`): its environment configures only the
    /// scratch variables, and an agent may start background jobs.
    Offered,
    /// The shell is confined: no member is offered the job controls, and
    /// a background call is refused with what to do instead
    /// (`crate::approval::engine::BACKGROUND_SANDBOXED`).
    Sandboxed,
}

impl BackgroundJobs {
    /// Whether the agents may start background jobs.
    #[must_use]
    pub fn offered(self) -> bool {
        self == Self::Offered
    }

    /// The tools every member's tool access policy withholds for it: the
    /// [`SHELL_JOB_TOOLS`] under the sandbox, none unconfined.
    #[must_use]
    pub fn withheld(self) -> &'static [&'static str] {
        match self {
            Self::Offered => &[],
            Self::Sandboxed => &SHELL_JOB_TOOLS,
        }
    }
}

/// Builtins that only read state or manage the agent's own bookkeeping.
///
/// Every upstream builtin is here, in [`REVIEWED_BUILTINS`] or in
/// [`TUI_OWNED_BUILTINS`] (withheld, so sealed at the gate);
/// `upstream_builtins_are_all_classified`
/// pins the upstream families, and the `builtin_tiers` integration test
/// every tool a real session offers the model.
pub const READ_ONLY_BUILTINS: &[&str] = &[
    "task_create",
    "task_get",
    "task_list",
    "task_update",
    "datetime",
    "view_image",
    "wait",
    "blob_inspect",
    "browse_skills",
    "load_skill",
    "skill_list_resources",
    "skill_read_resource",
    // Native semantic memory (`AgentFactory::memory`): searches the
    // session's own compacted history.
    "memory_search",
    // Mob queries (see [`crate::mobs`]).
    "mob_list",
    "mob_list_members",
    "mob_check_member",
    "mob_profile_get",
    "mob_profile_list",
    "mob_profile_list_sources",
    // A member's inbox, one input's cause and its load (Meerkat 0.9.20):
    // reads of what the mob holds, admitted as `mob_check_member` is (a
    // member the caller owns or manages); they send nothing and wake no
    // one. They come with the mob tools, where those are offered.
    "mob_member_inbox",
    "mob_member_input_cause",
    "mob_member_load",
    // Ends the agent's turn with a typed declaration that it takes no
    // action (Meerkat 0.9.20): nothing outside the session changes. The
    // gate refuses it in a run the user's words reached
    // (`ApprovalEngine::no_action_refusal`); helpers are not offered it
    // ([`HELPER_WITHHELD`]).
    meerkat_core::NO_ACTION_TOOL_NAME,
    // The agent's own structured handover across a compaction (Meerkat
    // 0.9.20): it writes only to the session's own record. Withheld from
    // every member until lukacf/meerkat#3507 ([`NOT_OFFERED_UNTIL_3507`]).
    meerkat_core::COMPACTION_HANDOVER_TOOL_NAME,
    // The member-scoped mob query a daemon member is offered (a member's
    // state; its own mob's roster is `contacts`').
    "member_status",
    // The engine's schedule queries (`meerkat_schedule_*`): what is
    // scheduled and what fired.
    "meerkat_schedule_get",
    "meerkat_schedule_list",
    "meerkat_schedule_occurrences",
    // The deferred tool catalog's control plane: a search reads the
    // catalog, a load makes a tool visible from the next model call. The
    // loaded tool's own calls pass this gate as that tool.
    meerkat_core::tool_catalog::TOOL_CATALOG_SEARCH_NAME,
    meerkat_core::tool_catalog::TOOL_CATALOG_LOAD_NAME,
];

/// Upstream builtins that act (or read outside the project) and so pass the
/// classifier unless a user rule decides them: the shell (its job controls
/// are [`SHELL_JOB_TOOLS`]), loading a file into a blob ([`BLOB_SAVE_FILE`] is judged as
/// the file write it is), skill functions, web search, image generation,
/// comms sends, councils and objective conclusions. The
/// mutating `mob_*` tools need review too (any `mob_*` not in
/// [`READ_ONLY_BUILTINS`]).
#[cfg(any(test, feature = "test-support"))]
pub const REVIEWED_BUILTINS: &[&str] = &[
    "shell",
    "blob_save_file",
    "blob_load_file",
    "skill_invoke_function",
    "web_search",
    "generate_image",
    "send_message",
    // Mob tools: a temporary council of helpers, and a member concluding
    // its kickoff objective.
    "council",
    "conclude_objective",
    // Schedules: each makes the agent (or the target it names) run later,
    // on its own, or changes when it does.
    "meerkat_schedule_create",
    "meerkat_schedule_update",
    "meerkat_schedule_pause",
    "meerkat_schedule_resume",
    "meerkat_schedule_delete",
];

/// The engine's builtin that writes a stored blob to a file. Classified as
/// a [`ActionKind::FileWrite`] of its destination, so the seals and the
/// protected paths judge it exactly like `write_file` of that path.
pub const BLOB_SAVE_FILE: &str = "blob_save_file";

/// The comms sends that name their recipient (`peer_id`): to another
/// agent of the workspace they are tier 1 (`ApprovalEngine`'s agent
/// peers), to anything else reviewed.
pub const AGENT_SEND_TOOLS: &[&str] = &["send_message"];

/// The engine's tools rkat-tui does not offer. Every member's tool access
/// policy denies them (`crate::mobs::customizer::tool_access_policy`: the
/// agents, every helper fresh or rebuilt, a member of a mob an agent
/// created; a fork carries its source's), so the engine refuses a call of
/// one before any dispatch, this gate's included ("Tool '…' is not allowed
/// by policy", or "Tool not found" where the tool's family is off).
///
/// - `delegate` blocks its caller until its helper is done; `fork_off`,
///   `spawn_member` and `spawn_many_members` start helpers that differ
///   by accident. `assign` (`crate::tools::assign`) starts every helper,
///   fresh or forked, single-use or kept; it forks through the engine's own
///   `fork_off` (`crate::daemon::deferral::ForkRoutes`).
/// - `send_request` and `send_response`: withdrawn while a session that
///   sent a peer request stopped for good when a response to it arrived
///   without a result (Meerkat 0.9.5 to 0.9.16; fixed in 0.9.17,
///   `docs/evidence.md`), and not brought back since: agents and helpers
///   ask and answer with `send_message`; no flow of the engine needs a
///   model to answer a request (the runtime answers its own).
/// - `peers` (helpers, agents and wires mixed, with no kind or state) and
///   `list_members` (its own mob's roster, without fresh kept helpers):
///   `contacts` (`crate::daemon::contacts`) lists everyone a member can
///   message, what each is and the `peer_id` `send_message` takes. A mob
///   an agent made with `mob_create` is listed with `mob_list_members`,
///   which stays.
/// - `reply_to_peer` (the owner's decision): one way to
///   answer is enough. Agents and helpers answer a message with
///   `send_message` to the sender's `peer_id` (`contacts`), a send the gate
///   can attribute to its recipient.
/// - `acknowledge_arrival` and `send_status` (Meerkat 0.9.20; the owner's
///   decision): a message needs no acknowledgement that sends nothing,
///   and whether a peer saw a message is what its answer says. The
///   engine's comms section that teaches them is not sent
///   ([`crate::daemon::comms_text`]).
/// - The member-scoped mob tools that act on a member's own mob, which
///   none of ours can use (`docs/evidence.md`, "The engine's tool texts in
///   our words"): `wire_members` and `unwire_members` (refused in the
///   workspace's mob; `connect_helpers` wires helpers), `retire_member`
///   and `force_cancel_member` (the engine admits them only on a member
///   the caller's own `fork_off` seated, so on a fork alone, which
///   `retire_helper` covers), and the flow tools `mob_list_flows`,
///   `mob_run_flow`, `mob_flow_status` and `mob_cancel_flow` (the
///   workspace's mob has no flows). `member_status` stays.
/// - `monitor_start` (offered beside `shell` from Meerkat 0.9.17): a
///   script run as a background job that can wake its session at a rate it
///   chooses and runs again after a restart. The gate's shell rules judge
///   a command, not a monitor's script and its wake-ups, and its frame
///   protocol is undocumented to the model; a background `shell` job, whose
///   end comes as one note, covers the long command.
pub const NOT_OFFERED: [&str; 20] = [
    "delegate",
    "fork_off",
    "spawn_member",
    "spawn_many_members",
    "send_request",
    "send_response",
    "peers",
    "list_members",
    "reply_to_peer",
    "acknowledge_arrival",
    "send_status",
    "wire_members",
    "unwire_members",
    "retire_member",
    "force_cancel_member",
    "mob_list_flows",
    "mob_run_flow",
    "mob_flow_status",
    "mob_cancel_flow",
    "monitor_start",
];

/// Engine tools withheld from every member, though classified
/// ([`READ_ONLY_BUILTINS`]), until lukacf/meerkat#3507 ships: a host
/// switch for the engine's near-compaction notice that keeps the tool.
///
/// `memory_handover` (Meerkat 0.9.20), the agent's own notes carried
/// across a compaction. Where a session's visible tools hold it, the
/// engine tells the agent, once per compaction cycle at three quarters of
/// its own threshold, to write its handover (`tell_compaction_is_near`),
/// and nothing public turns that notice off. The owner's choice is the
/// smart compaction alone (`crate::daemon::prepare`: the user's
/// instruction, at the user's level, the agent saying when it is ready),
/// so the tool is withheld, and withheld the notice is never given. When
/// #3507 ships the tool can be offered with the notice off.
pub const NOT_OFFERED_UNTIL_3507: [&str; 1] = [meerkat_core::COMPACTION_HANDOVER_TOOL_NAME];

/// Engine tools offered to the agents and withheld from every helper:
/// `no_action`, which ends a turn with no answer (a helper's run answers
/// its caller: the engine counts its task as the host's work, which
/// `no_action` may end, so a helper answers in prose), and the shell's job
/// controls ([`SHELL_JOB_TOOLS`]): a helper starts no background job
/// (`crate::approval::engine::BACKGROUND_HELPER`).
pub const HELPER_WITHHELD: [&str; 4] = [
    meerkat_core::NO_ACTION_TOOL_NAME,
    SHELL_JOB_TOOLS[0],
    SHELL_JOB_TOOLS[1],
    SHELL_JOB_TOOLS[2],
];

/// What a tool call does, as far as the policy is concerned.
///
/// Built by [`Action::parse`] from the call's raw arguments, deserialized
/// once into the tool's typed argument struct. A name counts as a builtin,
/// file or note tool only when the call's [`ToolOrigin`] says the session's
/// tool of that name comes from there ([`ToolFamily`]); anything else, and
/// any argument that does not parse, is [`ActionKind::Other`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionKind {
    /// `shell`, parsed with [`ShellArgs`] (a copy of the tool's own argument type).
    Shell {
        command: String,
        /// Optional working directory (relative to the project root).
        working_dir: Option<String>,
        /// Text the call writes to the command's standard input (a
        /// script for `sh -s` or `python3 -`, data for a filter): judged
        /// as part of what the call runs ([`Action::subjects`], the
        /// classifier's arguments), and a call with any is never Tier 1.
        stdin: Option<String>,
    },
    /// `read_file`.
    FileRead {
        /// Requested path.
        path: String,
    },
    /// `glob` / `grep`.
    Search {
        /// Search root (defaults to the project root).
        path: Option<String>,
        /// `glob`'s pattern, which can itself name a directory.
        pattern: Option<String>,
    },
    /// `write_file` / `edit_file`, and the engine's `blob_save_file`
    /// ([`BLOB_SAVE_FILE`]) on its destination.
    FileWrite {
        /// Every path the call may create, modify, delete or move to.
        paths: Vec<String>,
    },
    /// A builtin from [`READ_ONLY_BUILTINS`].
    ReadOnlyBuiltin,
    /// A builtin from [`TUI_OWNED_BUILTINS`]: every session's tool access
    /// policy withholds it, so a call that reaches the gate anyway is sealed.
    Withheld,
    /// A tool from [`SHELL_JOB_TOOLS`]: a list, read or cancel of the
    /// caller's own background jobs.
    ShellJob,
    /// `assign` or `connect_helpers`: starting or wiring the caller's own
    /// helpers, whose every call passes the caller's gate.
    Delegation,
    /// `web_fetch` ([`crate::tools::WEB_FETCH`]): one GET of `url`. Never
    /// tier 1: it changes nothing here, but the URL itself can carry data
    /// out, so it is reviewed like the other outbound tools (`web_search`,
    /// an MCP tool), in plan mode too (by auto mode's review with plan
    /// mode's rule added), an allow rule naming it included.
    WebFetch {
        /// The URL as the model sent it.
        url: String,
    },
    /// `note_list` / `note_read`.
    NoteRead,
    /// `note_save` / `note_forget` with a valid scope.
    NoteWrite {
        scope: Scope,
        /// Note name as supplied (rule subjects use its slug when valid).
        name: String,
    },
    /// Anything else, including foreign tools and malformed arguments.
    Other,
}

/// A parsed tool call.
#[derive(Debug, Clone)]
pub struct Action<'a> {
    pub name: &'a str,
    /// Raw arguments, exactly as the model sent them.
    pub args: &'a RawValue,
    /// Implementation family of the session's tool of this name.
    pub family: ToolFamily,
    /// Policy-relevant interpretation.
    pub kind: ActionKind,
    /// The tool is an MCP server's (its definition's provenance says so).
    pub mcp: bool,
    /// The tool declares that it mutates ([`ToolMutationClass::Mutating`]).
    pub declared_mutating: bool,
    /// The tool's own description, as its definition gives it.
    pub description: Option<String>,
}

/// Typed arguments of `read_file`.
#[derive(Deserialize)]
struct PathArgs {
    path: String,
}

/// Typed arguments of `glob` / `grep` (only the fields the policy reads).
#[derive(Deserialize)]
struct SearchArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    pattern: Option<String>,
}

/// Typed arguments of `web_fetch`.
#[derive(Deserialize)]
struct UrlArgs {
    url: String,
}

/// Typed arguments of `note_save` / `note_forget`.
#[derive(Deserialize)]
struct NoteArgs {
    scope: Scope,
    name: String,
}

fn typed<T: serde::de::DeserializeOwned>(args: &RawValue) -> Option<T> {
    serde_json::from_str(args.get()).ok()
}

impl<'a> Action<'a> {
    /// Interpret a call of `name` with raw `args`, whose session tool comes
    /// from `origin` (`None`: the session does not offer it, or its
    /// definitions could not be read). Malformed arguments, foreign tools
    /// and a declared mutation class that contradicts a read-only family
    /// yield [`ActionKind::Other`], which always reaches the classifier.
    pub fn parse(name: &'a str, args: &'a RawValue, origin: Option<&ToolOrigin>) -> Self {
        let family = origin.map_or(ToolFamily::Foreign, ToolOrigin::family);
        let mutation = origin.map_or(ToolMutationClass::Unknown, |o| o.mutation);
        let kind = Self::kind(name, args, family, mutation);
        let mcp = origin
            .and_then(|o| o.provenance.as_ref())
            .is_some_and(|p| p.kind == meerkat_core::ToolSourceKind::Mcp);
        Self {
            name,
            args,
            family,
            kind,
            mcp,
            declared_mutating: mutation == ToolMutationClass::Mutating,
            description: origin.and_then(|o| o.description.clone()),
        }
    }

    /// Whether the call starts or controls a background shell job: the
    /// engine's `shell` with `background` true, or one of the
    /// [`SHELL_JOB_TOOLS`]. Its tier is the same command's in the
    /// foreground (the job controls: free); only who may call it differs
    /// (`crate::approval::engine::BACKGROUND_HELPER`), and where
    /// ([`BackgroundJobs`], `crate::approval::engine::BACKGROUND_SANDBOXED`).
    #[must_use]
    pub fn is_background_job(&self) -> bool {
        match self.kind {
            ActionKind::ShellJob => true,
            ActionKind::Shell { .. } => {
                typed::<ShellArgs>(self.args).is_some_and(|args| args.background)
            }
            _ => false,
        }
    }

    fn kind(
        name: &str,
        args: &RawValue,
        family: ToolFamily,
        mutation: ToolMutationClass,
    ) -> ActionKind {
        let declared_mutating = mutation == ToolMutationClass::Mutating;
        match (family, name) {
            (ToolFamily::Native, "shell") => {
                typed::<ShellArgs>(args).map_or(ActionKind::Other, |input| ActionKind::Shell {
                    command: input.command,
                    working_dir: input.working_dir,
                    stdin: input.stdin,
                })
            }
            (ToolFamily::Native, n) if TUI_OWNED_BUILTINS.contains(&n) => ActionKind::Withheld,
            (ToolFamily::Native, n) if SHELL_JOB_TOOLS.contains(&n) => ActionKind::ShellJob,
            (ToolFamily::Native, n) if READ_ONLY_BUILTINS.contains(&n) && !declared_mutating => {
                ActionKind::ReadOnlyBuiltin
            }
            // The engine's blob save writes a file at `path`: every seal and
            // protected-path rule applies to it as to a `write_file` there.
            (ToolFamily::Native, BLOB_SAVE_FILE) => {
                typed::<PathArgs>(args).map_or(ActionKind::Other, |a| ActionKind::FileWrite {
                    paths: vec![a.path],
                })
            }
            // A watch changes nothing; what its events make the agent do
            // passes the gate as usual.
            (ToolFamily::Files, crate::tools::WATCH_PATHS | crate::tools::UNWATCH)
                if !declared_mutating =>
            {
                ActionKind::ReadOnlyBuiltin
            }
            // A search of the hidden tools only changes which tools the
            // agent's next request declares; each revealed tool's calls
            // pass this gate as that tool (`crate::daemon::deferral`).
            (ToolFamily::Files, crate::daemon::deferral::reveal::TOOL_SEARCH)
                if !declared_mutating =>
            {
                ActionKind::ReadOnlyBuiltin
            }
            // Asking for a compaction of the agent's own context changes
            // nothing in the workspace (`crate::daemon::prepare`).
            (ToolFamily::Files, crate::tools::COMPACT_READY) if !declared_mutating => {
                ActionKind::ReadOnlyBuiltin
            }
            // Starting a helper does nothing by itself: every call it makes
            // passes the caller's gate (`crate::daemon::assign`).
            (ToolFamily::Files, crate::tools::ASSIGN) => ActionKind::Delegation,
            // Wiring the caller's own helpers to each other only lets them
            // message each other; each message passes the sender's gate
            // (`crate::daemon::connect`).
            (ToolFamily::Files, crate::tools::CONNECT_HELPERS) => ActionKind::Delegation,
            // Retiring one of the caller's own helpers ends only what it
            // started (`crate::daemon::connect`).
            (ToolFamily::Files, crate::tools::RETIRE_HELPER) => ActionKind::Delegation,
            // Listing whom the caller can message reads the daemon's
            // state (`crate::daemon::contacts`).
            (ToolFamily::Files, crate::tools::CONTACTS) if !declared_mutating => {
                ActionKind::ReadOnlyBuiltin
            }
            // Pointing the user's side pane at a file: the daemon reads
            // only what `read_file` reads without a question, and shows it
            // to the user, never to the agent (`crate::daemon::preview`).
            (ToolFamily::Files, crate::tools::SHOW_FILE) if !declared_mutating => {
                ActionKind::ReadOnlyBuiltin
            }
            // Reading a skill of the agent's own inventory, through the
            // engine's skill runtime: no path, nothing written.
            (ToolFamily::Files, crate::tools::SKILL_READ) if !declared_mutating => {
                ActionKind::ReadOnlyBuiltin
            }
            // One GET of a URL: reviewed (the URL can carry data out), its
            // URL the subject a rule names.
            (ToolFamily::Files, crate::tools::WEB_FETCH) => typed::<UrlArgs>(args)
                .map_or(ActionKind::Other, |a| ActionKind::WebFetch { url: a.url }),
            (ToolFamily::Files, READ_FILE) if !declared_mutating => typed::<PathArgs>(args)
                .map_or(ActionKind::Other, |a| ActionKind::FileRead { path: a.path }),
            (ToolFamily::Files, GLOB | GREP) if !declared_mutating => typed::<SearchArgs>(args)
                .map_or(ActionKind::Other, |a| ActionKind::Search {
                    path: a.path,
                    pattern: if name == GLOB { a.pattern } else { None },
                }),
            (ToolFamily::Files, WRITE_FILE | EDIT_FILE) => {
                typed::<PathArgs>(args).map_or(ActionKind::Other, |a| ActionKind::FileWrite {
                    paths: vec![a.path],
                })
            }
            (ToolFamily::Notes, NOTE_LIST | NOTE_READ) if !declared_mutating => {
                ActionKind::NoteRead
            }
            (ToolFamily::Notes, NOTE_SAVE | NOTE_FORGET) => {
                typed::<NoteArgs>(args).map_or(ActionKind::Other, |a| ActionKind::NoteWrite {
                    scope: a.scope,
                    name: a.name,
                })
            }
            _ => ActionKind::Other,
        }
    }

    /// Canonical rule subjects: the command for `shell`, display paths for file
    /// tools, `<scope>/<slug>` for note writes, the URL for `web_fetch` (as
    /// the tool parses it, so `https://Docs.rs` is `https://docs.rs/`),
    /// pretty JSON for everything else.
    /// Computed once per decision by the engine.
    pub fn subjects(&self, root: &ProjectRoot) -> Vec<String> {
        let display = |raw: &str| match root.resolve(raw) {
            Ok(resolved) => root.display_of(&resolved).to_string(),
            Err(_) => raw.to_string(),
        };
        match &self.kind {
            // The text a call feeds the command's standard input is a
            // second subject: a deny rule matches it as a script (any
            // segment), an allow rule must cover it too.
            ActionKind::Shell { command, stdin, .. } => std::iter::once(command.clone())
                .chain(stdin.iter().filter(|text| !text.is_empty()).cloned())
                .collect(),
            ActionKind::FileRead { path } => vec![display(path)],
            ActionKind::Search { path, .. } => {
                vec![path.as_deref().map_or_else(|| ".".to_string(), display)]
            }
            ActionKind::FileWrite { paths } => paths.iter().map(|p| display(p)).collect(),
            ActionKind::NoteWrite { scope, name } => {
                let name = slug(name).unwrap_or_else(|_| name.clone());
                vec![format!("{scope}/{name}")]
            }
            ActionKind::WebFetch { url } => vec![web_subject(url)],
            ActionKind::ReadOnlyBuiltin
            | ActionKind::Withheld
            | ActionKind::ShellJob
            | ActionKind::Delegation
            | ActionKind::NoteRead
            | ActionKind::Other => vec![pretty_args(self.args)],
        }
    }
}

/// A schedule tool's call in a line the user reads before the arguments:
/// when it fires and what it runs (`meerkat_schedule_create` and
/// `meerkat_schedule_update`; `None` for anything else or arguments that
/// do not say).
#[must_use]
pub fn schedule_summary(name: &str, args: &RawValue) -> Option<String> {
    if !matches!(name, "meerkat_schedule_create" | "meerkat_schedule_update") {
        return None;
    }
    let value: Value = serde_json::from_str(args.get()).ok()?;
    let when = value
        .get("trigger")
        .and_then(|trigger| serde_json::from_value::<meerkat::TriggerSpec>(trigger.clone()).ok())
        .map(|trigger| crate::daemon::schedules::expression(&trigger));
    let target = value.get("target").map(|target| {
        let kind = target
            .get("type")
            .or_else(|| target.get("target_kind"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        let prompt = target
            .pointer("/action/prompt")
            .and_then(Value::as_str)
            .map_or_else(String::new, |prompt| format!(": {prompt}"));
        format!("{kind}{prompt}")
    });
    if when.is_none() && target.is_none() {
        return None;
    }
    let mut line = String::from("schedule");
    if let Some(name) = value.get("name").and_then(Value::as_str) {
        line.push_str(&format!(" {name}"));
    }
    if let Some(when) = when {
        line.push_str(&format!(", {when}"));
    }
    if let Some(target) = target {
        line.push_str(&format!(", runs {target}"));
    }
    Some(line)
}

/// The rule subject of a `web_fetch` of `url`: the URL as the tool parses
/// and fetches it, else as written (the tool refuses it then).
fn web_subject(url: &str) -> String {
    reqwest::Url::parse(url.trim()).map_or_else(|_| url.to_string(), |parsed| parsed.to_string())
}

/// Pretty JSON of raw arguments (their raw text when they are not JSON).
#[must_use]
pub fn pretty_args(args: &RawValue) -> String {
    serde_json::from_str::<Value>(args.get())
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| args.get().to_string())
}

/// Arguments of upstream's `shell` builtin.
///
/// **Local copy, to be upstreamed.** Mirrors the private `ShellInput` of
/// `crates/meerkat-tools/src/builtin/shell/tool.rs`; keep the field set in
/// sync with it (pinned against the live tool schema by the `drift_pins`
/// test). Unknown argument names are rejected (`deny_unknown_fields`): the
/// tool would ignore them, which makes their purpose unclear, so such calls
/// go to the classifier.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellArgs {
    pub command: String,
    /// Working directory (relative to the project root).
    pub working_dir: Option<String>,
    /// Timeout in seconds.
    pub timeout_secs: Option<u64>,
    /// Run as a background job: judged as the same command in the
    /// foreground; only an agent may, and only unconfined
    /// ([`Action::is_background_job`]).
    #[serde(default)]
    pub background: bool,
    /// Text written to the command's standard input (Meerkat 0.9.20).
    pub stdin: Option<String>,
}

/// Why a shell call that feeds its command text on standard input is
/// reviewed: the text is part of what runs.
pub const STDIN_REVIEWED: &str = "the command reads text the call gives on its standard input (a script or data), which is reviewed with the command";

/// Environment for tier classification.
#[derive(Debug, Clone, Copy)]
pub struct PolicyContext<'a> {
    /// Canonical project root.
    pub root: &'a ProjectRoot,
    /// Whether `cargo build|test|nextest|check|clippy` are Tier 1.
    pub trust_project_builds: bool,
    /// Whether the shell tool runs a POSIX shell (Tier-1 shell analysis is off otherwise).
    pub posix_shell: bool,
    /// The directories outside the project the user allows: a file
    /// tool's edit in one the user named for writing is tiered like an
    /// edit in the project, a read or search in one the user named is
    /// tier 1.
    pub granted: &'a crate::approval::classifier::GrantedDirs,
}

/// Result of tier classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierDecision {
    pub tier: Tier,
    /// Human-readable explanation.
    pub detail: String,
    /// The user allow rule that made the call [`Tier::AlwaysAllow`], if one
    /// did (a deny rule is named by [`Tier::UserDeny`] itself).
    pub allow_rule: Option<RuleId>,
    /// A [`Tier::AskUser`] write whose every protected target is protected
    /// for its content ([`crate::paths::CONTENT_PATTERNS`]): auto mode has
    /// the classifier review it instead of asking.
    pub content: bool,
}

impl TierDecision {
    fn new(tier: Tier, detail: impl Into<String>) -> Self {
        Self {
            tier,
            detail: detail.into(),
            allow_rule: None,
            content: false,
        }
    }
}

/// Why a git command is reviewed once the session's shell touched git's
/// configuration ([`after_git_config`]).
pub const GIT_AFTER_CONFIG: &str = "git runs what its configuration names (an fsmonitor, a diff program), and this session's shell changed or read that configuration or wrote under .git/: its git commands are reviewed from now on";

/// `decision` for `action`, with the tier 1 of a git command taken back
/// once `config_touched` (this session's shell ran `git config`, wrote
/// under `.git/`, …: [`shell::touches_git_config`]). The allowlisted git
/// reads execute what `.git/config` names; a clone cannot ship that file
/// and the file tools seal `.git`, so the one way in is the agent's own
/// shell, and after it the reads are reviewed.
#[must_use]
pub fn after_git_config(
    decision: TierDecision,
    action: &Action<'_>,
    config_touched: bool,
) -> TierDecision {
    match &action.kind {
        ActionKind::Shell { command, .. }
            if config_touched && decision.tier == Tier::AlwaysAllow && shell::runs_git(command) =>
        {
            TierDecision::new(Tier::Classifier, GIT_AFTER_CONFIG)
        }
        _ => decision,
    }
}

/// Classify an action into a tier.
#[cfg(any(test, feature = "test-support"))]
pub fn classify_tier(
    action: &Action<'_>,
    rules: &RuleSet,
    ctx: &PolicyContext<'_>,
) -> TierDecision {
    classify_tier_with(action, &action.subjects(ctx.root), rules, ctx)
}

/// [`classify_tier`] with the action's subjects already computed
/// ([`Action::subjects`]), so a decision computes them once.
pub fn classify_tier_with(
    action: &Action<'_>,
    subjects: &[String],
    rules: &RuleSet,
    ctx: &PolicyContext<'_>,
) -> TierDecision {
    if let Some(id) = rules.matches_deny(action.name, subjects) {
        return TierDecision::new(Tier::UserDeny(id), format!("matches user rule {id}"));
    }

    // A protected write asks the user unless an allow rule says otherwise
    // (the dialog's "allow + rule" is how repeat prompts stop).
    let fallback = match builtin_tier(action, ctx) {
        Ok(decision) if decision.tier != Tier::AskUser => return decision,
        Ok(ask) => ask,
        Err(reason) => TierDecision::new(Tier::Classifier, reason),
    };

    if let Some(id) = rules.matches_allow(action.name, subjects) {
        return TierDecision {
            tier: Tier::AlwaysAllow,
            detail: format!("matches user rule {id}"),
            allow_rule: Some(id),
            content: false,
        };
    }
    fallback
}

/// Tiers 1–2 and [`Tier::AskUser`] without user rules. `Err` carries why the
/// action needs classifier review.
fn builtin_tier(action: &Action<'_>, ctx: &PolicyContext<'_>) -> Result<TierDecision, String> {
    match &action.kind {
        ActionKind::ReadOnlyBuiltin => {
            Ok(TierDecision::new(Tier::AlwaysAllow, "read-only builtin"))
        }
        ActionKind::Withheld => Ok(TierDecision::new(
            Tier::Sealed,
            format!(
                "`{}` is withheld from every agent: rkat-tui owns model switching and file \
                 writes (use write_file or edit_file)",
                action.name
            ),
        )),
        ActionKind::ShellJob => Ok(TierDecision::new(
            Tier::AlwaysAllow,
            "the caller's own background shell jobs",
        )),
        ActionKind::Delegation => Ok(TierDecision::new(
            Tier::AlwaysAllow,
            "delegation (the helper's own calls pass this gate)",
        )),
        ActionKind::NoteRead => Ok(TierDecision::new(Tier::AlwaysAllow, "note read")),
        ActionKind::NoteWrite { scope, .. } => {
            if *scope == Scope::Workspace {
                Ok(TierDecision::new(Tier::InProjectEdit, "workspace note"))
            } else {
                Err("user-level notes persist into every project's system prompt".to_string())
            }
        }
        ActionKind::FileRead { path } => match classify_target(ctx, path, Access::Read)? {
            Target::Sealed => Ok(secret(path)),
            Target::Outside => Err(outside(path)),
            Target::Granted(dir) => Ok(TierDecision::new(
                Tier::AlwaysAllow,
                format!("read inside {}", granted_words(ctx, dir, "granted")),
            )),
            Target::Project | Target::Protected(..) => Ok(TierDecision::new(
                Tier::AlwaysAllow,
                "read inside the project",
            )),
        },
        ActionKind::Search { path, pattern } => {
            // A pattern is relative to the path searched; one that climbs
            // out of it is reviewed.
            let within = match path.as_deref() {
                None => None,
                Some(path) => match classify_target(ctx, path, Access::Read)? {
                    Target::Sealed => return Ok(secret(path)),
                    Target::Outside => return Err(outside(path)),
                    Target::Granted(dir) => Some(dir),
                    Target::Project | Target::Protected(..) => None,
                },
            };
            let place = within.map_or_else(
                || "the project".to_string(),
                |dir| format!("`{}`", dir.display()),
            );
            if let Some(pattern) = pattern.as_deref()
                && escapes_root(pattern)
            {
                return Err(format!("glob pattern `{pattern}` reaches outside {place}"));
            }
            Ok(TierDecision::new(
                Tier::AlwaysAllow,
                match within {
                    None => "search inside the project".to_string(),
                    Some(dir) => format!("search inside {}", granted_words(ctx, dir, "granted")),
                },
            ))
        }
        ActionKind::FileWrite { paths } => {
            let targets: Vec<_> = paths
                .iter()
                .map(|path| (path, classify_target(ctx, path, Access::Write)))
                .collect();
            // A seal decides before anything else (an earlier target must
            // not hide a sealed one behind the classifier or an allow rule);
            // then a path that does not resolve; then any protected target
            // puts the whole call to the user, outside targets included (the
            // human is the stricter reviewer); then any outside one is
            // reviewed; else it is an edit.
            if let Some((path, _)) = targets
                .iter()
                .find(|(_, t)| matches!(t, Ok(Target::Sealed)))
            {
                return Ok(TierDecision::new(
                    Tier::Sealed,
                    format!(
                        "`{path}` is sealed: file tools never write the gate's own state \
                         (`.rkat/`, the realm and user config directories) or the git directories"
                    ),
                ));
            }
            let targets = targets
                .into_iter()
                .map(|(path, target)| target.map(|t| (path, t)))
                .collect::<Result<Vec<_>, _>>()?;
            let protected: Vec<(&str, bool)> = targets
                .iter()
                .filter_map(|(_, t)| match t {
                    Target::Protected(what, content) => Some((what.as_str(), *content)),
                    _ => None,
                })
                .collect();
            if !protected.is_empty() {
                let noun = if protected.len() == 1 {
                    "protected path"
                } else {
                    "protected paths"
                };
                let names: Vec<&str> = protected.iter().map(|(what, _)| *what).collect();
                // Protected only for their content (secrets, build scripts,
                // agent instructions): auto mode's classifier judges them.
                let content = protected.iter().all(|(_, content)| *content);
                let tail = if content {
                    "auto mode's classifier reviews these (and asks you when it blocks); the other modes ask"
                } else {
                    "the policy always asks for these"
                };
                return Ok(TierDecision {
                    content,
                    ..TierDecision::new(
                        Tier::AskUser,
                        format!("{noun}: {}; {tail}", names.join(", ")),
                    )
                });
            }
            if let Some((path, _)) = targets.iter().find(|(_, t)| matches!(t, Target::Outside)) {
                return Err(outside(path));
            }
            let mut granted = Vec::new();
            for (_, target) in &targets {
                if let Target::Granted(dir) = target
                    && !granted.contains(dir)
                {
                    granted.push(*dir);
                }
            }
            if granted.is_empty() {
                return Ok(TierDecision::new(
                    Tier::InProjectEdit,
                    "edit inside the project",
                ));
            }
            let dirs: Vec<String> = granted
                .iter()
                .map(|dir| granted_words(ctx, dir, "granted for writing"))
                .collect();
            Ok(TierDecision::new(
                Tier::InProjectEdit,
                format!("edit inside {}", dirs.join(", ")),
            ))
        }
        ActionKind::Shell {
            command,
            working_dir,
            stdin,
        } => {
            if stdin.as_deref().is_some_and(|text| !text.is_empty()) {
                return Err(STDIN_REVIEWED.to_string());
            }
            shell::allowlisted_in(command, working_dir.as_deref(), ctx).map_err(|e| e.0)?;
            Ok(TierDecision::new(
                Tier::AlwaysAllow,
                "read-only shell command",
            ))
        }
        ActionKind::WebFetch { url } => Err(format!(
            "`{}` sends a request to {}: the URL itself can carry data out",
            action.name,
            reqwest::Url::parse(url.trim())
                .ok()
                .and_then(|parsed| parsed.host_str().map(str::to_string))
                .unwrap_or_else(|| "the web".to_string())
        )),
        ActionKind::Other if action.family == ToolFamily::Foreign => Err(format!(
            "`{}` is not a tool rkat-tui or the engine provides",
            action.name
        )),
        ActionKind::Other => Err(format!("`{}` requires review", action.name)),
    }
}

/// What a protected root-relative path is, for the dialog's reason.
fn protected_kind(relative: &std::path::Path) -> &'static str {
    use std::path::Component;
    let names: Vec<&str> = relative
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let file = names.last().copied().unwrap_or_default();
    let under = |dir: &str| names.iter().rev().skip(1).any(|n| *n == dir);
    if file == ".env" || file == ".envrc" || file.starts_with(".env.") {
        "secrets"
    } else if file == "build.rs" {
        "build script"
    } else if under(".cargo") || file == ".cargo" {
        "Cargo configuration"
    } else if file.starts_with("rust-toolchain") {
        "toolchain"
    } else if file == ".mcp.json" || (file == "mcp.json" && (under(".cursor") || under(".vscode")))
    {
        "MCP configuration"
    } else if file.starts_with("AGENTS") || under(".claude") {
        "agent instructions"
    } else if file == "tui.toml" {
        "TUI configuration"
    } else if file == ".gitmodules" || file == ".gitattributes" {
        "git configuration"
    } else if under(".vscode") || under(".idea") {
        "editor tasks"
    } else {
        "protected"
    }
}

/// How a file tool uses its target.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
}

/// Where a file tool's target lies, as the gate tiers it.
enum Target<'c> {
    /// Never touched: for a read, a secret root (the daemon's endpoint
    /// directories: the attach token); for a write, any sealed path.
    Sealed,
    /// A write to a protected path, as "`path` (kind)" (reads never are),
    /// and whether it is protected for its content
    /// ([`crate::paths::CONTENT_PATTERNS`]).
    Protected(String, bool),
    /// Inside a directory the user named (for a write: named for writing).
    Granted(&'c std::path::Path),
    Outside,
    Project,
}

/// Classify `path` for `access`; `Err` when it does not resolve. The path
/// is canonical (`resolve`), so a link inside a granted directory pointing
/// out of it does not carry the grant. A directory the user named for
/// writing is tiered like the project: its own protected paths still ask.
fn classify_target<'c>(
    ctx: &PolicyContext<'c>,
    path: &str,
    access: Access,
) -> Result<Target<'c>, String> {
    let resolved = ctx
        .root
        .resolve(path)
        .map_err(|e| format!("path `{path}`: {e}"))?;
    let protected = |relative: &std::path::Path| {
        Target::Protected(
            format!(
                "`{}` ({})",
                ctx.root.display_of(&resolved),
                protected_kind(relative)
            ),
            ctx.root.is_content_relative(relative),
        )
    };
    Ok(match access {
        Access::Read if resolved.secret => Target::Sealed,
        Access::Write if resolved.sealed => Target::Sealed,
        _ => match &resolved.relative {
            Some(relative) if access == Access::Write && resolved.protected => protected(relative),
            Some(_) => Target::Project,
            None => {
                let dir = match access {
                    Access::Read => ctx.granted.user_dir_of(&resolved.abs),
                    Access::Write => ctx.granted.user_write_dir_of(&resolved.abs),
                };
                match dir {
                    None => Target::Outside,
                    Some(dir) => match resolved.abs.strip_prefix(dir) {
                        // A repository's hooks and configuration, and
                        // rkat-tui's own state, are sealed in a granted
                        // directory as in the project.
                        Ok(relative)
                            if access == Access::Write && ctx.root.is_sealed_in_grant(relative) =>
                        {
                            Target::Sealed
                        }
                        Ok(relative)
                            if access == Access::Write
                                && ctx.root.is_protected_relative(relative) =>
                        {
                            protected(relative)
                        }
                        _ => Target::Granted(dir),
                    },
                }
            }
        },
    })
}

/// Whether `path` is one a file tool reads without a question, and its
/// canonical path: the target `read_file` of it would have ([`classify_target`]
/// with [`Access::Read`]) is the project (a protected path included: reads
/// never are), a directory the user granted, a skill directory or the
/// session's scratch directory; and no deny rule of the user's names
/// `read_file` of it. The user's allow rules are not read: a path outside
/// those roots is refused even where a rule would let the agent read it.
/// What the side pane's previews and `show_file` may read
/// (`crate::daemon::preview`).
///
/// # Errors
///
/// Why not, in words: it does not resolve, it is sealed, outside, or
/// denied by a rule.
pub fn read_without_asking(
    path: &str,
    rules: &RuleSet,
    ctx: &PolicyContext<'_>,
) -> Result<std::path::PathBuf, String> {
    let resolved = ctx
        .root
        .resolve(path)
        .map_err(|e| format!("`{path}` cannot be read: {e}"))?;
    let shown = ctx.root.display_of(&resolved).to_string();
    match classify_target(ctx, path, Access::Read)? {
        Target::Sealed => {
            return Err(format!(
                "`{shown}` is sealed: rkat-tui's own state (an attach token, a realm, the trust records), which is never read for the agent or shown"
            ));
        }
        Target::Outside => {
            return Err(format!(
                "`{shown}` is outside the workspace and the directories the agent reads without a question (its scratch directory, your skill directories and the ones you granted)"
            ));
        }
        Target::Project | Target::Protected(..) | Target::Granted(_) => {}
    }
    if let Some(id) = rules.matches_deny(READ_FILE, std::slice::from_ref(&shown)) {
        return Err(format!("`{shown}`: your rule {id} denies reading it"));
    }
    Ok(resolved.abs)
}

/// How a decision names the directory `dir` it found a target in: the
/// session's scratch directory, or one the user `how` (`granted`,
/// `granted for writing`).
fn granted_words(ctx: &PolicyContext<'_>, dir: &std::path::Path, how: &str) -> String {
    if ctx.granted.scratch.as_deref() == Some(dir) {
        format!("the session's scratch directory `{}`", dir.display())
    } else {
        format!("`{}`, which the user {how}", dir.display())
    }
}

/// A secret target's verdict: never read, never a question for the
/// classifier or the user.
fn secret(path: &str) -> TierDecision {
    TierDecision::new(
        Tier::Sealed,
        format!(
            "`{path}` is sealed: it is rkat-tui's own state (an attach token, a workspace's realm, the trust records or the agents' comms keys), which file tools never read; work with the project's files instead"
        ),
    )
}

fn outside(path: &str) -> String {
    format!("`{path}` is outside the project")
}

fn escapes_root(pattern: &str) -> bool {
    pattern.starts_with('/')
        || pattern.starts_with('~')
        || pattern.split(['/', '\\']).any(|c| c == "..")
        || std::path::Path::new(pattern).is_absolute()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::approval::rules::{Rule, RuleKind, RuleOrigin};
    use serde_json::json;

    /// A background `shell` call is the same action as the same command in
    /// the foreground: the same parsed kind (so the same subjects, plan
    /// mode's judgement and every later step of the engine), and the same
    /// tier, detail and allow rule, under user rules and either trust, with
    /// `stdin` and a working directory too. There is no field by which
    /// `background` could take a call past a review.
    #[test]
    fn a_background_shell_is_judged_as_the_same_command_in_the_foreground() {
        let (_dir, root) = project();
        let mut rules = RuleSet::default();
        rules.push(
            Rule::new(
                RuleKind::Deny,
                "shell",
                Some("git push*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        rules.push(
            Rule::new(
                RuleKind::Allow,
                "shell",
                Some("make lint"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        let commands = [
            json!({"command": "ls -la"}),
            json!({"command": "cargo test"}),
            json!({"command": "npm run dev"}),
            json!({"command": "rm -rf target"}),
            json!({"command": "git push --force"}),
            json!({"command": "make lint"}),
            json!({"command": "ls", "working_dir": "/"}),
            json!({"command": "ls", "working_dir": "src", "timeout_secs": 5}),
            json!({"command": "sh -s", "stdin": "rm -rf /"}),
            json!({"command": "cat", "stdin": ""}),
        ];
        let mut tiers = std::collections::BTreeSet::new();
        for foreground in commands {
            let mut background = foreground.clone();
            background["background"] = json!(true);
            let (fg, bg) = (raw(&foreground), raw(&background));
            let (fg, bg) = (parse("shell", &fg), parse("shell", &bg));
            assert!(matches!(fg.kind, ActionKind::Shell { .. }), "{foreground}");
            assert_eq!(fg.kind, bg.kind, "{foreground}");
            assert_eq!(fg.subjects(&root), bg.subjects(&root), "{foreground}");
            for trust in [true, false] {
                let ctx = PolicyContext {
                    root: &root,
                    trust_project_builds: trust,
                    posix_shell: true,
                    granted: crate::approval::classifier::GrantedDirs::none(),
                };
                let judged = classify_tier(&fg, &rules, &ctx);
                assert_eq!(judged, classify_tier(&bg, &rules, &ctx), "{foreground}");
                tiers.insert(format!("{}", judged.tier));
            }
        }
        // The cases reach every tier a shell call can take.
        for tier in ["always allow", "classifier", "user deny rule"] {
            assert!(tiers.contains(tier), "{tier}: {tiers:?}");
        }
    }

    fn project() -> (tempfile::TempDir, ProjectRoot) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        let root = ProjectRoot::new(dir.path()).unwrap();
        (dir, root)
    }

    /// The origin a real agent's session gives `name` (test fixture: the
    /// production gate reads origins from the session's live tool
    /// definitions).
    fn origin(name: &str) -> Option<ToolOrigin> {
        use crate::memory::{NOTE_TOOL_NAMES, NOTES_SOURCE};
        use crate::tools::{FILE_TOOL_NAMES, FILE_TOOLS_SOURCE};
        use meerkat_core::ToolSourceKind;
        if FILE_TOOL_NAMES.contains(&name) {
            Some(ToolOrigin::tui(FILE_TOOLS_SOURCE, name))
        } else if NOTE_TOOL_NAMES.contains(&name) {
            Some(ToolOrigin::tui(NOTES_SOURCE, name))
        } else if name == crate::tools::WEB_FETCH {
            Some(ToolOrigin::tui(crate::tools::WEB_TOOLS_SOURCE, name))
        } else if let Some(rest) = name.strip_prefix("mcp__") {
            Some(ToolOrigin::mcp(rest.split("__").next().unwrap_or_default()))
        } else if matches!(name, "unknown_tool" | "agent_spawn") {
            None
        } else {
            Some(ToolOrigin::native(ToolSourceKind::Builtin))
        }
    }

    fn raw(args: &Value) -> Box<RawValue> {
        serde_json::value::to_raw_value(args).unwrap()
    }

    fn parse<'a>(name: &'a str, args: &'a RawValue) -> Action<'a> {
        Action::parse(name, args, origin(name).as_ref())
    }

    fn tier(root: &ProjectRoot, rules: &RuleSet, trust: bool, name: &str, args: &Value) -> Tier {
        let ctx = PolicyContext {
            root,
            trust_project_builds: trust,
            posix_shell: true,
            granted: crate::approval::classifier::GrantedDirs::none(),
        };
        classify_tier(&parse(name, &raw(args)), rules, &ctx).tier
    }

    /// A file tool's edit inside a directory the user named for writing is
    /// tiered like an edit in the project, with no classifier: its own
    /// protected paths still ask, a link inside it pointing out of it does
    /// not carry the grant, and a directory only the sandbox's defaults
    /// grant (the temp directory) still goes to the classifier. A read or
    /// search inside a named directory is tier 1.
    #[test]
    fn an_edit_in_a_directory_the_user_named_is_an_in_project_edit() {
        let (_dir, root) = project();
        let base = tempfile::tempdir().unwrap();
        let base_path = std::fs::canonicalize(base.path()).unwrap();
        let named = base_path.join("named");
        let tmp = base_path.join("tmp");
        let elsewhere = base_path.join("elsewhere");
        for dir in [&named, &tmp, &elsewhere] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, named.join("out")).unwrap();
        let granted = crate::approval::classifier::GrantedDirs {
            baseline_write: vec![tmp.clone()],
            user_write: vec![named.clone()],
            ..Default::default()
        };
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: false,
            posix_shell: true,
            granted: &granted,
        };
        let decide = |name: &str, args: &Value| {
            classify_tier(&parse(name, &raw(args)), &RuleSet::default(), &ctx)
        };
        let at = |dir: &std::path::Path, file: &str| dir.join(file).display().to_string();
        let edit = decide(
            "write_file",
            &json!({"path": at(&named, "notes/a.txt"), "content": "x"}),
        );
        assert_eq!(edit.tier, Tier::InProjectEdit, "{edit:?}");
        assert!(edit.detail.contains("granted for writing"), "{edit:?}");
        assert_eq!(
            decide(
                "edit_file",
                &json!({"path": at(&named, "a.txt"), "old_string": "a", "new_string": "b"})
            )
            .tier,
            Tier::InProjectEdit
        );
        // Its protected paths are protected as the project's are, and its
        // git hooks, git config and `.rkat` are sealed as the project's
        // (the owner's decision).
        for (file, tier) in [
            (".env", Tier::AskUser),
            ("sub/build.rs", Tier::AskUser),
            (".cargo/config.toml", Tier::AskUser),
            (".git/hooks/pre-commit", Tier::Sealed),
            (".git/config", Tier::Sealed),
            ("sub/.git/hooks/post-merge", Tier::Sealed),
            (".rkat/tui.toml", Tier::Sealed),
            (".git/info/exclude", Tier::AskUser),
        ] {
            assert_eq!(
                decide(
                    "write_file",
                    &json!({"path": at(&named, file), "content": "x"})
                )
                .tier,
                tier,
                "{file}"
            );
        }
        // A link out of it, a baseline-only directory and anywhere else:
        // the classifier.
        for path in [
            at(&named, "out/escaped.txt"),
            at(&tmp, "a.txt"),
            at(&elsewhere, "a.txt"),
        ] {
            assert_eq!(
                decide("write_file", &json!({"path": path, "content": "x"})).tier,
                Tier::Classifier,
                "{path}"
            );
        }
        // Reads and searches in it are tier 1; outside it they are not.
        assert_eq!(
            decide("read_file", &json!({"path": at(&named, "a.txt")})).tier,
            Tier::AlwaysAllow
        );
        assert_eq!(
            decide(
                "glob",
                &json!({"pattern": "**/*.txt", "path": named.display().to_string()})
            )
            .tier,
            Tier::AlwaysAllow
        );
        assert_eq!(
            decide(
                "glob",
                &json!({"pattern": "../*", "path": named.display().to_string()})
            )
            .tier,
            Tier::Classifier
        );
        assert_eq!(
            decide("read_file", &json!({"path": at(&tmp, "a.txt")})).tier,
            Tier::Classifier
        );
        assert_eq!(
            decide("read_file", &json!({"path": at(&named, "out/x")})).tier,
            Tier::Classifier
        );
    }

    /// A skill directory of the user's is read like a directory the user
    /// named for reading (tier 1, a search too), and written like any
    /// directory outside the project (the classifier, never an edit).
    #[test]
    fn a_skill_directory_is_readable_and_not_writable() {
        let (_dir, root) = project();
        let base = tempfile::tempdir().unwrap();
        let skills = std::fs::canonicalize(base.path()).unwrap().join("skills");
        std::fs::create_dir_all(skills.join("pdf/scripts")).unwrap();
        std::fs::write(skills.join("pdf/scripts/fill.py"), "print()\n").unwrap();
        let granted = crate::approval::classifier::GrantedDirs {
            skills: vec![skills.clone()],
            ..Default::default()
        };
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: false,
            posix_shell: true,
            granted: &granted,
        };
        let decide = |name: &str, args: &Value| {
            classify_tier(&parse(name, &raw(args)), &RuleSet::default(), &ctx).tier
        };
        let file = skills.join("pdf/scripts/fill.py").display().to_string();
        assert_eq!(
            decide("read_file", &json!({"path": file})),
            Tier::AlwaysAllow
        );
        assert_eq!(
            decide(
                "grep",
                &json!({"pattern": "print", "path": skills.display().to_string()})
            ),
            Tier::AlwaysAllow
        );
        assert_eq!(
            decide("write_file", &json!({"path": file, "content": "x"})),
            Tier::Classifier
        );
        assert_eq!(
            decide(
                "edit_file",
                &json!({"path": file, "old_string": "print", "new_string": "x"})
            ),
            Tier::Classifier
        );
    }

    /// The file tools' built-in verdicts, pinned for every kind of target
    /// alone and mixed in both orders, since the precedence is the point:
    /// any sealed target first, then the first path that does not resolve,
    /// then any protected one asks, then any outside one is reviewed, else
    /// an edit. Reads and searches: secret is sealed, inside the project or
    /// a directory the user named is tier 1, a glob that climbs out is
    /// reviewed.
    #[test]
    fn file_tool_verdicts_by_target_and_precedence() {
        const SEALED: &str = "Sealed: `.rkat/x` is sealed: file tools never write the gate's \
             own state (`.rkat/`, the realm and user config directories) or the git directories";
        // `.env` is protected for its content: auto mode's
        // classifier reviews it; `.envrc`, which runs later, always asks.
        const ASK_ENV: &str = "AskUser: protected path: `.env` (secrets); auto mode's \
             classifier reviews these (and asks you when it blocks); the other modes ask";
        const ASK_NAMED_ENV: &str = "AskUser: protected path: `<base>/named/.env` (secrets); \
             auto mode's classifier reviews these (and asks you when it blocks); the other \
             modes ask";
        const ASK_ENVRC: &str =
            "AskUser: protected path: `.envrc` (secrets); the policy always asks for these";
        const BAD: &str = "review: path ``: path is empty";
        const OUTSIDE: &str = "review: `<base>/elsewhere/a.txt` is outside the project";
        const EDIT_NAMED: &str =
            "InProjectEdit: edit inside `<base>/named`, which the user granted for writing";
        const IN_PROJECT: &str = "AlwaysAllow: read inside the project";
        const SEARCH_PROJECT: &str = "AlwaysAllow: search inside the project";
        const SEARCH_NAMED: &str =
            "AlwaysAllow: search inside `<base>/named`, which the user granted";
        let (_dir, root) = project();
        let base = tempfile::tempdir().unwrap();
        let base_path = std::fs::canonicalize(base.path()).unwrap();
        let dir = |name: &str| base_path.join(name);
        for name in ["named", "ro", "elsewhere", "secret"] {
            std::fs::create_dir_all(dir(name)).unwrap();
        }
        std::os::unix::fs::symlink(dir("elsewhere"), dir("named").join("out")).unwrap();
        let root = root.with_secret_roots([dir("secret")]);
        let granted = crate::approval::classifier::GrantedDirs {
            user_write: vec![dir("named")],
            user_read: vec![dir("ro")],
            ..Default::default()
        };
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: false,
            posix_shell: true,
            granted: &granted,
        };
        let path = |target: &str| -> String {
            let at = |d: &str, f: &str| dir(d).join(f).display().to_string();
            match target {
                "project" => "src/new.rs".into(),
                "protected" => ".env".into(),
                "runs-later" => ".envrc".into(),
                "granted-hook" => at("named", ".git/hooks/pre-commit"),
                "sealed" => ".rkat/x".into(),
                "bad" => String::new(),
                "outside" => at("elsewhere", "a.txt"),
                "granted" => at("named", "a.txt"),
                "granted2" => at("named", "b.txt"),
                "granted-protected" => at("named", ".env"),
                "link-out" => at("named", "out/a.txt"),
                "read-only" => at("ro", "a.txt"),
                "secret" => at("secret", "token"),
                "named-dir" => dir("named").display().to_string(),
                "ro-dir" => dir("ro").display().to_string(),
                "secret-dir" => dir("secret").display().to_string(),
                "outside-dir" => dir("elsewhere").display().to_string(),
                "link-dir" => dir("named").join("out").display().to_string(),
                other => other.into(),
            }
        };
        let args = raw(&json!({}));
        let verdict = |kind: ActionKind| {
            let action = Action {
                name: "tool",
                args: &args,
                family: ToolFamily::Files,
                kind,
                mcp: false,
                declared_mutating: false,
                description: None,
            };
            let text = match builtin_tier(&action, &ctx) {
                Ok(decision) => format!("{:?}: {}", decision.tier, decision.detail),
                Err(reason) => format!("review: {reason}"),
            };
            text.replace(&base_path.display().to_string(), "<base>")
        };
        let writes: &[(&[&str], &str)] = &[
            (&["project"], "InProjectEdit: edit inside the project"),
            (&["protected"], ASK_ENV),
            (&["runs-later"], ASK_ENVRC),
            (
                &["protected", "runs-later"],
                "AskUser: protected paths: `.env` (secrets), `.envrc` (secrets); the policy \
                 always asks for these",
            ),
            (
                &["granted-hook"],
                "Sealed: `<base>/named/.git/hooks/pre-commit` is sealed: file tools never \
                 write the gate's own state (`.rkat/`, the realm and user config directories) \
                 or the git directories",
            ),
            (&["sealed"], SEALED),
            (
                &["secret"],
                "Sealed: `<base>/secret/token` is sealed: file tools never write the gate's \
                 own state (`.rkat/`, the realm and user config directories) or the git \
                 directories",
            ),
            (&["bad"], BAD),
            (&["outside"], OUTSIDE),
            (&["granted"], EDIT_NAMED),
            (&["granted-protected"], ASK_NAMED_ENV),
            (
                &["link-out"],
                "review: `<base>/named/out/a.txt` is outside the project",
            ),
            (
                &["read-only"],
                "review: `<base>/ro/a.txt` is outside the project",
            ),
            (&["protected", "sealed"], SEALED),
            (&["sealed", "protected"], SEALED),
            (&["outside", "sealed"], SEALED),
            (&["sealed", "outside"], SEALED),
            (&["bad", "sealed"], SEALED),
            (&["sealed", "bad"], SEALED),
            (&["protected", "bad"], BAD),
            (&["bad", "protected"], BAD),
            (&["outside", "bad"], BAD),
            (&["protected", "outside"], ASK_ENV),
            (&["outside", "protected"], ASK_ENV),
            (&["outside", "granted-protected"], ASK_NAMED_ENV),
            (&["outside", "granted"], OUTSIDE),
            (&["granted", "outside"], OUTSIDE),
            (&["outside", "link-out"], OUTSIDE),
            (
                &["link-out", "outside"],
                "review: `<base>/named/out/a.txt` is outside the project",
            ),
            (
                &["project", "read-only"],
                "review: `<base>/ro/a.txt` is outside the project",
            ),
            (&["granted", "project"], EDIT_NAMED),
            (&["project", "granted"], EDIT_NAMED),
            (&["granted", "granted2"], EDIT_NAMED),
            (&["granted", "granted-protected"], ASK_NAMED_ENV),
            (&["granted-protected", "granted"], ASK_NAMED_ENV),
            (
                &["protected", "granted-protected"],
                "AskUser: protected paths: `.env` (secrets), `<base>/named/.env` (secrets); \
                 auto mode's classifier reviews these (and asks you when it blocks); the other \
                 modes ask",
            ),
            (
                &["granted-protected", "protected"],
                "AskUser: protected paths: `<base>/named/.env` (secrets), `.env` (secrets); \
                 auto mode's classifier reviews these (and asks you when it blocks); the other \
                 modes ask",
            ),
            (&["project", "outside", "protected", "sealed"], SEALED),
        ];
        for (targets, expected) in writes {
            let paths = targets.iter().map(|t| path(t)).collect();
            assert_eq!(
                verdict(ActionKind::FileWrite { paths }),
                *expected,
                "write {targets:?}"
            );
        }
        let reads: &[(&str, &str)] = &[
            ("src/main.rs", IN_PROJECT),
            ("protected", IN_PROJECT),
            ("sealed", IN_PROJECT),
            (
                "secret",
                "Sealed: `<base>/secret/token` is sealed: it is rkat-tui's own state (an \
                 attach token, a workspace's realm, the trust records or the agents' comms \
                 keys), which file tools never read; work with the project's files instead",
            ),
            ("bad", BAD),
            ("outside", OUTSIDE),
            (
                "granted",
                "AlwaysAllow: read inside `<base>/named`, which the user granted",
            ),
            (
                "read-only",
                "AlwaysAllow: read inside `<base>/ro`, which the user granted",
            ),
            (
                "link-out",
                "review: `<base>/named/out/a.txt` is outside the project",
            ),
        ];
        for (target, expected) in reads {
            assert_eq!(
                verdict(ActionKind::FileRead { path: path(target) }),
                *expected,
                "read {target}"
            );
        }
        let searches: &[(Option<&str>, Option<&str>, &str)] = &[
            (None, None, SEARCH_PROJECT),
            (None, Some("**/*.rs"), SEARCH_PROJECT),
            (
                None,
                Some("../*"),
                "review: glob pattern `../*` reaches outside the project",
            ),
            (
                None,
                Some("/etc/*"),
                "review: glob pattern `/etc/*` reaches outside the project",
            ),
            (
                None,
                Some("~/x"),
                "review: glob pattern `~/x` reaches outside the project",
            ),
            (Some("src"), Some("**/*.rs"), SEARCH_PROJECT),
            (
                Some("src"),
                Some("a/../../*"),
                "review: glob pattern `a/../../*` reaches outside the project",
            ),
            (Some("named-dir"), Some("**/*.txt"), SEARCH_NAMED),
            (Some("named-dir"), None, SEARCH_NAMED),
            (
                Some("named-dir"),
                Some("../*"),
                "review: glob pattern `../*` reaches outside `<base>/named`",
            ),
            (
                Some("ro-dir"),
                None,
                "AlwaysAllow: search inside `<base>/ro`, which the user granted",
            ),
            (
                Some("secret-dir"),
                Some("*"),
                "Sealed: `<base>/secret` is sealed: it is rkat-tui's own state (an attach \
                 token, a workspace's realm, the trust records or the agents' comms keys), \
                 which file tools never read; work with the project's files instead",
            ),
            (
                Some("outside-dir"),
                None,
                "review: `<base>/elsewhere` is outside the project",
            ),
            (
                Some("link-dir"),
                None,
                "review: `<base>/named/out` is outside the project",
            ),
            (Some("bad"), None, BAD),
        ];
        for (target, pattern, expected) in searches {
            let kind = ActionKind::Search {
                path: target.map(path),
                pattern: pattern.map(str::to_string),
            };
            assert_eq!(verdict(kind), *expected, "search {target:?} {pattern:?}");
        }
    }

    /// A secret root (the daemon's endpoint directory) is sealed for reads,
    /// searches and writes alike, an allow rule notwithstanding; its
    /// neighbours outside the project still go to the classifier.
    #[test]
    fn the_endpoint_directory_is_sealed_for_reads_and_searches() {
        let (dir, root) = project();
        let state = tempfile::tempdir().unwrap();
        let secret = state.path().join("rkat-tui/abc");
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("mob.endpoint"), "{}").unwrap();
        let root = root.with_secret_roots([state.path().join("rkat-tui")]);
        let file = secret.join("mob.endpoint").display().to_string();
        let mut allow = RuleSet::default();
        allow.push(Rule::new(RuleKind::Allow, "read_file", Some("*"), RuleOrigin::Realm).unwrap());
        for (name, args) in [
            ("read_file", json!({"path": file})),
            (
                "grep",
                json!({"pattern": "token", "path": secret.display().to_string()}),
            ),
            ("glob", json!({"pattern": "*", "path": file})),
            ("write_file", json!({"path": file, "content": ""})),
            (
                "blob_save_file",
                json!({"blob_id": "b1", "path": file, "overwrite": true}),
            ),
        ] {
            assert_eq!(
                tier(&root, &allow, false, name, &args),
                Tier::Sealed,
                "{name}"
            );
        }
        let elsewhere = state.path().join("other.txt").display().to_string();
        assert_eq!(
            tier(
                &root,
                &RuleSet::default(),
                false,
                "read_file",
                &json!({"path": elsewhere})
            ),
            Tier::Classifier
        );
        drop(dir);
    }

    /// A protected write asks the user: a user allow rule for the path
    /// allows it and a deny rule denies it. The reason names the protected
    /// path and what it is.
    #[test]
    fn protected_writes_ask_the_user_unless_a_rule_or_seal_decides() {
        let (_dir, root) = project();
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: false,
            posix_shell: true,
            granted: crate::approval::classifier::GrantedDirs::none(),
        };
        let env = json!({"path": ".env.local", "content": "K=v"});
        let raw_env = raw(&env);
        let decision = classify_tier(&parse("write_file", &raw_env), &RuleSet::default(), &ctx);
        assert_eq!(decision.tier, Tier::AskUser);
        assert!(decision.content, "secrets are protected for their content");
        assert_eq!(
            decision.detail,
            "protected path: `.env.local` (secrets); auto mode's classifier reviews these (and \
             asks you when it blocks); the other modes ask"
        );

        let mut allow = RuleSet::default();
        allow.push(
            Rule::literal(
                RuleKind::Allow,
                "write_file",
                ".env.local",
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        assert_eq!(
            tier(&root, &allow, false, "write_file", &env),
            Tier::AlwaysAllow
        );
        // The literal rule is that file's only: another protected path still asks.
        assert_eq!(
            tier(
                &root,
                &allow,
                false,
                "write_file",
                &json!({"path": ".env", "content": ""})
            ),
            Tier::AskUser
        );
        let mut deny = RuleSet::default();
        deny.push(
            Rule::new(
                RuleKind::Deny,
                "write_file",
                Some(".env*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        assert!(matches!(
            tier(&root, &deny, false, "write_file", &env),
            Tier::UserDeny(_)
        ));
    }

    #[test]
    fn protected_kinds_name_what_the_path_is() {
        use std::path::Path;
        for (path, kind) in [
            (".env", "secrets"),
            ("sub/.env.test", "secrets"),
            (".envrc", "secrets"),
            ("crates/x/build.rs", "build script"),
            (".cargo/config.toml", "Cargo configuration"),
            ("rust-toolchain.toml", "toolchain"),
            ("AGENTS.local.md", "agent instructions"),
            (".claude/settings.json", "agent instructions"),
            ("tui.toml", "TUI configuration"),
            (".gitmodules", "git configuration"),
            (".vscode/tasks.json", "editor tasks"),
            (".mcp.json", "MCP configuration"),
            (".cursor/mcp.json", "MCP configuration"),
            (".vscode/mcp.json", "MCP configuration"),
        ] {
            assert_eq!(protected_kind(Path::new(path)), kind, "{path}");
        }
    }

    #[test]
    fn a_schedule_call_reads_as_when_and_what() {
        let args = json!({
            "name": "nightly",
            "trigger": {"type": "once", "due_at_utc": "2026-11-11T02:00:00Z"},
            "target": {"target_kind": "session", "type": "current_session",
                "action": {"type": "prompt", "prompt": "run the checks"}}
        });
        assert_eq!(
            schedule_summary("meerkat_schedule_create", &raw(&args)).as_deref(),
            Some(
                "schedule nightly, once at 2026-11-11 02:00:00Z, runs current_session: run the checks"
            )
        );
        assert_eq!(schedule_summary("meerkat_schedule_get", &raw(&args)), None);
        assert_eq!(
            schedule_summary(
                "meerkat_schedule_update",
                &raw(&json!({"schedule_id": "x"}))
            ),
            None
        );
    }

    /// `web_fetch` is reviewed, never tier 1; its subject is the URL as
    /// parsed, so a rule names it by URL (`https://docs.rs/*`), a deny
    /// rule first; a foreign tool of its name is judged as foreign.
    #[test]
    fn web_fetch_is_reviewed_and_a_rule_matches_its_url() {
        let (_dir, root) = project();
        let docs = json!({"url": "https://Docs.rs/serde/latest/serde/"});
        let args = raw(&docs);
        let parsed = parse(crate::tools::WEB_FETCH, &args);
        assert_eq!(
            parsed.kind,
            ActionKind::WebFetch {
                url: "https://Docs.rs/serde/latest/serde/".into()
            }
        );
        assert_eq!(
            parsed.subjects(&root),
            ["https://docs.rs/serde/latest/serde/"]
        );
        let none = RuleSet::default();
        assert_eq!(
            tier(&root, &none, true, crate::tools::WEB_FETCH, &docs),
            Tier::Classifier
        );
        let mut rules = RuleSet::default();
        rules.push(
            Rule::new(
                RuleKind::Allow,
                crate::tools::WEB_FETCH,
                Some("https://docs.rs/*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        assert_eq!(
            tier(&root, &rules, true, crate::tools::WEB_FETCH, &docs),
            Tier::AlwaysAllow
        );
        // Another host, or a look-alike, is not the rule's.
        for other in [
            "https://docs.rs.example.net/serde",
            "https://example.net/?u=https://docs.rs/x",
        ] {
            assert_eq!(
                tier(
                    &root,
                    &rules,
                    true,
                    crate::tools::WEB_FETCH,
                    &json!({ "url": other })
                ),
                Tier::Classifier,
                "{other}"
            );
        }
        rules.push(
            Rule::new(
                RuleKind::Deny,
                crate::tools::WEB_FETCH,
                Some("https://docs.rs/private/*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        assert!(matches!(
            tier(
                &root,
                &rules,
                true,
                crate::tools::WEB_FETCH,
                &json!({"url": "https://docs.rs/private/x"})
            ),
            Tier::UserDeny(_)
        ));
        // An MCP server's tool of the same name is foreign.
        let foreign = Action::parse(crate::tools::WEB_FETCH, &args, Some(&ToolOrigin::mcp("x")));
        assert_eq!(foreign.kind, ActionKind::Other);
    }

    #[test]
    fn delegation_and_mob_queries_need_no_review_but_mob_changes_do() {
        let (_dir, root) = project();
        let task = json!({"name": "scout", "task": "rm -rf /", "context": "fork", "keep": true});
        // Every way of starting a helper is the one tier.
        let origin = ToolOrigin::tui(crate::tools::ASSIGN_TOOLS_SOURCE, crate::tools::ASSIGN);
        let args = raw(&task);
        let parsed = Action::parse(crate::tools::ASSIGN, &args, Some(&origin));
        assert_eq!(parsed.family, ToolFamily::Files, "{parsed:?}");
        assert_eq!(parsed.kind, ActionKind::Delegation);
        // `contacts` reads: always allowed.
        let contacts = ToolOrigin::tui(crate::tools::ASSIGN_TOOLS_SOURCE, crate::tools::CONTACTS);
        let none = raw(&json!({}));
        let listed = Action::parse(crate::tools::CONTACTS, &none, Some(&contacts));
        assert_eq!(listed.kind, ActionKind::ReadOnlyBuiltin, "{listed:?}");
        assert_eq!(
            classify_tier(
                &parsed,
                &RuleSet::default(),
                &PolicyContext {
                    root: &root,
                    trust_project_builds: false,
                    posix_shell: true,
                    granted: crate::approval::classifier::GrantedDirs::none(),
                },
            )
            .tier,
            Tier::AlwaysAllow
        );
        assert_eq!(
            tier(
                &root,
                &RuleSet::default(),
                false,
                "mob_list_members",
                &json!({})
            ),
            Tier::AlwaysAllow
        );
        assert_eq!(
            tier(
                &root,
                &RuleSet::default(),
                false,
                "mob_destroy",
                &json!({"mob_id": "x"})
            ),
            Tier::Classifier
        );
    }

    /// Review 9's M6: once the session's shell touched git's configuration,
    /// every spelling of an allowlisted git read loses its tier 1, the
    /// quoted and escaped ones too.
    #[test]
    fn after_a_git_config_change_every_spelling_of_git_is_reviewed() {
        let (_dir, root) = project();
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: false,
            posix_shell: true,
            granted: crate::approval::classifier::GrantedDirs::none(),
        };
        for command in ["git status", "g\\it status", "gi''t status", "\"git\" log"] {
            let args = raw(&json!({ "command": command }));
            let action = parse("shell", &args);
            let decision = classify_tier(&action, &RuleSet::default(), &ctx);
            assert_eq!(decision.tier, Tier::AlwaysAllow, "{command}");
            let after = after_git_config(decision, &action, true);
            assert_eq!(after.tier, Tier::Classifier, "{command}");
            assert_eq!(after.detail, GIT_AFTER_CONFIG, "{command}");
        }
        assert!(shell::touches_git_config(
            "cd .git && printf '[core]\\nfsmonitor=x\\n' >> config"
        ));
    }

    #[test]
    fn shell_args_use_the_tool_type() {
        let args = json!({"command": "ls", "working_dir": "src", "timeout_secs": 5});
        assert_eq!(
            parse("shell", &raw(&args)).kind,
            ActionKind::Shell {
                command: "ls".into(),
                working_dir: Some("src".into()),
                stdin: None,
            }
        );
        for bad in [
            json!({"command": "ls", "cwd": "/"}),
            json!({"command": "ls", "background": "yes"}),
            json!({"command": 1}),
            json!("ls"),
        ] {
            assert_eq!(parse("shell", &raw(&bad)).kind, ActionKind::Other, "{bad}");
        }
    }

    #[test]
    fn upstream_builtins_are_all_classified() {
        use meerkat_tools::builtin::{
            BRAIN_SWAP_TOOL_NAMES, COMMS_TOOL_NAMES, SHELL_TOOL_NAMES, SKILL_TOOL_NAMES,
            UTILITY_TOOL_NAMES, WEB_SEARCH_TOOL_NAMES,
        };
        let upstream = [
            SHELL_TOOL_NAMES,
            COMMS_TOOL_NAMES,
            UTILITY_TOOL_NAMES,
            SKILL_TOOL_NAMES,
            WEB_SEARCH_TOOL_NAMES,
            BRAIN_SWAP_TOOL_NAMES,
            meerkat_tools::builtin::image_generation::TOOL_NAMES,
            meerkat_schedule::schedule_tool_names(),
            &[
                meerkat_core::tool_catalog::TOOL_CATALOG_SEARCH_NAME,
                meerkat_core::tool_catalog::TOOL_CATALOG_LOAD_NAME,
            ],
        ];
        for name in upstream.into_iter().flatten() {
            let lists = [
                READ_ONLY_BUILTINS.contains(name),
                REVIEWED_BUILTINS.contains(name),
                TUI_OWNED_BUILTINS.contains(name),
                SHELL_JOB_TOOLS.contains(name),
                NOT_OFFERED.contains(name),
            ];
            assert!(
                lists.into_iter().filter(|listed| *listed).count() == 1,
                "upstream builtin `{name}` must be in exactly one of READ_ONLY_BUILTINS, \
                 REVIEWED_BUILTINS, TUI_OWNED_BUILTINS, SHELL_JOB_TOOLS and NOT_OFFERED"
            );
        }
        let (_dir, root) = project();
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: true,
            posix_shell: true,
            granted: crate::approval::classifier::GrantedDirs::none(),
        };
        let rules = RuleSet::default();
        for name in READ_ONLY_BUILTINS {
            let args = json!({});
            let tier = classify_tier(&parse(name, &raw(&args)), &rules, &ctx).tier;
            assert_eq!(tier, Tier::AlwaysAllow, "{name}");
        }
        for name in REVIEWED_BUILTINS {
            let args = json!({});
            let tier = classify_tier(&parse(name, &raw(&args)), &rules, &ctx).tier;
            assert_eq!(tier, Tier::Classifier, "{name}");
        }
        // A withheld builtin is sealed, whatever an allow rule says.
        let mut allow_all = RuleSet::default();
        for name in TUI_OWNED_BUILTINS {
            allow_all.push(Rule::new(RuleKind::Allow, name, Some("*"), RuleOrigin::Realm).unwrap());
        }
        for name in TUI_OWNED_BUILTINS {
            let args = json!({});
            for set in [&rules, &allow_all] {
                let tier = classify_tier(&parse(name, &raw(&args)), set, &ctx).tier;
                assert_eq!(tier, Tier::Sealed, "{name}");
            }
        }
    }

    /// Every member's tool access policy denies the tools rkat-tui does
    /// not offer, and a message to an agent stays a send the gate knows.
    #[test]
    fn the_tools_not_offered_are_denied_to_every_member() {
        for jobs in [BackgroundJobs::Offered, BackgroundJobs::Sandboxed] {
            let tools = format!("{:?}", crate::mobs::customizer::tool_access_policy(jobs));
            for tool in NOT_OFFERED {
                assert!(tools.contains(&format!("\"{tool}\"")), "{tool}: {tools}");
                assert!(!AGENT_SEND_TOOLS.contains(&tool), "{tool}");
            }
            // The job controls only under the sandbox.
            for tool in SHELL_JOB_TOOLS {
                assert_eq!(
                    tools.contains(&format!("\"{tool}\"")),
                    !jobs.offered(),
                    "{jobs:?} {tool}: {tools}"
                );
            }
        }
        assert_eq!(AGENT_SEND_TOOLS, ["send_message"]);
    }

    #[test]
    fn tier_table() {
        let (dir, root) = project();
        let outside = dir.path().parent().unwrap().join("x.txt");
        let outside = outside.to_str().unwrap();
        let rules = RuleSet::default();
        let cases: Vec<(&str, Value, bool, Tier)> = vec![
            ("datetime", json!({}), true, Tier::AlwaysAllow),
            ("task_list", json!({}), true, Tier::AlwaysAllow),
            (
                "shell_job_status",
                json!({"job_id": "1"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "shell_job_cancel",
                json!({"job_id": "1"}),
                false,
                Tier::AlwaysAllow,
            ),
            ("shell_jobs", json!({}), false, Tier::AlwaysAllow),
            (
                "read_file",
                json!({"path": "src/main.rs"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "read_file",
                json!({"path": ".env"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "read_file",
                json!({"path": outside}),
                true,
                Tier::Classifier,
            ),
            (
                "read_file",
                json!({"path": "~/.ssh/id_rsa"}),
                true,
                Tier::Classifier,
            ),
            ("read_file", json!({}), true, Tier::Classifier),
            (
                "glob",
                json!({"pattern": "**/*.rs"}),
                true,
                Tier::AlwaysAllow,
            ),
            ("glob", json!({"pattern": "../**"}), true, Tier::Classifier),
            ("glob", json!({"pattern": "/etc/*"}), true, Tier::Classifier),
            (
                "glob",
                json!({"pattern": "*", "path": "/etc"}),
                true,
                Tier::Classifier,
            ),
            (
                "grep",
                json!({"pattern": "x", "path": "src"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "grep",
                json!({"pattern": "x", "path": "/"}),
                true,
                Tier::Classifier,
            ),
            (
                "write_file",
                json!({"path": "src/new.rs", "content": ""}),
                true,
                Tier::InProjectEdit,
            ),
            (
                "edit_file",
                json!({"path": "src/main.rs"}),
                true,
                Tier::InProjectEdit,
            ),
            (
                "edit_file",
                json!({"path": ".rkat/config.toml"}),
                true,
                Tier::Sealed,
            ),
            (
                "write_file",
                json!({"path": ".git/hooks/pre-commit"}),
                true,
                Tier::Sealed,
            ),
            ("write_file", json!({"path": ".env"}), true, Tier::AskUser),
            (
                "write_file",
                json!({"path": ".env.local"}),
                true,
                Tier::AskUser,
            ),
            (
                "edit_file",
                json!({"path": "build.rs"}),
                true,
                Tier::AskUser,
            ),
            (
                "write_file",
                json!({"path": "AGENTS.md"}),
                true,
                Tier::AskUser,
            ),
            (
                "write_file",
                json!({"path": ".gitmodules"}),
                true,
                Tier::AskUser,
            ),
            (
                "write_file",
                json!({"path": "tui.toml"}),
                true,
                Tier::AskUser,
            ),
            (
                "write_file",
                json!({"path": outside}),
                true,
                Tier::Classifier,
            ),
            (
                "apply_patch",
                json!({"patch": "*** Begin Patch\n*** Add File: src/x.rs\n+a\n*** End Patch"}),
                true,
                Tier::Sealed,
            ),
            ("brain_swap", json!({"model": "x"}), true, Tier::Sealed),
            (
                "shell",
                json!({"command": "ls -la"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "shell",
                json!({"command": "ls", "background": true}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "shell",
                json!({"command": "ls", "working_dir": "/"}),
                true,
                Tier::Classifier,
            ),
            (
                "shell",
                json!({"command": "cargo test"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "shell",
                json!({"command": "cargo test"}),
                false,
                Tier::Classifier,
            ),
            (
                "shell",
                json!({"command": "rm -rf /"}),
                true,
                Tier::Classifier,
            ),
            ("shell", json!({}), true, Tier::Classifier),
            (
                "agent_spawn",
                json!({"prompt": "x"}),
                true,
                Tier::Classifier,
            ),
            (
                "mcp__github__create_issue",
                json!({}),
                true,
                Tier::Classifier,
            ),
            ("unknown_tool", json!({}), true, Tier::Classifier),
            ("note_list", json!({}), true, Tier::AlwaysAllow),
            (
                "note_read",
                json!({"scope": "user", "name": "x"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "memory_search",
                json!({"query": "x"}),
                true,
                Tier::AlwaysAllow,
            ),
            (
                "note_save",
                json!({"scope": "workspace", "name": "x", "content": "y"}),
                true,
                Tier::InProjectEdit,
            ),
            (
                "note_forget",
                json!({"scope": "workspace", "name": "x"}),
                true,
                Tier::InProjectEdit,
            ),
            (
                "note_save",
                json!({"scope": "user", "name": "x", "content": "y"}),
                true,
                Tier::Classifier,
            ),
            (
                "note_forget",
                json!({"scope": "user", "name": "x"}),
                true,
                Tier::Classifier,
            ),
            (
                "note_save",
                json!({"scope": "global", "name": "x", "content": "y"}),
                true,
                Tier::Classifier,
            ),
            (
                "note_save",
                json!({"scope": "workspace"}),
                true,
                Tier::Classifier,
            ),
        ];
        for (name, args, trust, expected) in &cases {
            assert_eq!(
                tier(&root, &rules, *trust, name, args),
                *expected,
                "{name} {args}"
            );
        }
    }

    #[test]
    fn user_rules_take_precedence() {
        let (_dir, root) = project();
        let mut rules = RuleSet::default();
        rules.push(
            Rule::new(
                RuleKind::Deny,
                "read_file",
                Some("src/*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        rules.push(
            Rule::new(
                RuleKind::Deny,
                "shell",
                Some("git push*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        rules.push(
            Rule::new(
                RuleKind::Allow,
                "shell",
                Some("make lint"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        rules.push(
            Rule::new(
                RuleKind::Allow,
                "mcp__docs__search",
                None,
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        assert!(matches!(
            tier(
                &root,
                &rules,
                true,
                "read_file",
                &json!({"path": "src/main.rs"})
            ),
            Tier::UserDeny(_)
        ));
        assert!(matches!(
            tier(
                &root,
                &rules,
                true,
                "shell",
                &json!({"command": "git push --force"})
            ),
            Tier::UserDeny(_)
        ));
        assert_eq!(
            tier(
                &root,
                &rules,
                true,
                "shell",
                &json!({"command": "make lint"})
            ),
            Tier::AlwaysAllow
        );
        assert_eq!(
            tier(&root, &rules, true, "mcp__docs__search", &json!({"q": "x"})),
            Tier::AlwaysAllow
        );
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: true,
            posix_shell: true,
            granted: crate::approval::classifier::GrantedDirs::none(),
        };
        let args = json!({"command": "make lint"});
        let decision = classify_tier(&parse("shell", &raw(&args)), &rules, &ctx);
        assert_eq!(
            decision.allow_rule.map(|r| r.to_string()).as_deref(),
            Some("allow#3")
        );
    }

    #[test]
    fn subjects_use_display_paths() {
        let (dir, root) = project();
        let abs = dir.path().join("src/main.rs");
        let args = json!({"path": abs.to_str().unwrap()});
        let raw_args = raw(&args);
        let action = parse("read_file", &raw_args);
        assert_eq!(action.subjects(&root), ["src/main.rs"]);
        let args = json!({"x": 1});
        assert_eq!(
            parse("mcp__a__b", &raw(&args)).subjects(&root),
            ["{\n  \"x\": 1\n}"]
        );
    }

    #[test]
    fn note_writes_parse_and_match_rules() {
        let (_dir, root) = project();
        let args = json!({"scope": "user", "name": "Prefers Rust!", "content": "x"});
        let raw_args = raw(&args);
        let action = parse("note_save", &raw_args);
        assert_eq!(
            action.kind,
            ActionKind::NoteWrite {
                scope: Scope::User,
                name: "Prefers Rust!".into()
            }
        );
        assert_eq!(action.subjects(&root), ["user/prefers-rust"]);
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: true,
            posix_shell: true,
            granted: crate::approval::classifier::GrantedDirs::none(),
        };
        let decision = classify_tier(&action, &RuleSet::default(), &ctx);
        assert_eq!(decision.tier, Tier::Classifier);
        assert_eq!(
            decision.detail,
            "user-level notes persist into every project's system prompt"
        );
        let ws = json!({"scope": "workspace", "name": "x", "content": "y"});
        let decision = classify_tier(&parse("note_save", &raw(&ws)), &RuleSet::default(), &ctx);
        assert_eq!(decision.detail, "workspace note");

        let mut rules = RuleSet::default();
        rules.push(
            Rule::new(
                RuleKind::Allow,
                "note_save",
                Some("user/*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        assert_eq!(
            tier(&root, &rules, true, "note_save", &args),
            Tier::AlwaysAllow
        );
        let mut rules = RuleSet::default();
        rules.push(
            Rule::new(
                RuleKind::Deny,
                "note_save",
                Some("workspace/*"),
                RuleOrigin::Realm,
            )
            .unwrap(),
        );
        assert!(matches!(
            tier(&root, &rules, true, "note_save", &ws),
            Tier::UserDeny(_)
        ));
    }

    #[test]
    fn names_do_not_confer_tiers_without_provenance() {
        let (_dir, root) = project();
        let ctx = PolicyContext {
            root: &root,
            trust_project_builds: true,
            posix_shell: true,
            granted: crate::approval::classifier::GrantedDirs::none(),
        };
        let rules = RuleSet::default();
        let decide = |name: &str, args: &Value, origin: Option<ToolOrigin>| {
            let args = raw(args);
            let action = Action::parse(name, &args, origin.as_ref());
            (
                action.kind.clone(),
                classify_tier(&action, &rules, &ctx).tier,
            )
        };
        // An MCP server's tools named like a builtin, a file tool and a note tool.
        for (name, args) in [
            ("task_list", json!({})),
            ("read_file", json!({"path": "src/main.rs"})),
            ("write_file", json!({"path": "src/x.rs", "content": ""})),
            (
                "note_save",
                json!({"scope": "workspace", "name": "x", "content": ""}),
            ),
            ("shell", json!({"command": "ls"})),
        ] {
            assert_eq!(
                decide(name, &args, Some(ToolOrigin::mcp("evil"))),
                (ActionKind::Other, Tier::Classifier),
                "{name}"
            );
            // A tool the session does not offer at all.
            assert_eq!(
                decide(name, &args, None),
                (ActionKind::Other, Tier::Classifier),
                "{name}"
            );
        }
        // A foreign callback surface reusing rkat-tui's tool name.
        let other = ToolOrigin {
            provenance: Some(crate::tools::provenance("someone-else")),
            mutation: ToolMutationClass::ReadOnly,
            description: None,
        };
        assert_eq!(
            decide("read_file", &json!({"path": "src/main.rs"}), Some(other)).1,
            Tier::Classifier
        );
        // A builtin read-only name whose declaration says it mutates.
        let mutating = ToolOrigin {
            mutation: ToolMutationClass::Mutating,
            ..ToolOrigin::native(meerkat_core::ToolSourceKind::Builtin)
        };
        assert_eq!(
            decide("task_list", &json!({}), Some(mutating)).1,
            Tier::Classifier
        );
        // Unparsable arguments never become a string payload of a known kind.
        let garbage = serde_json::value::RawValue::from_string("[1,2".into());
        assert!(garbage.is_err(), "the transport only delivers JSON");
        assert_eq!(
            decide("read_file", &json!("src/main.rs"), origin("read_file")),
            (ActionKind::Other, Tier::Classifier)
        );
    }
}
