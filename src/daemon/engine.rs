//! Composing Meerkat's JSON-RPC host over rkat-tui's bootstrap.
//!
//! Mirrors `rkat-rpc`'s assembly (`SessionRuntime::new_with_config_store`,
//! `set_realm_context`, `set_config_runtime`, `require_hosting_mode`, the
//! mob state set before any `MethodRouter`), with these differences:
//!
//! - The factory, config store and confinement come from
//!   [`crate::bootstrap::assemble`], so the realm is configured as the
//!   client reads it.
//! - The mob state is this crate's own (not `compose_rpc_mob_state`). It
//!   carries rkat-tui's spawn customizer with the agent as its
//!   [`RootMember`].
//! - The connection callback-tool routes `compose_rpc_mob_state` installs
//!   are left out. Their builders are crate-private, and the daemon's
//!   members get their tools from the customizer.
//! - The approval engine the bootstrap built gates every member
//!   ([`super::approvals`]). Its escalations are answered through the
//!   runtime's approval service, and its deny rules are installed as the
//!   members' application tool policy ([`super::policy`]).
//! - Its escalations are held as the runtime's durable decisions, which
//!   every attached client is offered and decides through the daemon
//!   ([`super::decisions`]).

use super::protocol::StartupNotice;
use std::sync::Arc;

use meerkat::ToolGatewayBuilder;
use meerkat_core::{AgentToolDispatcher, ConfigRuntime, ConfigStore, Provider};
use meerkat_mob_mcp::MobMcpState;
use meerkat_rpc::router::NotificationSink;
use meerkat_rpc::session_runtime::SessionRuntime;
use meerkat_store::RealmLeaseGuard;
use tokio::sync::mpsc;

use super::approvals::{DaemonToolOrigins, Desk, RootGate};
use super::decisions::{Decisions, Principal};
use super::{AGENT_PROFILE, DaemonError, MOB_ID};
use crate::approval::ApprovalEngine;
use crate::bootstrap::{Assembled, RuntimeScope};
use crate::error::TuiError;
use crate::memory::{NoteStore, NoteToolDispatcher, Scope, prompt_index};
use crate::mobs::customizer::{HelperCustomizer, HelperTools, RootMember};
use crate::mobs::{HelperKey, HelperRegistry};
use crate::thinking::ThinkingTable;
use crate::tools::FileToolDispatcher;

/// What the agents are seated with ([`super::mob::ensure_mob`] creates their mob from it).
#[derive(Debug, Clone)]
pub struct RootPlan {
    /// The start-up model, as the engine names it (a self-hosted
    /// endpoint's alias).
    pub model: String,
    /// Its engine provider.
    pub provider: Provider,
    /// Its self-hosted server, on a self-hosted endpoint.
    pub self_hosted_server: Option<String>,
    /// Its endpoint's auth binding.
    pub auth_binding: Option<meerkat_core::AuthBindingRef>,
    /// The declarative MCP servers (the profile carries them durably).
    pub mcp_servers: Vec<meerkat_core::McpServerConfig>,
    /// Whether the realm's semantic memory is on.
    pub memory: bool,
    /// The helper bookkeeping (the agent registers as a root owner).
    pub registry: Arc<HelperRegistry>,
    /// The `[thinking]` of the start-up model (the profile's provider
    /// params on a fresh spawn).
    pub thinking: Option<meerkat_core::lifecycle::run_primitive::AnthropicThinkingConfig>,
    /// The agent profile's auto-compaction threshold, from the
    /// `[auto]` compaction policy (`CompactionTrigger::threshold_override`:
    /// none in native mode, the policy's tokens in auto mode, the largest
    /// threshold in warn mode).
    pub compact_threshold: Option<std::num::NonZeroU64>,
}

/// What the daemon took of the start-up model's context window at start,
/// moved when the endpoint's list read after the start gives another
/// ([`crate::bootstrap::LaterListing`]): the smart compaction's threshold,
/// backstop and reminder, and the compaction threshold of the agents'
/// profile, which every agent seated or rebuilt from then on is built
/// with. An agent seated already keeps the figures its session was built
/// with (the engine has no way to give a live session another window or
/// threshold) until it is built again.
#[derive(Clone)]
pub struct WindowFigures {
    /// The smart compaction.
    pub prepare: Arc<super::prepare::Prepare>,
    /// The agents' profile.
    pub profile: crate::mobs::customizer::CurrentProfile,
    /// The `[auto]` compaction policy of this start.
    pub policy: crate::config::settings::CompactionPolicy,
}

impl WindowFigures {
    /// The start-up model's window is `window` now.
    pub fn follow(&self, window: Option<u64>) {
        let threshold = self.policy.trigger(window).threshold_override();
        let changed = self.prepare.set_window(window);
        if let Some(profile) = self.profile.write().as_mut() {
            profile.auto_compact_threshold = threshold;
        }
        tracing::info!(
            ?window,
            ?threshold,
            changed,
            "the compaction figures follow the start-up model's window from now on; seated agents keep theirs until they are built again"
        );
    }

    /// Tests: the agents' profile's compaction threshold now.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn compact_threshold(&self) -> Option<std::num::NonZeroU64> {
        self.profile
            .read()
            .as_ref()
            .and_then(|profile| profile.auto_compact_threshold)
    }
}

/// The composed host.
pub struct Composed {
    pub runtime: Arc<SessionRuntime>,
    pub config_store: Arc<dyn ConfigStore>,
    /// The same store, typed (the endpoints' documents are written there).
    pub realm_config: Arc<crate::bootstrap::RealmConfigStore>,
    /// The skills a session build lists (`/context`).
    pub skills: Arc<crate::bootstrap::skills::SkillCatalog>,
    pub state: Arc<MobMcpState>,
    pub root: RootPlan,
    pub lease: RealmLeaseGuard,
    pub scope: RuntimeScope,
    /// The approval engine every member's gate shares.
    pub engine: Arc<ApprovalEngine>,
    /// Where escalations wait for their decision.
    pub desk: Arc<Desk>,
    /// The consent surface every client is offered decisions through.
    pub decisions: Arc<Decisions>,
    /// The background tasks the daemon aborts at shutdown: the desk's,
    /// the one that offers the decisions that open, the ones that push the
    /// agent's file changes and the approval engine's notes to the
    /// clients, the helper follower's, and the one that tells the clients
    /// of destroyed mobs.
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
    /// The connections of helpers in different mobs.
    pub links: Arc<super::links::Links>,
    /// What every agent's and helper's model calls used.
    pub ledger: Arc<super::usage::Ledger>,
    /// The members' tool catalogs.
    pub origins: Arc<DaemonToolOrigins>,
    /// The tools the agents' requests leave out until searched for, and
    /// each conversation's reveals.
    pub deferral: Arc<super::deferral::Deferral>,
    /// The agents' file watches.
    pub watches: Arc<super::watches::Watches>,
    /// Their batches of changes, to deliver to the agents.
    pub watch_batches: tokio::sync::mpsc::UnboundedReceiver<super::watches::Batch>,
    /// The `[thinking]` table (model switches over the wire).
    pub thinking: ThinkingTable,
    /// The daemon's endpoints (model switches over the wire).
    pub endpoints: crate::endpoints::EndpointRegistry,
    /// The workspace's project inputs and the trust record they are judged
    /// by (`rkat/trust`).
    pub project_inputs: crate::bootstrap::project_trust::ProjectInputs,
    /// The engine's task store (`rkat/tasks`).
    pub tasks_db: std::path::PathBuf,
    /// The user's and the realm's `tui.toml` as rkat-tui writes them.
    pub files: Option<crate::config::SettingsFiles>,
    /// What the start-up had to say (`rkat/notices`).
    pub startup_notices: Vec<StartupNotice>,
    /// `[helpers] max_depth` (`rkat/report`).
    pub helper_max_depth: u8,
    /// The agents' smart compaction (`[auto] compact_prepare`).
    pub prepare: Arc<super::prepare::Prepare>,
    /// What the start took of the start-up model's window.
    pub window_figures: WindowFigures,
    /// Every `tui.toml` layer's raw table as read at start.
    pub layers: crate::config::registry::Layers,
    /// `helpers.model`, `allow_models` and `deny_models` in force (the
    /// customizer reads them per spawn).
    pub helper_models: crate::config::helper_models::SharedHelperModels,
    /// `instructions.files` in force (the agents' session builds and the
    /// customizer read them per build; the settings hook replaces them).
    pub instruction_files: crate::bootstrap::instructions::SharedFiles,
    /// `agent.web_search` in force (the customizer reads it per build; the
    /// settings hook sets it).
    pub web_search: crate::mobs::customizer::WebSearch,
    /// `agent.web_fetch` in force with the shell's network (the agents'
    /// and helpers' tool composition reads it per build; the settings hook
    /// sets it).
    pub web_fetch: crate::tools::WebFetchSwitch,
    /// `agent.show_file` in force (the agents' tool composition reads it
    /// per build; the settings hook sets it).
    pub show_file: super::preview::ShowFileSwitch,
    /// The agents' `show_file` (bound to the agents once they exist).
    pub show_files: Arc<super::preview::ShowFiles>,
    /// The mobs' definitions the customizer seats members by; followed
    /// once the workspace's mob is ensured ([`crate::mobs::profiles`]).
    pub profiles: Arc<crate::mobs::profiles::MobProfiles>,
    /// Builds the model client of the agent's model for `/btw`.
    pub side_clients: super::btw::SideClients,
    /// This build's instructions on conversations earlier builds began.
    pub revisions: Arc<super::instructions::Instructions>,
    /// The MCP servers' OAuth logins (`/mcp`).
    pub mcp_auth: Arc<super::mcp_auth::McpAuth>,
    /// Who each agent and helper can message (`contacts`).
    pub contacts: Arc<super::contacts::Contacts>,
    /// The audit log (none: it did not open; a start-up notice says so).
    pub audit: Option<Arc<super::audit::AuditLog>>,
    /// Ends the agents' background shell jobs with their conversations
    /// and at the stop.
    pub shell_jobs: Arc<super::shell_jobs::ShellJobs>,
}

/// What the registry reports that the daemon's agents are told: the
/// receivers its tasks read once the agents exist (a report made before
/// waits in its channel).
pub struct Deliveries {
    /// Each helper's ending to tell its parent.
    pub endings: mpsc::UnboundedReceiver<crate::mobs::endings::Ended>,
    /// Each helper's run at its limit, for its checkpoint.
    pub checkpoints: mpsc::UnboundedReceiver<crate::mobs::endings::LimitReached>,
    /// Each helper's answer to the user's direct message, for its caller.
    pub replied: mpsc::UnboundedReceiver<crate::mobs::direct::Replied>,
}

/// How `/btw` builds the model client of a session's model identity: the
/// daemon's factory and the realm's configuration as it is at the call
/// (a model's alias written after the start, by `/model` or by a model
/// list read once the daemon serves, is in it; `config`, the start's, only
/// when the realm's cannot be read), as the classifier's are built
/// (`crate::bootstrap`'s classifier), or the client a test installed.
fn side_clients(
    factory: meerkat::AgentFactory,
    config: meerkat_core::Config,
    realm_config: Arc<crate::bootstrap::RealmConfigStore>,
    llm_override: Option<Arc<dyn meerkat::LlmClient>>,
    endpoints: Arc<crate::endpoints::EndpointRegistry>,
) -> super::btw::SideClients {
    Arc::new(move |identity| {
        let factory = factory.clone();
        let config = config.clone();
        let llm_override = llm_override.clone();
        let realm_config = Arc::clone(&realm_config);
        // `/btw` asks the agent's model: its endpoint's list must allow it
        // (a conversation resumed on a model the list does not allow).
        let allowed = endpoints
            .check_identity(&identity)
            .map_err(|err| format!("{err}; pick an allowed model with /model"));
        Box::pin(async move {
            allowed?;
            match llm_override {
                Some(client) => Ok(client),
                None => {
                    let config = crate::bootstrap::current_config(&realm_config, config).await;
                    factory
                        .build_llm_client_for_identity(&config, &identity)
                        .await
                        .map_err(|err| err.to_string())
                }
            }
        })
    })
}

/// How the daemon composes its approval side (tests vary it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PolicyOptions {
    /// Leave the consequence-policy registry out (tests: what the engine
    /// does with a member whose durable binding names it).
    pub without_registry: bool,
    /// Tests: seat the agents and helpers with an earlier build's
    /// instructions ([`super::instructions::stale`]).
    #[cfg(any(test, feature = "test-support"))]
    pub stale_instructions: bool,
}

/// Compose the runtime and the mob host over `parts`, with what the
/// registry reports for the agents.
///
/// # Errors
///
/// [`DaemonError::Hosting`], [`DaemonError::Composition`],
/// [`DaemonError::Driver`], or [`DaemonError::Bootstrap`] when the
/// agent's tools cannot be composed.
pub fn compose(
    parts: Assembled,
    policy: PolicyOptions,
) -> Result<(Composed, Deliveries), DaemonError> {
    let instructions = parts.instructions();
    let Assembled {
        scope,
        realm_config,
        effective,
        choice,
        thinking,
        endpoints,
        confinement,
        persistence,
        backend,
        realm_lease,
        factory,
        mut approval,
        mcp_servers,
        mcp_sources: (mcp_sources, mcp_untrusted),
        project_inputs,
        memory,
        helper_max_depth,
        search_limits,
        llm_override,
        daemon_principal,
        tasks_db,
        notices,
        compaction,
        compact_prepare,
        context_window,
        layers,
        ..
    } = parts;
    // The `[auto]` compaction policy as the agent's threshold, for
    // the start-up model's window (a configured endpoint's own listing
    // first; unknown: the policy's fallback).
    let compact_threshold = compaction.trigger(context_window).threshold_override();
    // The agents' smart compaction: its instruction, its threshold on the
    // start-up model's window, the engine's own threshold as backstop.
    let prepare = Arc::new(super::prepare::Prepare::new(
        compact_prepare,
        &compaction,
        (context_window, &choice.model),
        memory,
    ));
    let mut notices = notices;
    notices.extend(prepare.startup_notice());
    let mut startup_notices = startup_notices(
        confinement.notices.iter().chain(&approval.info),
        approval.notices.drain(..),
        notices,
    );
    // The engine's decision events go to every attached client
    // (`rkat/approval_note`, forwarded once the consent surface exists).
    let approval_events = approval.events.take();
    let config_store = Arc::clone(&realm_config) as Arc<dyn ConfigStore>;
    // The agents' `skill_read` reads the skills an agent's session build
    // lists: this factory with the capabilities the agents' profile gives
    // a build (`super::mob::main_profile`), which decide the embedded
    // skills gated on them.
    let skills = Arc::new(crate::bootstrap::skills::SkillCatalog::new(
        factory
            .clone()
            .builtins(true)
            .shell(true)
            .comms(true)
            .schedule(false)
            .memory(memory),
        Arc::clone(&realm_config),
    ));
    let skill_tools = Arc::new(crate::tools::SkillToolDispatcher::new(
        Arc::clone(&skills) as Arc<dyn crate::tools::SkillHost>
    ));
    let allowed = Arc::new(endpoints.clone());
    let side_clients = side_clients(
        factory.clone(),
        effective.clone(),
        Arc::clone(&realm_config),
        llm_override.clone(),
        Arc::clone(&allowed),
    );
    // The compaction summary calls the agents' client wrapper measures,
    // which the agents' watchers take from the ledger.
    let summaries = super::compaction_call::SummaryCalls::new();
    // The empty replies it sees, pushed to the clients once they have a hub.
    let empty_replies = super::empty_reply::EmptyReplies::new();
    // The agents' background shell jobs, ended with their conversations
    // through the realm's job store.
    let shell_jobs = Arc::new(super::shell_jobs::ShellJobs::new(persistence.job_store()));
    // Whether the agents may start background shell jobs, as the approval
    // engine was given it from the confinement plan: what the tool texts
    // say, the members' tool policy withholds and the gate refuses.
    let background_jobs = approval.engine.background_jobs();
    let (runtime, mcp_service, adapters) = session_runtime(RuntimeParts {
        factory,
        effective: &effective,
        persistence,
        realm_config: &realm_config,
        realm_id: &scope.realm_id,
        backend: backend.as_str(),
        llm_override,
        endpoints: allowed,
        summaries: Arc::clone(&summaries),
        empty_replies: Arc::clone(&empty_replies),
        background_jobs,
    })?;

    let realm_root = scope.realm_root();
    let audit = open_audit(&realm_root, &mut startup_notices);
    // This build's instructions on a conversation an earlier one began.
    #[cfg(any(test, feature = "test-support"))]
    let revisions = if policy.stale_instructions {
        super::instructions::Instructions::stale(&runtime, audit.clone(), &realm_root)
    } else {
        super::instructions::Instructions::new(&runtime, audit.clone(), &realm_root)
    };
    #[cfg(not(any(test, feature = "test-support")))]
    let revisions = super::instructions::Instructions::new(&runtime, audit.clone(), &realm_root);
    // What the registry reports, each to a task made below or by the
    // daemon once its agents exist; a report made before its task runs
    // waits in its channel.
    let (gone_tx, gone_rx) = mpsc::unbounded_channel();
    let (seated_tx, seated_rx) = mpsc::unbounded_channel::<meerkat_core::SessionId>();
    let (ended_tx, ended_rx) = mpsc::unbounded_channel();
    let (checkpoints_tx, checkpoints_rx) = mpsc::unbounded_channel();
    let (replied_tx, replied_rx) = mpsc::unbounded_channel();
    let registry = Arc::new(HelperRegistry::persistent(&realm_root).with_outlets(
        crate::mobs::Outlets {
            gone: Some(gone_tx),
            seated: Some(crate::mobs::SeatedHook(Box::new(
                move |owner: &meerkat_core::SessionId| {
                    let _ = seated_tx.send(owner.clone());
                },
            ))),
            ended: Some(ended_tx),
            checkpoints: Some(checkpoints_tx),
            replied: Some(replied_tx),
        },
    ));
    let (diff_tx, diff_rx) = tokio::sync::mpsc::unbounded_channel();
    let notes = Arc::new(note_tools(&scope));
    // The agents' file watches: the daemon's process watches the
    // workspace (`watch_paths`), never the agent's shell.
    let (watches, watch_batches) =
        super::watches::Watches::new(scope.project_root.as_path().to_path_buf());
    let engine = Arc::clone(&approval.engine);
    let (origins, deferrable, reveals) =
        tool_origins(&runtime, &scope, &notes, &skill_tools, background_jobs)?;
    let Some(escalations) = approval.escalations.take() else {
        return Err(DaemonError::Approval(
            "the approval engine has no escalation channel".to_string(),
        ));
    };
    let (principal, decision_service) = consent(&runtime, daemon_principal.as_deref())?;
    let helper_endpoints = endpoints.as_slice().to_vec();
    // The layers were checked at load: both lists in force refused it.
    let helper_models: crate::config::helper_models::SharedHelperModels =
        Arc::new(parking_lot::RwLock::new(
            crate::config::helper_models::HelperModels::of(&layers).unwrap_or_default(),
        ));
    let instruction_files: crate::bootstrap::instructions::SharedFiles = Arc::new(
        parking_lot::RwLock::new(crate::config::registry::instruction_files_in_force(&layers)),
    );
    let web_search = crate::mobs::customizer::WebSearch::new(
        crate::config::registry::web_search_in_force(&layers),
    );
    // `agent.web_fetch`, and whether the shell's sandbox has the network:
    // `web_fetch` runs here, outside it, so it is offered only where the
    // shell could reach the web itself.
    let web_fetch_switch =
        crate::tools::WebFetchSwitch::new(crate::config::registry::web_fetch_in_force(&layers))
            .with_shell_network(confinement.shell_network());
    let web_fetch = Arc::new(crate::tools::WebFetchDispatcher::new());
    // `agent.show_file`: the agents (never a helper) may point the user's
    // side pane at a file.
    let show_file =
        super::preview::ShowFileSwitch::new(crate::config::registry::show_file_in_force(&layers));
    let show_files = Arc::new(super::preview::ShowFiles::new(show_file.clone()));
    let daemon_endpoints = endpoints.clone();
    // `assign` for every agent and helper, held to `helpers.max_live`; it
    // seats through the mob state made below.
    registry.set_max_live(crate::config::registry::helpers_live_in_force(&layers));
    let contacts = Arc::new(super::contacts::Contacts::new(
        Arc::clone(&registry),
        helper_max_depth,
    ));
    let assigner = Arc::new(super::assign::Assigner::new(
        Arc::clone(&registry),
        Arc::clone(&contacts),
    ));
    let assign_tools = Arc::new(crate::tools::AssignToolDispatcher::new(
        Arc::clone(&assigner) as Arc<dyn crate::tools::AssignHost>,
    ));
    // What the agents and helpers are told of ssh and git in their sandbox.
    let sandbox_note = confinement.home.instruction();
    let host = Arc::new(AgentHost {
        sandbox_note: sandbox_note.clone(),
        assign: Arc::clone(&assign_tools),
        scope: scope.clone(),
        notes: Arc::clone(&notes),
        skills: Arc::clone(&skill_tools),
        watches: Arc::clone(&watches),
        diff_tx,
        engine: Arc::clone(&engine),
        registry: Arc::clone(&registry),
        thinking: thinking.clone(),
        endpoints,
        instructions,
        instruction_files: Arc::clone(&instruction_files),
        search_limits,
        prepare: Arc::clone(&prepare),
        helper_models: Arc::clone(&helper_models),
        revisions: Arc::clone(&revisions),
        web_fetch_switch: web_fetch_switch.clone(),
        web_fetch: Arc::clone(&web_fetch),
        show_file: show_file.clone(),
        show_files: Arc::clone(&show_files),
    });
    let root_plan = RootPlan {
        model: choice.engine_model.clone(),
        provider: choice.engine_provider,
        self_hosted_server: choice.self_hosted_server.clone(),
        auth_binding: choice.auth_binding.clone(),
        mcp_servers,
        memory,
        registry: Arc::clone(&registry),
        thinking: choice.thinking.clone(),
        compact_threshold,
    };
    let agent_profile: crate::mobs::customizer::CurrentProfile = Arc::new(
        parking_lot::RwLock::new(super::mob::main_profile(&root_plan)),
    );
    let window_figures = WindowFigures {
        prepare: Arc::clone(&prepare),
        profile: Arc::clone(&agent_profile),
        policy: compaction,
    };
    let root = RootMember {
        mob: MOB_ID.into(),
        is_root: super::agents::is_agent,
        profile: AGENT_PROFILE.to_string(),
        current_profile: agent_profile,
        host,
        model: choice.engine_model.clone(),
        auth_binding: choice.auth_binding,
    };
    let project_root = scope.project_root.clone();
    let helper_skills = Arc::clone(&skill_tools);
    let helper_web_fetch = web_fetch_switch.clone();
    let helper_tools: HelperTools = Arc::new(move || {
        let files =
            FileToolDispatcher::new(project_root.clone(), None).with_search_limits(search_limits);
        // `agent.web_fetch` as it is at this helper's build.
        let fetch = helper_web_fetch.offered().then(|| Arc::clone(&web_fetch));
        helper_external_tools(files, &helper_skills, &assign_tools, fetch)
    });
    // The daemon follows its helpers: the registry's running set (and how
    // each ends), and each helper's session bound for the helpers it starts
    // in turn. Clients see the helpers' events on the mobs' own streams.
    let (spawning, spawning_rx) = mpsc::unbounded_channel();
    let profiles = Arc::new(crate::mobs::profiles::MobProfiles::default());
    // The imported MCP servers `/mcp login` marks while the daemon runs:
    // the sessions built from then on carry them marked.
    let mcp_marks = Arc::new(super::mcp_auth::McpMarks::default());
    let customizer = HelperCustomizer::new(
        Arc::clone(&registry),
        Arc::clone(&approval.engine),
        helper_tools,
        confinement.shell_env,
        spawning,
        helper_max_depth,
    )
    .with_root(root)
    .with_endpoints(helper_endpoints)
    .with_models(Arc::clone(&helper_models))
    .with_instruction_files(Arc::clone(&instruction_files))
    .with_web_search(web_search.clone())
    .with_profiles(Arc::clone(&profiles))
    .with_mcp_marks(Arc::clone(&mcp_marks))
    .with_sandbox_note(sandbox_note)
    .with_realm_config(realm_config.path().to_path_buf())
    .with_helper_persona(
        super::instructions::helper_sections(memory)
            .into_iter()
            .map(|section| revisions.seated(section))
            .collect::<Vec<_>>()
            .join("\n\n"),
    );
    // The members' tool policy from the engine's deny rules (tests may
    // leave it out).
    let registry_for_policy = (!policy.without_registry)
        .then(|| super::policy::registry(&engine))
        .transpose()
        .map_err(|err| DaemonError::Approval(err.to_string()))?;
    let customizer = match registry_for_policy {
        Some(_) => customizer.with_application_tool_policy(super::policy::binding()),
        None => customizer,
    };

    let state = mob_state(
        &runtime,
        customizer,
        registry_for_policy,
        &realm_root,
        &registry,
    )?;
    // `connect_helpers` across mobs: the pairs connected so far, their
    // sockets made at the start's check (`Links::reconcile`), each pair
    // ending with an end that leaves.
    let (links, links_problem) = super::links::Links::open(&realm_root);
    if let Some(problem) = links_problem {
        tracing::warn!(%problem, "no connections of helpers in different mobs this run");
        startup_notices.push(StartupNotice::warn(problem));
    }
    let links_task = links.follow(gone_rx);
    // The agent-facing mob tools (`mob_*`, `council`, …) reach a session
    // build through the builder's mob-tools slot. `MethodRouter::new` fills
    // it on the first connection, which is after the agent's spawn:
    // without this its build mounts only the operator family
    // (`retire_member`, …).
    //
    // The daemon's factory: an agent's build also gets its schedule tools
    // there, and both families are hidden until its conversation reveals
    // them ([`super::deferral`]). Every router installs the engine's
    // default factory, so the host's own router is made first and the
    // daemon's installed after it (and after every connection's, see
    // `Deferral::with_router`).
    //
    // The host's own router: the one entry a client's `decision/decide`
    // reaches the decision owner through (`dispatch_with_decision_event`,
    // which plain dispatch has no route for). Built after the mob state, so
    // it reuses it, as every connection's router does.
    let router = meerkat_rpc::router::MethodRouter::new(
        Arc::clone(&runtime),
        Arc::clone(&config_store),
        NotificationSink::noop(),
    )?;
    let deferral = Arc::new(super::deferral::Deferral::new(
        Arc::new(meerkat_mob_mcp::AgentMobToolSurfaceFactory::new(
            Arc::clone(&state),
        )),
        runtime.schedule_service(),
        deferrable,
        reveals,
        background_jobs,
    ));
    deferral.install(&runtime);
    bind_late(&Late {
        engine: &engine,
        registry: &registry,
        origins: &origins,
        state: &state,
        prepare: &prepare,
        links: &links,
        assigner: &assigner,
        profiles: &profiles,
        routes: &deferral.routes,
    });
    let decisions = Decisions::new(decision_service, principal, Some(Arc::new(router)))
        .map_err(DaemonError::Approval)?;
    let decisions_task = decisions.follow();
    bind_empty_replies(&empty_replies, &decisions);
    let mcp_auth = Arc::new(super::mcp_auth::McpAuth::new(
        mcp_service,
        &root_plan.mcp_servers,
        &mcp_sources,
        mcp_untrusted,
        adapters,
        Arc::clone(&decisions),
        mcp_marks,
    ));
    let diffs_task = Decisions::forward_diffs(&decisions, diff_rx);
    let ledger = ledger(&decisions, &realm_root, summaries);
    let (follower, destroyed_task) = follow_helpers(
        &state,
        &registry,
        &origins,
        &ledger,
        &decisions,
        (spawning_rx, seated_rx, &revisions),
    );
    let notes_task = forward_approval_notes(
        &decisions,
        &ledger,
        &engine,
        approval_events,
        Some((Arc::clone(&state), Arc::clone(&registry))),
    );
    // The start-up check of the classifier model: in the background,
    // bounded, never holding up the start.
    let probe_task = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move {
            let checked =
                tokio::time::timeout(std::time::Duration::from_mins(2), engine.reviewer().probe())
                    .await;
            if checked.is_err() {
                tracing::warn!("the classifier's start-up check did not finish in 120 s");
            }
        })
    };
    let (desk, desk_task) = Desk::spawn(
        Arc::clone(&decisions),
        engine.escalation_timeout(),
        escalations,
        Arc::downgrade(&engine),
    );

    Ok((
        Composed {
            runtime,
            config_store,
            realm_config,
            skills,
            state,
            root: root_plan,
            lease: realm_lease,
            scope,
            engine,
            desk,
            decisions,
            tasks: vec![
                desk_task,
                decisions_task,
                diffs_task,
                notes_task,
                follower,
                destroyed_task,
                probe_task,
                links_task,
            ],
            links,
            ledger,
            origins,
            deferral,
            watches,
            watch_batches,
            thinking,
            endpoints: daemon_endpoints,
            project_inputs,
            tasks_db,
            files: approval.files.take(),
            startup_notices,
            side_clients,
            helper_max_depth,
            prepare,
            window_figures,
            layers,
            helper_models,
            instruction_files,
            web_search,
            web_fetch: web_fetch_switch,
            show_file,
            show_files,
            profiles,
            revisions,
            mcp_auth,
            contacts,
            audit,
            shell_jobs,
        },
        Deliveries {
            endings: ended_rx,
            checkpoints: checkpoints_rx,
            replied: replied_rx,
        },
    ))
}

/// The audit log in the realm: owner-only, outside the workspace and every
/// grant of the agent's shell, secret to its file tools (see
/// [`super::audit`]); it follows a re-home. None, with a start-up notice,
/// when it cannot be opened.
fn open_audit(
    realm_root: &std::path::Path,
    startup_notices: &mut Vec<StartupNotice>,
) -> Option<Arc<super::audit::AuditLog>> {
    match super::audit::AuditLog::open(realm_root) {
        Ok(log) => Some(log),
        Err(err) => {
            tracing::warn!(error = %err, "no audit log this run");
            startup_notices.push(StartupNotice::warn(format!("no audit log this run: {err}")));
            None
        }
    }
}

/// What [`bind_late`] binds.
struct Late<'a> {
    engine: &'a Arc<ApprovalEngine>,
    registry: &'a Arc<HelperRegistry>,
    origins: &'a Arc<DaemonToolOrigins>,
    state: &'a Arc<MobMcpState>,
    prepare: &'a Arc<super::prepare::Prepare>,
    links: &'a Arc<super::links::Links>,
    assigner: &'a Arc<super::assign::Assigner>,
    profiles: &'a Arc<crate::mobs::profiles::MobProfiles>,
    routes: &'a Arc<super::deferral::ForkRoutes>,
}

/// Every handle the composition binds after it is built, in one place.
/// Everything else is passed at construction; these cannot be, since each
/// needs something that is built from it or after it. The order of the
/// daemon's start:
///
/// 1. Here, once the mob state and the mob tools exist, before any mob is
///    restored or any agent runs:
///    - the approval engine learns of the registry (its forget hook, the
///      agents' scratch directories) and of the tool catalogs (the origins
///      and their forget hook). The engine is built by the bootstrap,
///      ahead of the runtime the catalogs read and of every handle of the
///      daemon's;
///    - the smart compaction, the connections across mobs, `assign` (with
///      its connector and contacts) and the mobs' definitions reach the mob
///      state. Each is part of the customizer or the tools the mob state
///      is built over;
///    - `assign` forks through the mob tools' routes, built over the mob
///      state.
/// 2. In [`crate::mobs::install_mob_hooks`], as the mob state is made: the
///    helpers' endings reach the mob state and owe their retires to the
///    registry that holds them.
/// 3. In the daemon's start, once its agents exist (`bind_agents` in
///    [`super`]): what reads the agents (the contacts' roster, the
///    bindings' saving hook, the approval engine's attendance, agent peers,
///    settings files and audit) and the endings' input probe, which reads
///    the registry that holds them. [`super::agents::Agents::new`] binds
///    the instructions' bring-up hook to the agents it makes.
fn bind_late(late: &Late<'_>) {
    let Late {
        engine,
        registry,
        origins,
        state,
        prepare,
        links,
        assigner,
        profiles,
        routes,
    } = *late;
    let forget = Arc::downgrade(registry);
    engine.add_forget_hook(Arc::new(move |session: &meerkat_core::SessionId| {
        if let Some(registry) = forget.upgrade() {
            registry.forget_session(session);
        }
    }));
    // The gate treats each agent's scratch directory as its sessions' own.
    let scratch = Arc::downgrade(registry);
    if !engine
        .grants()
        .set_scratch(Arc::new(move |session: &meerkat_core::SessionId| {
            scratch
                .upgrade()
                .and_then(|registry| registry.scratch_of_session(session))
        }))
    {
        tracing::warn!("the approval engine already knows the agents' scratch directories");
    }
    if !engine.set_tool_origins(Arc::clone(origins) as Arc<dyn crate::approval::ToolOrigins>) {
        tracing::warn!("the approval engine already knows its tool catalogs");
    }
    let forget = Arc::downgrade(origins);
    engine.add_forget_hook(Arc::new(move |session: &meerkat_core::SessionId| {
        if let Some(origins) = forget.upgrade() {
            origins.forget(session);
        }
    }));
    prepare.bind(state);
    links.bind(state);
    assigner.bind(state, links);
    // Bound before any spawn: a spawn by a profile's name the follower
    // has not read yet is read for at once. A spawn by an agent's tool
    // call reaches the customizer only after the engine's restore, so
    // that read never waits behind it.
    profiles.bind(state);
    assigner.fork_through(Arc::clone(routes));
}

/// What a client shows when it first attaches (`rkat/notices`): the
/// confinement's and the approval setup's observations, then the rules'
/// and the bootstrap's warnings.
fn startup_notices<'a>(
    observations: impl Iterator<Item = &'a String>,
    rules: impl Iterator<Item = String>,
    bootstrap: Vec<String>,
) -> Vec<StartupNotice> {
    observations
        .map(|text| StartupNotice::info(text.clone()))
        .chain(rules.chain(bootstrap).map(StartupNotice::warn))
        .collect()
}

/// What [`session_runtime`] is made of.
struct RuntimeParts<'a> {
    factory: meerkat::AgentFactory,
    effective: &'a meerkat_core::Config,
    persistence: meerkat::PersistenceBundle,
    realm_config: &'a Arc<crate::bootstrap::RealmConfigStore>,
    realm_id: &'a str,
    backend: &'a str,
    llm_override: Option<Arc<dyn meerkat::LlmClient>>,
    /// The endpoints whose lists every agent's request is checked against.
    endpoints: Arc<crate::endpoints::EndpointRegistry>,
    /// Where the agents' client wrapper records compaction summary calls.
    summaries: Arc<super::compaction_call::SummaryCalls>,
    /// What the agents' client wrapper tells of an empty reply.
    empty_replies: Arc<super::empty_reply::EmptyReplies>,
    /// Whether the agents may start background shell jobs (how the
    /// client wrapper words `shell`).
    background_jobs: crate::approval::policy::BackgroundJobs,
}

/// Each agent turn's empty reply goes to every client
/// ([`super::protocol::EMPTY_REPLY`]), at once: ahead of the engine's
/// retry or failure event of the same turn, which the engine sends only
/// after the call returned.
fn bind_empty_replies(replies: &super::empty_reply::EmptyReplies, decisions: &Arc<Decisions>) {
    let decisions = Arc::downgrade(decisions);
    let bound = replies.bind(Box::new(move |note: &super::protocol::EmptyReplyNote| {
        if let Some(decisions) = decisions.upgrade() {
            decisions.broadcast(super::protocol::EMPTY_REPLY, note);
        }
    }));
    if !bound {
        tracing::warn!("the empty replies' outlet was bound already");
    }
}

/// The session runtime over the realm, as `rkat-rpc` composes it.
///
/// With it, the MCP logins' service and the custody of every MCP adapter
/// the factory's constructions make ([`super::mcp_auth`]): the service is
/// realm-less, and its MCP OAuth authority is the factory's resolver, so
/// the agents' connections and the logins address one credential slot per
/// server for every workspace of the user. The authority is the runtime's
/// AuthMachine pair as the engine's own default resolver takes it, from
/// the persistence bundle before the runtime is built.
fn session_runtime(
    parts: RuntimeParts<'_>,
) -> Result<
    (
        Arc<SessionRuntime>,
        Option<meerkat::HostAuthService>,
        Arc<super::mcp_auth::Adapters>,
    ),
    DaemonError,
> {
    let RuntimeParts {
        factory,
        effective,
        persistence,
        realm_config,
        realm_id,
        backend,
        llm_override,
        endpoints,
        summaries,
        empty_replies,
        background_jobs,
    } = parts;
    persistence.require_hosting_mode(effective.storage.hosting_mode())?;
    let adapters = Arc::new(super::mcp_auth::Adapters::default());
    // Each construction's adapter is the daemon's to retry and to watch,
    // and its calls refused for want of authorization explain themselves.
    let factory = factory
        .with_mcp_adapter_custody(Arc::clone(&adapters) as Arc<dyn meerkat::McpAdapterCustody>)
        .with_mcp_adapter_composer(Arc::clone(&adapters) as Arc<dyn meerkat::McpAdapterComposer>);
    let mcp_service = match factory.resolution_provider_auth_persistence() {
        Ok(Some(store)) => Some(meerkat::HostAuthService::new(
            store,
            persistence
                .runtime_adapter()
                .provider_auth_runtime_authority(),
        )),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(error = %err, "no credential store: MCP servers cannot be logged into");
            None
        }
    };
    let factory = match mcp_service
        .as_ref()
        .map(meerkat::HostAuthService::mcp_oauth_authority)
    {
        Some(Ok(authority)) => {
            factory.mcp_auth_resolver(Arc::new(authority) as Arc<dyn meerkat::McpAuthResolver>)
        }
        Some(Err(err)) => {
            tracing::warn!(error = %err, "no MCP OAuth authority: the agents' MCP servers connect without credentials");
            factory
        }
        None => factory,
    };
    let config_store = Arc::clone(realm_config) as Arc<dyn ConfigStore>;
    let runtime = SessionRuntime::new_with_config_store(
        factory,
        effective.clone(),
        Arc::clone(&config_store),
        effective.max_sessions(),
        persistence,
        NotificationSink::noop(),
    )?;
    runtime.set_realm_context(
        meerkat_core::connection::RealmId::parse(realm_id.to_string()).ok(),
        None,
        Some(backend.to_string()),
    );
    runtime.set_config_runtime(Arc::new(ConfigRuntime::new(
        config_store,
        realm_config.state_path().to_path_buf(),
    )));
    runtime.set_default_llm_client(llm_override);
    // Every agent's and helper's requests carry tool schemas every dialect
    // accepts (a Gemini model behind an OpenAI-compatible proxy refuses a
    // property without a `type`), and none goes out on a model its
    // endpoint's `endpoints.<name>.models` does not allow; their
    // compaction summary calls are measured; an empty reply is told
    // (`empty_reply`).
    runtime.set_agent_llm_client_decorator(Some(super::schema_compat::decorator(
        endpoints,
        summaries,
        empty_replies,
        background_jobs,
    )));
    Ok((Arc::new(runtime), mcp_service, adapters))
}

/// The principal the daemon decides as (`[daemon] principal`) and the
/// runtime's durable decisions, which the realm must keep: approval
/// requests reach the clients as decisions.
fn consent(
    runtime: &SessionRuntime,
    principal: Option<&str>,
) -> Result<(Principal, meerkat_runtime::decision::DurableDecisionService), DaemonError> {
    let principal = Principal::from_config(principal)
        .map_err(|err| DaemonError::Approval(format!("[daemon] principal: {err}")))?;
    let service = runtime.decision_service();
    if !service.is_available() {
        return Err(DaemonError::Approval(
            "the realm keeps no durable decisions (an ephemeral persistence); approval requests could not reach a client".to_string(),
        ));
    }
    Ok((principal, service))
}

/// The members' tool catalogs the gate judges calls by, with the tools an
/// agent's requests leave out until it searches for them and each
/// conversation's reveals. The tools' names come from one agent's set
/// (every agent's has the same ones).
fn tool_origins(
    runtime: &Arc<SessionRuntime>,
    scope: &RuntimeScope,
    notes: &Arc<NoteToolDispatcher>,
    skills: &Arc<crate::tools::SkillToolDispatcher>,
    jobs: crate::approval::policy::BackgroundJobs,
) -> Result<
    (
        Arc<DaemonToolOrigins>,
        Arc<super::deferral::Deferrable>,
        Arc<super::deferral::reveal::Reveals>,
    ),
    DaemonError,
> {
    // `web_fetch` and `show_file` named whatever `agent.web_fetch` and
    // `agent.show_file` are now: a later change of either offers the tool
    // to the builds from then on.
    let catalog = agent_tools(
        FileToolDispatcher::new(scope.project_root.clone(), None),
        notes,
        skills,
        None,
        Some(Arc::new(crate::tools::WebFetchDispatcher::new())),
        Some(Arc::new(crate::tools::ShowFileDispatcher::new(
            "",
            Arc::new(crate::tools::NoShows) as Arc<dyn crate::tools::ShowFileHost>,
        ))),
    )?;
    let deferrable = Arc::new(super::deferral::Deferrable::new());
    let reveals = Arc::new(super::deferral::reveal::Reveals::new(&scope.realm_root()));
    let search = Arc::new(super::deferral::reveal::SearchTool::new(
        meerkat_core::SessionId::new(),
        Arc::clone(&reveals),
        Arc::clone(&deferrable),
    ));
    let origins = Arc::new(DaemonToolOrigins::new(
        runtime.session_service(),
        &[catalog, search],
        Arc::clone(&deferrable),
        jobs,
    ));
    Ok((origins, deferrable, reveals))
}

/// The mob host: the runtime's sessions, the members' tool policy (unless
/// the policy registry is left out), the realm's storage, the work graph,
/// the default LLM client, detached owners and the helpers' spawn
/// customizer; set as the runtime's mob state before any
/// `MethodRouter::new`, which would compose a default one.
fn mob_state(
    runtime: &Arc<SessionRuntime>,
    customizer: HelperCustomizer,
    registry_for_policy: Option<Arc<meerkat_core::ToolConsequencePolicyRegistry>>,
    realm_root: &std::path::Path,
    registry: &Arc<HelperRegistry>,
) -> Result<Arc<MobMcpState>, DaemonError> {
    let llm_provider: Arc<dyn Fn() -> Option<Arc<dyn meerkat::LlmClient>> + Send + Sync> =
        Arc::new({
            let runtime = Arc::downgrade(runtime);
            move || runtime.upgrade()?.default_llm_client()
        });
    let workgraph = (runtime.workgraph_store().kind() != meerkat::WorkGraphStoreKind::Disabled)
        .then(|| {
            runtime
                .workgraph_service()
                .unwrap_or_else(|_| meerkat::WorkGraphService::new(runtime.workgraph_store()))
        });
    let state = MobMcpState::new_with_runtime_adapter(
        runtime.session_service(),
        Some(runtime.runtime_adapter()),
        meerkat_mob::MobControlPrincipal::Owner,
    )?;
    let state = match registry_for_policy {
        Some(registry) => state
            .with_tool_consequence_policy_registry(registry)
            .with_child_application_tool_policy(super::policy::binding()),
        None => state,
    };
    let state = state
        .with_persistent_storage_root(Some(realm_root.to_path_buf()))
        .with_workgraph_service(workgraph)
        .with_default_llm_client_provider(Some(llm_provider))
        .with_detached_owner_host(Arc::new(
            meerkat_rpc::detached_owner::RpcDetachedOwnerHost::new(runtime),
        ))
        .with_child_spawn_member_customizer(Arc::new(customizer))
        .into_shared();
    crate::mobs::install_mob_hooks(&state, registry);
    if let Err(error) = state.bind_continuations(
        runtime.runtime_delivery_inbox(),
        runtime.continuation_bindings(),
    ) {
        tracing::warn!(%error, "fork_off and council run in the turn: continuation owner not bound");
    }
    // The engine's WorkGraph Flow reconciler is not started. Nothing here
    // can create a flow binding for it to recover (the
    // `meerkat_workgraph_flow_*` tools exist only on the engine's public MCP
    // surface, which this daemon does not serve). Through Meerkat 0.9.19 its
    // loop never slept once the mob's machine state had changed (one core
    // busy in an idle daemon; lukacf/meerkat#2651, `docs/evidence.md`, "An
    // idle daemon at 100% CPU"); 0.9.20 fixed it (`meerkat-mob-mcp`
    // `workgraph_flow.rs`: each pass brings its state receivers up to date
    // before it waits), but nothing here needs the reconciler, so it stays
    // off.
    runtime.set_mob_state(Arc::clone(&state));
    Ok(state)
}

/// Every model call of every agent, helper and classifier is counted
/// here; a conversation's new record (its totals and the gauge) goes to
/// every client; `summaries` are the compaction summary calls the agents'
/// client wrapper measures.
fn ledger(
    decisions: &Arc<Decisions>,
    realm_root: &std::path::Path,
    summaries: Arc<super::compaction_call::SummaryCalls>,
) -> Arc<super::usage::Ledger> {
    let decisions = Arc::downgrade(decisions);
    super::usage::Ledger::with_summaries(
        realm_root,
        summaries,
        move |session: &meerkat_core::SessionId, record: &super::usage::Record| {
            if let Some(decisions) = decisions.upgrade() {
                decisions.broadcast(
                    super::protocol::COST,
                    &super::protocol::CostNote {
                        session_id: session.clone(),
                        cost: record.cost.clone(),
                        context: record.context,
                    },
                );
            }
        },
    )
}

/// The daemon follows its helpers once each: their usage, their run ends
/// (the tool catalog is read then) and their sessions (for nesting).
/// Clients see the helpers' events on the mobs' own streams, and open a
/// mob's stream once the daemon follows a helper in it (`rkat/mob`)
/// instead of listing the mobs again and again. Returns the follower's
/// task and the one that tells the clients of destroyed mobs.
fn follow_helpers(
    state: &Arc<MobMcpState>,
    registry: &Arc<HelperRegistry>,
    origins: &Arc<DaemonToolOrigins>,
    ledger: &Arc<super::usage::Ledger>,
    decisions: &Arc<Decisions>,
    (spawning, mut changes, revisions): (
        mpsc::UnboundedReceiver<crate::mobs::customizer::Spawning>,
        mpsc::UnboundedReceiver<meerkat_core::SessionId>,
        &Arc<super::instructions::Instructions>,
    ),
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    // Each change of a conversation's seated helpers (the registry's
    // seated hook) goes to its clients as the whole list: a client's live
    // helpers are the daemon's. One task reads and sends them in the
    // order the changes came.
    tokio::spawn({
        let state = Arc::downgrade(state);
        let decisions = Arc::downgrade(decisions);
        let registry = Arc::downgrade(registry);
        async move {
            while let Some(owner) = changes.recv().await {
                let (Some(state), Some(decisions), Some(registry)) =
                    (state.upgrade(), decisions.upgrade(), registry.upgrade())
                else {
                    break;
                };
                let Some(agent) = registry.root_of_session(&owner) else {
                    continue;
                };
                let helpers = crate::mobs::seated_for(&state, &registry, &owner)
                    .await
                    .into_iter()
                    .map(|(_, tag)| tag.path)
                    .collect();
                decisions.broadcast(
                    super::protocol::SEATED,
                    &super::protocol::SeatedHelpers {
                        agent: agent.member.to_string(),
                        session_id: owner,
                        helpers,
                    },
                );
            }
        }
    });
    let helper_events = Arc::new(
        super::approvals::HelperEvents::new(
            super::approvals::CatalogReads::of(origins),
            Arc::clone(ledger),
            {
                let decisions = Arc::downgrade(decisions);
                move |mob: &meerkat_mob::MobId, change| {
                    if let Some(decisions) = decisions.upgrade() {
                        decisions.broadcast(
                            super::protocol::MOB,
                            &super::protocol::MobNote {
                                mob_id: mob.clone(),
                                change,
                            },
                        );
                    }
                }
            },
        )
        .with_revisions(Arc::clone(revisions))
        .with_retired({
            let decisions = Arc::downgrade(decisions);
            let registry = Arc::downgrade(registry);
            move |tag: &crate::mobs::HelperTag| {
                // The agent at the top of its nesting: its clients show it.
                let (Some(decisions), Some(agent)) = (
                    decisions.upgrade(),
                    registry
                        .upgrade()
                        .and_then(|registry| registry.root_of_session(&tag.owner)),
                ) else {
                    return;
                };
                decisions.broadcast(
                    super::protocol::HELPER_ENDED,
                    &super::protocol::HelperEnded {
                        agent: agent.member.to_string(),
                        session_id: tag.owner.clone(),
                        path: tag.path.clone(),
                        ending: super::protocol::HelperEnding::Retired,
                        how: super::protocol::HelperEnding::Retired.to_string(),
                        told: None,
                    },
                );
            }
        }),
    );
    let mut destroyed = registry.destroyed_mobs();
    let destroyed_task = tokio::spawn({
        let helper_events = Arc::clone(&helper_events);
        async move {
            loop {
                match destroyed.recv().await {
                    Ok(mob) => helper_events.mob_destroyed(&mob),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    let follower = tokio::spawn(crate::mobs::follow::watch(
        Arc::downgrade(state),
        Arc::clone(registry),
        helper_events,
        spawning,
    ));
    (follower, destroyed_task)
}

/// The note tools every agent shares (one store per scope).
fn note_tools(scope: &RuntimeScope) -> NoteToolDispatcher {
    NoteToolDispatcher::new(
        Some(NoteStore::open(scope.global.notes_dir(), Scope::User)),
        NoteStore::open(
            crate::memory::workspace_notes_dir(&scope.realm_root()),
            Scope::Workspace,
        ),
    )
}

/// What the daemon supplies for its agents on every spawn and rebuild
/// ([`crate::mobs::customizer::RootHost`]).
struct AgentHost {
    /// `assign` (one for every agent: the caller is the call's session).
    assign: Arc<crate::tools::AssignToolDispatcher>,
    scope: RuntimeScope,
    notes: Arc<NoteToolDispatcher>,
    skills: Arc<crate::tools::SkillToolDispatcher>,
    watches: Arc<super::watches::Watches>,
    diff_tx: tokio::sync::mpsc::UnboundedSender<(String, crate::tools::FileDiff)>,
    engine: Arc<ApprovalEngine>,
    registry: Arc<HelperRegistry>,
    thinking: ThinkingTable,
    endpoints: crate::endpoints::EndpointRegistry,
    instructions: crate::bootstrap::InstructionSources,
    /// `instructions.files` in force now.
    instruction_files: crate::bootstrap::instructions::SharedFiles,
    /// `[search]`: how far the file tools' searches go.
    search_limits: crate::tools::SearchLimits,
    /// Where the agents' `compact_ready` goes.
    prepare: Arc<super::prepare::Prepare>,
    /// What the agents are told of their helpers' models.
    helper_models: crate::config::helper_models::SharedHelperModels,
    /// How this build's own sections are seated (tests: an earlier
    /// build's).
    revisions: Arc<super::instructions::Instructions>,
    /// `agent.web_fetch` in force, with the shell's network.
    web_fetch_switch: crate::tools::WebFetchSwitch,
    /// `web_fetch` (one for every agent and helper: it holds no state).
    web_fetch: Arc<crate::tools::WebFetchDispatcher>,
    /// `agent.show_file` in force.
    show_file: super::preview::ShowFileSwitch,
    /// Where the agents' `show_file` goes.
    show_files: Arc<super::preview::ShowFiles>,
    /// The line on ssh and git in the sandbox
    /// ([`crate::bootstrap::confinement::HomeGrants::instruction`]).
    sandbox_note: Option<String>,
}

impl crate::mobs::customizer::RootHost for AgentHost {
    /// The agent's file, note, skill and watch tools, and `web_fetch` when
    /// `agent.web_fetch` and the shell's sandbox allow it at this build.
    fn tools(&self, identity: &meerkat_mob::AgentIdentity) -> Arc<dyn AgentToolDispatcher> {
        let diffs = tagged_diffs(
            identity.to_string(),
            self.diff_tx.clone(),
            Arc::downgrade(&self.watches),
        );
        let watch = Arc::new(crate::tools::WatchToolDispatcher::new(
            identity.to_string(),
            Arc::clone(&self.watches) as Arc<dyn crate::tools::WatchHost>,
        ));
        // The agent's own write is marked before the file changes (and again
        // with its diff): its watches never see the change first.
        let mark: crate::tools::WriteMark = {
            let agent = identity.to_string();
            let watches = Arc::downgrade(&self.watches);
            Arc::new(move |path: &std::path::Path| {
                if let Some(watches) = watches.upgrade() {
                    watches.own_write(&agent, path);
                }
            })
        };
        let files = FileToolDispatcher::new(self.scope.project_root.clone(), Some(diffs))
            .with_search_limits(self.search_limits)
            .with_write_mark(mark);
        let compact = Arc::new(crate::tools::CompactToolDispatcher::new(
            identity.to_string(),
            Arc::clone(&self.prepare) as Arc<dyn crate::tools::CompactHost>,
        ));
        // `show_file` for this agent when `agent.show_file` is on at this
        // build (a helper's tools never have it: `helper_external_tools`).
        let show = self.show_file.offered().then(|| {
            Arc::new(crate::tools::ShowFileDispatcher::new(
                identity.to_string(),
                Arc::clone(&self.show_files) as Arc<dyn crate::tools::ShowFileHost>,
            ))
        });
        match agent_tools(
            files,
            &self.notes,
            &self.skills,
            Some((watch, compact, Arc::clone(&self.assign))),
            self.web_fetch_switch
                .offered()
                .then(|| Arc::clone(&self.web_fetch)),
            show,
        ) {
            Ok(tools) => tools,
            Err(err) => {
                // The same composition succeeded at start for the catalog;
                // an agent without its file tools still has the engine's.
                tracing::error!(error = %err, agent = %identity, "the agent's file tools could not be composed");
                Arc::new(meerkat_tools::EmptyToolDispatcher) as Arc<dyn AgentToolDispatcher>
            }
        }
    }

    /// The persona, the agents', the deferral's and the compaction's
    /// notes, the instruction files and the notes index.
    fn instructions(&self, identity: &meerkat_mob::AgentIdentity) -> Vec<String> {
        let mut sections: Vec<String> = super::instructions::agent_sections(
            identity.as_str(),
            self.prepare.memory(),
            self.engine.background_jobs(),
        )
        .into_iter()
        .map(|section| self.revisions.seated(section))
        .collect();
        // One line; a change of the settings later reaches a live agent as
        // a note.
        sections.push(self.helper_models.read().instruction());
        sections.extend(self.sandbox_note.clone());
        sections.extend(
            self.instructions
                .clone()
                .with_files(self.instruction_files.read().clone())
                .render(),
        );
        sections.extend(prompt_index(self.notes.user(), self.notes.workspace()));
        sections
    }

    /// The daemon's gate (`RootGate`: the tiers, rules, classifier and
    /// modes, consent through the approval store).
    fn admission(&self, key: &HelperKey) -> Option<Arc<dyn meerkat_core::ToolDispatchAdmission>> {
        Some(Arc::new(RootGate::new(
            Arc::clone(&self.engine),
            Arc::clone(&self.registry),
            key.clone(),
        )))
    }

    /// The `[thinking]` of the identity's model on its endpoint.
    fn thinking(
        &self,
        identity: &meerkat_core::SessionLlmIdentity,
    ) -> crate::mobs::customizer::RootThinking {
        let endpoint = crate::endpoints::endpoint_of(
            identity.provider,
            identity.auth_binding.as_ref(),
            &self.endpoints,
        );
        crate::mobs::customizer::RootThinking::Set(self.thinking.resolve(
            endpoint.as_deref(),
            identity.provider,
            &identity.model,
        ))
    }
}

/// A helper's external tools: its file tools, the shared skill tool (a
/// helper's prompt lists the skills too), `assign`, and `web_fetch` when
/// `fetch` holds it. The file tools alone when they cannot be composed
/// (they could at start, for the agents).
fn helper_external_tools(
    files: FileToolDispatcher,
    skills: &Arc<crate::tools::SkillToolDispatcher>,
    assign: &Arc<crate::tools::AssignToolDispatcher>,
    fetch: Option<Arc<crate::tools::WebFetchDispatcher>>,
) -> Arc<dyn AgentToolDispatcher> {
    let files = Arc::new(files);
    let mut builder = ToolGatewayBuilder::new()
        .add_dispatcher(Arc::clone(&files) as Arc<dyn AgentToolDispatcher>)
        .add_dispatcher(Arc::clone(skills) as Arc<dyn AgentToolDispatcher>)
        .add_dispatcher(Arc::clone(assign) as Arc<dyn AgentToolDispatcher>);
    if let Some(fetch) = fetch {
        builder = builder.add_dispatcher(fetch as Arc<dyn AgentToolDispatcher>);
    }
    match builder.build() {
        Ok(gateway) => Arc::new(gateway),
        Err(err) => {
            tracing::error!(error = %err, "a helper's skill tool could not be composed");
            files
        }
    }
}

/// One agent's own watch tools and `compact_ready`, and `assign`.
type AgentOwn = (
    Arc<crate::tools::WatchToolDispatcher>,
    Arc<crate::tools::CompactToolDispatcher>,
    Arc<crate::tools::AssignToolDispatcher>,
);

/// One agent's external tools: its own file tools (`files`, reporting
/// every change they make as a diff the clients show), the shared note
/// and skill tools, its watch tools and its `compact_ready`, behind one
/// gateway, `web_fetch` when `fetch` holds it and `show_file` when `show`
/// does. Without `own` (the catalog read at start) the watch tools and
/// `compact_ready` are named over hosts that do nothing.
fn agent_tools(
    files: FileToolDispatcher,
    notes: &Arc<NoteToolDispatcher>,
    skills: &Arc<crate::tools::SkillToolDispatcher>,
    own: Option<AgentOwn>,
    fetch: Option<Arc<crate::tools::WebFetchDispatcher>>,
    show: Option<Arc<crate::tools::ShowFileDispatcher>>,
) -> Result<Arc<dyn AgentToolDispatcher>, DaemonError> {
    let files = Arc::new(files);
    let (watch, compact, assign) = own.unwrap_or_else(|| {
        (
            Arc::new(crate::tools::WatchToolDispatcher::new(
                "",
                Arc::new(NoWatches) as Arc<dyn crate::tools::WatchHost>,
            )),
            Arc::new(crate::tools::CompactToolDispatcher::new(
                "",
                Arc::new(crate::tools::NoCompactions) as Arc<dyn crate::tools::CompactHost>,
            )),
            Arc::new(crate::tools::AssignToolDispatcher::new(
                Arc::new(crate::tools::NoAssignments) as Arc<dyn crate::tools::AssignHost>,
            )),
        )
    });
    let mut builder = ToolGatewayBuilder::new()
        .add_dispatcher(files as Arc<dyn AgentToolDispatcher>)
        .add_dispatcher(Arc::clone(notes) as Arc<dyn AgentToolDispatcher>)
        .add_dispatcher(Arc::clone(skills) as Arc<dyn AgentToolDispatcher>)
        .add_dispatcher(watch as Arc<dyn AgentToolDispatcher>)
        .add_dispatcher(compact as Arc<dyn AgentToolDispatcher>)
        .add_dispatcher(assign as Arc<dyn AgentToolDispatcher>);
    if let Some(fetch) = fetch {
        builder = builder.add_dispatcher(fetch as Arc<dyn AgentToolDispatcher>);
    }
    if let Some(show) = show {
        builder = builder.add_dispatcher(show as Arc<dyn AgentToolDispatcher>);
    }
    let gateway = builder.build().map_err(TuiError::ToolGateway)?;
    Ok(Arc::new(gateway))
}

/// The watch host of the tool catalog read at start: it watches nothing.
struct NoWatches;

impl crate::tools::WatchHost for NoWatches {
    fn watch(&self, _agent: &str, _patterns: &[String], _once: bool) -> Result<u64, String> {
        Err("no watches here".to_string())
    }

    fn unwatch(&self, _agent: &str, _id: Option<u64>) -> usize {
        0
    }
}

/// A sender of file changes that forwards each to `all` tagged with
/// `agent` (until either end is gone).
fn tagged_diffs(
    agent: String,
    all: tokio::sync::mpsc::UnboundedSender<(String, crate::tools::FileDiff)>,
    watches: std::sync::Weak<super::watches::Watches>,
) -> tokio::sync::mpsc::UnboundedSender<crate::tools::FileDiff> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::tools::FileDiff>();
    tokio::spawn(async move {
        while let Some(diff) = rx.recv().await {
            // The agent's own write, marked again now that it is done
            // (`AgentHost::tools`): its watches do not report it back.
            if let Some(watches) = watches.upgrade() {
                watches.own_write(&agent, &diff.path);
            }
            if all.send((agent.clone(), diff)).is_err() {
                break;
            }
        }
    });
    tx
}

/// Push every event of the approval engine's `events` to the clients as
/// an [`ApprovalNote`](super::protocol::ApprovalNote) (classifier verdicts, pauses, the classifier's work),
/// and count each classifier call in `ledger` for the conversation whose
/// call it judged, until the engine is gone. A grant's note goes to the
/// agent it is for (`granted`: the mob and the helper registry).
fn forward_approval_notes(
    decisions: &Arc<Decisions>,
    ledger: &Arc<super::usage::Ledger>,
    engine: &Arc<ApprovalEngine>,
    events: Option<tokio::sync::mpsc::UnboundedReceiver<crate::approval::ApprovalEvent>>,
    granted: Option<(Arc<MobMcpState>, Arc<HelperRegistry>)>,
) -> tokio::task::JoinHandle<()> {
    let decisions = Arc::clone(decisions);
    let ledger = Arc::clone(ledger);
    let engine = Arc::clone(engine);
    tokio::spawn(async move {
        let Some(mut events) = events else {
            return;
        };
        while let Some(event) = events.recv().await {
            if let crate::approval::ApprovalEvent::Granted { session_id, note } = event {
                // The agent the grant is for (a dialog's "for this
                // session") is told what is now allowed, so it stops
                // avoiding it. The append lands when the agent's turn ends,
                // so it is its own task: this loop waits for no turn, and
                // the decisions, pauses and mode changes after it reach
                // the clients at once.
                if let Some((state, registry)) = granted.as_ref()
                    && let Some(key) = registry.root_of_session(&session_id)
                {
                    let state = Arc::clone(state);
                    tokio::spawn(async move {
                        if let Err(err) = super::agents::append_note(
                            &state,
                            key.member.as_str(),
                            super::local::SYSTEM_CONTEXT_SOURCE,
                            note,
                        )
                        .await
                        {
                            tracing::warn!(error = %err, "the agent could not be told about a grant");
                        }
                    });
                }
                continue;
            }
            if let crate::approval::ApprovalEvent::ClassifierUsage {
                session_id,
                model,
                usage,
            } = &event
            {
                ledger.classifier(session_id, model, usage).await;
                continue;
            }
            if let Some(note) = super::protocol::ApprovalNote::of(event) {
                decisions.broadcast(super::protocol::APPROVAL_NOTE, &note);
                // A decision moves the denial counters; a pause or a
                // resume the mode.
                if matches!(
                    note,
                    super::protocol::ApprovalNote::Decision { .. }
                        | super::protocol::ApprovalNote::Paused { .. }
                        | super::protocol::ApprovalNote::Resumed
                ) {
                    decisions.broadcast(
                        super::protocol::MODE,
                        &crate::approval::desk::ModeStatus::of(&engine),
                    );
                }
            }
        }
    })
}
