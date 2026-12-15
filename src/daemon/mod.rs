//! `rkat-tui-mob`: the workspace's mob daemon (`docs/mob-split.md`).
//!
//! The daemon embeds the engine through the shared bootstrap
//! ([`crate::bootstrap::assemble`]: realm, config layers, endpoints,
//! confinement plan, project trust, approval engine, instructions, MCP set
//! and factory) and composes Meerkat's JSON-RPC host on top of it: a `meerkat_rpc` [`SessionRuntime`] with this crate's own
//! [`MobMcpState`] ([`engine`]), one durable host-root mob member as the
//! agent ([`mob`]), and the engine's `MethodRouter` served
//! per connection over loopback TCP ([`serve`]), each connection first
//! proving it holds the daemon's token ([`handshake`]). Clients come and
//! go; the runtime, the mob and its members stay.
//!
//! Where to connect: the endpoint file
//! `<state>/rkat-tui/<workspace key>/mob.endpoint` ([`endpoint`], in the
//! user's state directory, never in the workspace; mode 0600, removed on
//! shutdown) holds the bound address, the per-daemon token and the pid. The
//! token is the whole access control, so it lives where the agent's
//! confined shell cannot read it.
//!
//! Approvals: every member's tool calls pass rkat-tui's approval
//! engine ([`approvals`]); a call that needs the human is held as a durable
//! decision, which the daemon pushes to every attached client
//! (`decision/notice`) and decides from a client's `decision/decide` as its
//! one configured principal ([`decisions`]); the permission mode and the
//! rules are reached through the daemon's own `rkat/*` methods ([`local`]);
//! the deny rules are the members' durable application tool policy
//! ([`policy`]).

pub mod activity;
pub mod agents;
pub mod approvals;
pub mod assign;
pub mod audit;
pub mod blank_text;
pub mod btw;
pub mod call_ids;
pub mod checkpoint;
pub mod comms_text;
pub mod compaction_call;
pub mod composed;
pub mod connect;
pub mod contacts;
pub mod context;
pub mod conversations;
pub mod core;
pub mod decisions;
pub mod deferral;
pub mod empty_reply;
pub mod endpoint;
pub mod engine;
pub mod handshake;
pub mod instructions;
pub mod lifecycle;
pub mod limits;
pub mod links;
pub mod local;
pub mod mcp_auth;
pub mod mob;
pub mod oom;
pub mod placement;
pub mod policy;
pub mod prepare;
pub mod preview;
pub mod protocol;
pub mod remote_wire;
pub mod schedules;
pub mod schema_compat;
pub mod seat_gate;
pub mod serve;
pub mod settings;
pub mod settings_watch;
pub mod shell_jobs;
pub mod storage;
pub mod tasks;
pub mod tool_texts;
pub mod usage;
pub mod waited;
pub mod watches;
pub mod wires;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use meerkat_core::ConfigStore;
use meerkat_mob_mcp::MobMcpState;
use meerkat_rpc::session_runtime::SessionRuntime;
use meerkat_store::RealmLeaseGuard;

use crate::bootstrap::{self, BootstrapOptions};
use crate::cli::Args;
use crate::error::TuiError;

pub use mob::FirstAgent;

/// The surface name the daemon's realm lease records.
pub const LEASE_SURFACE: &str = "rkat-tui-mob";

/// The mob the daemon hosts in its realm (one per workspace realm).
pub const MOB_ID: &str = "tui";

/// The agents' profile name (agents are named `main-<id>`, see
/// [`agents`]).
pub const AGENT_PROFILE: &str = "main";

/// The endpoint file name (in the workspace's directory under the user's
/// state directory, see [`endpoint::default_file`]).
pub const ENDPOINT_NAME: &str = "mob.endpoint";

/// The default listen address: loopback, an ephemeral port.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:0";

/// Command-line arguments of `rkat-tui-mob`: its own flags, then every
/// `rk` flag that shapes the engine (realm, model, endpoints,
/// confinement, trust, `--set`). The UI-only ones (`--resume`, `-c`, a
/// prompt, mouse) are refused.
#[derive(Parser, Debug, Clone)]
#[command(name = "rkat-tui-mob", version = crate::BUILD)]
#[command(
    about = "Experimental: the rkat-tui mob daemon. Serves Meerkat's JSON-RPC methods for one workspace over loopback TCP"
)]
pub struct DaemonCli {
    /// Loopback address to listen on (port 0: an ephemeral port). The
    /// bound address and the token clients must present are written to
    /// the endpoint file (see `--endpoint-file`).
    #[arg(long, value_name = "ADDR", default_value = DEFAULT_LISTEN)]
    pub listen: std::net::SocketAddr,

    /// Where to write the endpoint file (default:
    /// `$XDG_STATE_HOME/rkat-tui/<workspace key>/mob.endpoint`, else under
    /// `~/.local/state`). It holds the attach token: the daemon refuses a
    /// path the agent's confined shell could read.
    #[arg(long, value_name = "PATH")]
    pub endpoint_file: Option<PathBuf>,

    /// The engine flags shared with `rk`.
    #[command(flatten)]
    pub tui: Args,
}

impl DaemonCli {
    /// Refuse the `rk` flags that mean nothing to a daemon.
    ///
    /// # Errors
    ///
    /// [`DaemonError::Unsupported`] naming the first such flag.
    pub fn check(&self) -> Result<(), DaemonError> {
        let tui = &self.tui;
        let refused = [
            (tui.prompt.is_some(), "a prompt argument"),
            (tui.resume.is_some(), "--resume"),
            (tui.continue_last, "--continue"),
            (tui.attach.is_some(), "--attach"),
            (tui.attach_token_file.is_some(), "--attach-token-file"),
            (tui.attach_insecure, "--attach-insecure"),
            (tui.rehome.is_some(), "--rehome"),
            (tui.remove_state.is_some(), "--remove-state"),
        ];
        match refused.into_iter().find(|(given, _)| *given) {
            Some((_, flag)) => Err(DaemonError::Unsupported(flag)),
            None => Ok(()),
        }
    }
}

/// Why the daemon cannot start or serve.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// The shared bootstrap failed (realm, config, endpoints, confinement,
    /// trust, approval rules, MCP).
    #[error(transparent)]
    Bootstrap(Box<TuiError>),
    /// The realm declares a hosting mode its stores cannot provide.
    #[error("{0}")]
    Hosting(#[from] meerkat::HostingUnavailable),
    #[error("cannot compose the approval gate: {0}")]
    Approval(String),
    #[error("cannot compose the session runtime: {0}")]
    Composition(#[from] meerkat::surface::RuntimeBackedCompositionError),
    #[error("cannot attach the mob host: {0}")]
    Driver(#[from] meerkat_runtime::RuntimeDriverError),
    /// Creating, restoring or spawning into the mob failed.
    #[error("mob {mob}: {source}")]
    Mob {
        mob: String,
        #[source]
        source: Box<meerkat_mob::MobError>,
    },
    /// The conversation log cannot be read.
    #[error(transparent)]
    ConversationLog(#[from] conversations::LogError),
    #[error("cannot seat the workspace's first agent: {0}")]
    FirstAgent(String),
    /// The agent has no session after its spawn or restore.
    #[error("the agents' profile `{0}` has no session")]
    NoSession(String),
    /// A daemon already answers at the address its endpoint file names.
    #[error(
        "a daemon already serves this workspace at {address} (pid {pid}, endpoint file {}); `/daemon stop` from a client attached to it, or SIGTERM to pid {pid}, ends it",
        file.display()
    )]
    AlreadyRunning {
        address: std::net::SocketAddr,
        pid: u32,
        file: PathBuf,
    },
    /// An endpoint file names a daemon nobody can say is gone (its
    /// address did not answer in time, or the file cannot be read).
    #[error(
        "cannot tell whether a daemon still serves this workspace (endpoint file {}: {why}); if none does, remove the file and start again",
        file.display()
    )]
    EndpointUndecided {
        file: PathBuf,
        /// What the check found.
        why: String,
    },
    /// The endpoint file would be readable by the agent's confined shell.
    #[error(
        "refusing to write the endpoint file {}: the agent's confined shell is granted {} and could read the attach token; choose another place with --endpoint-file or XDG_STATE_HOME",
        file.display(),
        grant.display()
    )]
    EndpointExposed {
        file: PathBuf,
        /// The shell's grant that contains it.
        grant: PathBuf,
    },
    #[error("refusing to listen on {0}: only loopback addresses are served")]
    NotLoopback(std::net::SocketAddr),
    #[error("cannot draw the daemon token: {0}")]
    Token(#[source] std::io::Error),
    /// A filesystem or socket operation failed.
    #[error("{context} {}: {source}", path.display())]
    Io {
        context: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// A flag only the interactive TUI understands.
    #[error("{0} is not supported by rkat-tui-mob")]
    Unsupported(&'static str),
    #[error("session runtime shutdown was incomplete: {0}")]
    Shutdown(#[from] meerkat_core::SessionError),
}

impl From<TuiError> for DaemonError {
    fn from(err: TuiError) -> Self {
        Self::Bootstrap(Box::new(err))
    }
}

impl From<DaemonError> for TuiError {
    fn from(err: DaemonError) -> Self {
        Self::Daemon(Box::new(err))
    }
}

impl DaemonError {
    pub(crate) fn mob(mob: &meerkat_mob::MobId, source: meerkat_mob::MobError) -> Self {
        Self::Mob {
            mob: mob.to_string(),
            source: Box::new(source),
        }
    }

    pub(crate) fn io(context: &'static str, path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            context,
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Engine overrides for [`Daemon::start`] (tests inject a scripted client
/// through [`DaemonOptions::with_bootstrap`]).
#[derive(Clone)]
pub struct DaemonOptions {
    /// The loopback address to listen on (default [`DEFAULT_LISTEN`]).
    pub listen: std::net::SocketAddr,
    /// Where to write the endpoint file (default:
    /// [`endpoint::default_file`] of the workspace).
    pub endpoint_file: Option<PathBuf>,
    /// The start token the launching client handed the daemon (in
    /// [`lifecycle::START_TOKEN_ENV`]): the connection presenting it is
    /// the owner.
    pub start_token: Option<String>,
    pub(crate) bootstrap: BootstrapOptions,
    pub(crate) policy: engine::PolicyOptions,
    /// The build the daemon names (`None`: [`crate::BUILD`]).
    pub(crate) build: Option<String>,
    /// The kernel's memory kills it watches ([`oom`]; `None`: none, as in
    /// a daemon started in-process).
    pub(crate) oom: Option<oom::Watch>,
    /// Tests: the faults and holds of the start ([`testing::TestOptions`]).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) test: testing::TestOptions,
    /// The state directory the default endpoint file goes in (`None`:
    /// the user's, [`endpoint::state_home`], or the runtime directory's).
    pub(crate) state_home: Option<PathBuf>,
}

impl Default for DaemonOptions {
    fn default() -> Self {
        Self {
            listen: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            endpoint_file: None,
            start_token: None,
            bootstrap: BootstrapOptions::default(),
            policy: engine::PolicyOptions::default(),
            build: None,
            oom: None,
            state_home: None,
            #[cfg(any(test, feature = "test-support"))]
            test: testing::TestOptions::default(),
        }
    }
}

/// Tests: what they set of a daemon before its start.
#[cfg(any(test, feature = "test-support"))]
impl DaemonOptions {
    /// Write the endpoint file at `file` instead of the default place.
    #[must_use]
    pub fn with_endpoint_file(mut self, file: PathBuf) -> Self {
        self.endpoint_file = Some(file);
        self
    }

    /// Put the default endpoint file under `dir` instead of the user's
    /// state directory: the default place is still chosen (and checked
    /// against the shell's grants), in a directory a test owns.
    #[must_use]
    pub fn with_state_home(mut self, dir: PathBuf) -> Self {
        self.state_home = Some(dir);
        self
    }

    /// Reach other machines through `transport` in place of `ssh` (a
    /// stand-in, or `ssh` with options of the test's own).
    #[must_use]
    pub fn with_transport(mut self, transport: Arc<dyn remote_wire::Transport>) -> Self {
        self.test.transport = Some(transport);
        self
    }

    /// Fail as many of the next agent spawns as `faults` holds (a switch,
    /// and seating the previous conversation again, can then fail).
    #[must_use]
    pub fn with_spawn_faults(mut self, faults: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        self.test.spawn_faults = Some(faults);
        self
    }

    /// Hold the start before it reads the agents' tool catalogs until
    /// `gate` is notified (a test orders a resumed run's turn first).
    #[must_use]
    pub fn with_before_catalogs(mut self, gate: Arc<tokio::sync::Notify>) -> Self {
        self.test.before_catalogs = Some(gate);
        self
    }

    /// Start no follower of the mobs' profiles: a spawn by a profile's
    /// name always finds them unread (a test of a spawn that comes before
    /// the follower).
    #[must_use]
    pub fn with_profiles_unfollowed(mut self) -> Self {
        self.test.profiles_unfollowed = true;
        self
    }

    /// Watch `counter` for the kernel's memory kills, read every `every`
    /// (a file the test writes, in place of the kernel's).
    #[must_use]
    pub fn with_oom_watch(mut self, counter: oom::Counter, every: std::time::Duration) -> Self {
        self.oom = Some(oom::Watch { counter, every });
        self
    }

    /// Send the waited note after `after` in place of
    /// [`waited::WAITED_AFTER`].
    #[must_use]
    pub fn with_waited_after(mut self, after: std::time::Duration) -> Self {
        self.test.waited_after = Some(after);
        self
    }

    /// Let a checkpoint's status run take at most `wait` from its start,
    /// in place of [`checkpoint::STATUS_WAIT`].
    #[must_use]
    pub fn with_status_wait(mut self, wait: std::time::Duration) -> Self {
        self.test.status_wait = Some(wait);
        self
    }

    /// Decide on the waited note only once `hold` is notified too
    /// ([`waited::Wait::hold`]).
    #[must_use]
    pub fn with_waited_hold(mut self, hold: Arc<tokio::sync::Notify>) -> Self {
        self.test.waited_hold = Some(hold);
        self
    }

    /// Name `build` as the daemon's build (a client of another build
    /// says so).
    #[must_use]
    pub fn with_build(mut self, build: &str) -> Self {
        self.build = Some(build.to_string());
        self
    }

    /// Started by a client that presents `token`.
    #[must_use]
    pub fn with_start_token(mut self, token: &str) -> Self {
        self.start_token = Some(token.to_string());
        self
    }

    /// Bootstrap with `bootstrap` (a scripted LLM, host paths, a lister).
    #[must_use]
    pub fn with_bootstrap(mut self, bootstrap: BootstrapOptions) -> Self {
        self.bootstrap = bootstrap;
        self
    }

    /// Compose without the consequence-policy registry (to observe what
    /// the engine does with a member whose durable binding names it).
    #[must_use]
    pub fn without_policy_registry(mut self) -> Self {
        self.policy.without_registry = true;
        self
    }

    /// Seat the agents and helpers with an earlier build's instructions
    /// and leave every conversation's as it is (the first start of a
    /// test of the upgrade, [`instructions`]).
    #[must_use]
    pub fn with_stale_instructions(mut self) -> Self {
        self.policy.stale_instructions = true;
        self
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Daemon {
    /// What tests reach of a started daemon.
    #[must_use]
    pub fn seams(&self) -> &testing::Seams {
        &self.seams
    }

    /// The daemon's own methods and its view of the proxied ones (tests).
    #[must_use]
    pub fn local(&self) -> &Arc<local::Local> {
        &self.local
    }

    /// The engine's own method router, past the proxy (tests: what a
    /// plain session in the realm looks like, which no client can create).
    #[must_use]
    pub fn engine_side(&self) -> testing::EngineSide {
        testing::EngineSide {
            runtime: Arc::downgrade(&self.runtime),
            config_store: Arc::downgrade(&self.config_store),
            deferral: Arc::downgrade(self.local.deferral()),
        }
    }

    /// The mob host every member lives in.
    #[must_use]
    pub fn mob_state(&self) -> &Arc<MobMcpState> {
        &self.state
    }
}

/// The endpoint file of the workspace at `context_root`, in the user's
/// state directory ([`endpoint::default_file`]).
///
/// # Errors
///
/// [`DaemonError::Io`] when there is no state directory.
pub fn endpoint_file(context_root: &Path) -> Result<PathBuf, DaemonError> {
    endpoint::default_file(context_root)
        .map_err(|err| DaemonError::io("find the endpoint file of", context_root, err))
}

/// Refuse an endpoint file the agent's confined shell could read: create
/// its directory (0700) and check the canonical directory against every
/// grant of the shell's `plan`.
///
/// # Errors
///
/// [`DaemonError::EndpointExposed`], or [`DaemonError::Io`] when the
/// directory cannot be created or resolved.
pub fn check_endpoint_private(
    plan: &bootstrap::ConfinementPlan,
    file: &Path,
) -> Result<(), DaemonError> {
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    endpoint::create_private_dir(dir)?;
    let canonical = std::fs::canonicalize(dir)
        .map_err(|err| DaemonError::io("resolve endpoint directory", dir, err))?;
    match endpoint::exposing_grant(plan, &canonical) {
        Some(grant) => Err(DaemonError::EndpointExposed {
            file: file.to_path_buf(),
            grant,
        }),
        None => Ok(()),
    }
}

/// The first of `first` and `fallbacks` the agent's confined shell cannot
/// read (see [`check_endpoint_private`]): the state directory's, else the
/// runtime directory's fallback.
///
/// # Errors
///
/// `first`'s refusal ([`DaemonError::EndpointExposed`] with today's
/// message) when none is safe.
pub fn choose_endpoint_file(
    plan: &bootstrap::ConfinementPlan,
    first: &Path,
    fallbacks: &[PathBuf],
) -> Result<PathBuf, DaemonError> {
    let refusal = match check_endpoint_private(plan, first) {
        Ok(()) => return Ok(first.to_path_buf()),
        Err(err) => err,
    };
    match fallbacks
        .iter()
        .find(|file| check_endpoint_private(plan, file).is_ok())
    {
        Some(file) => {
            tracing::info!(file = %file.display(), "the state directory is granted to the agent's shell; the endpoint file goes to the runtime directory");
            Ok(file.clone())
        }
        None => Err(refusal),
    }
}

/// A started daemon: the runtime and its mob host are composed, the
/// agent is seated and the socket is bound; [`Daemon::serve_until`]
/// serves it.
pub struct Daemon {
    runtime: Arc<SessionRuntime>,
    config_store: Arc<dyn ConfigStore>,
    state: Arc<MobMcpState>,
    /// The agents' background shell jobs, ended at the stop.
    shell_jobs: Arc<shell_jobs::ShellJobs>,
    first_agent: FirstAgent,
    lease: Option<RealmLeaseGuard>,
    listener: serve::Listener,
    /// The realm's directory (its databases settle at shutdown).
    realm_root: PathBuf,
    #[cfg(any(test, feature = "test-support"))]
    seams: testing::Seams,
    local: Arc<local::Local>,
    /// The desk and the event watcher, aborted at shutdown.
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// The delivery of helpers' endings and its stop: at shutdown it holds
    /// what it has not told yet, and is awaited.
    endings: Option<(
        tokio::task::JoinHandle<()>,
        tokio::sync::watch::Sender<bool>,
    )>,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Daemon")
            .field("address", &self.listener.address())
            .field("first_agent", &self.first_agent)
            .finish_non_exhaustive()
    }
}

impl Daemon {
    /// Bootstrap the workspace realm `args` names, compose the runtime and
    /// the mob host, create or restore the mob and its agent, and
    /// bind the socket.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn start(args: &Args, options: DaemonOptions) -> Result<Self, DaemonError> {
        let (layers, config) = bootstrap::prepare(args).await?;
        Self::start_with(layers, config, args, options).await
    }

    /// [`Daemon::start`] on already read layers and config.
    pub async fn start_with(
        mut layers: bootstrap::Layers,
        config: meerkat_core::Config,
        args: &Args,
        options: DaemonOptions,
    ) -> Result<Self, DaemonError> {
        if !options.listen.ip().is_loopback() {
            return Err(DaemonError::NotLoopback(options.listen));
        }
        let started_at = endpoint::timestamp(std::time::SystemTime::now());
        let transport = transport_of(&options);
        let workspace = std::fs::canonicalize(&layers.scope.context_root)
            .unwrap_or_else(|_| layers.scope.context_root.clone());
        let places = EndpointPlaces::find(
            options.endpoint_file,
            options.state_home,
            &layers.scope.context_root,
        )
        .await?;
        layers.scope.project_root = layers
            .scope
            .project_root
            .clone()
            .with_secret_roots(places.secret_roots());
        let mut parts =
            bootstrap::assemble(layers, config, args, options.bootstrap, LEASE_SURFACE).await?;
        let later_listing = parts.later_listing.take();
        let file = places.choose(&parts.confinement)?;
        let (mut composed, deliveries) = engine::compose(parts, options.policy)?;
        let audit = composed.audit.clone();
        mob::ensure_mob(&composed.state, &composed.root).await?;
        // The helpers an earlier daemon seated and stopped before giving
        // their task are retired before any agent is admitted or client
        // served; their callers are told once the agents are
        // (`start_agents`).
        let unfinished =
            crate::mobs::starts::retire_unfinished(&composed.state, &composed.root.registry).await;
        // After the mobs are restored: the follower's first read sees them.
        let follow = true;
        #[cfg(any(test, feature = "test-support"))]
        let follow = follow && !options.test.profiles_unfollowed;
        if follow {
            composed
                .tasks
                .push(tokio::spawn(crate::mobs::profiles::MobProfiles::follow(
                    Arc::clone(&composed.profiles),
                    Arc::downgrade(&composed.state),
                )));
        }
        let conversations = open_conversations(
            &composed,
            #[cfg(any(test, feature = "test-support"))]
            options.test.spawn_faults.clone(),
        )?;
        let core = Arc::new(core::Core {
            state: Arc::clone(&composed.state),
            engine: Arc::clone(&composed.engine),
            origins: Arc::clone(&composed.origins),
            registry: Arc::clone(&composed.root.registry),
            decisions: Arc::clone(&composed.decisions),
            ledger: Arc::clone(&composed.ledger),
            deferral: Arc::clone(&composed.deferral),
            watches: Arc::clone(&composed.watches),
            lifecycle: lifecycle::Lifecycle::built(
                workspace.clone(),
                started_at.clone(),
                options.start_token,
                options.build.unwrap_or_else(|| crate::BUILD.to_string()),
            ),
            wires: open_wires(&mut composed, &workspace, transport),
            links: Arc::clone(&composed.links),
            schedules: Arc::new(schedules::Schedules::new(
                composed.runtime.schedule_service(),
                Arc::clone(&composed.ledger),
            )),
            activity: idle_activity(
                &conversations,
                composed.runtime.runtime_adapter(),
                &composed.decisions,
            ),
            conversations,
            audit,
            prepare: Arc::clone(&composed.prepare),
            helper_models: Arc::clone(&composed.helper_models),
            instruction_files: Arc::clone(&composed.instruction_files),
            web_search: composed.web_search.clone(),
            web_fetch: composed.web_fetch.clone(),
            show_file: composed.show_file.clone(),
            show_files: Arc::clone(&composed.show_files),
            settings: Arc::new(settings::Settings::new(
                composed.files.clone(),
                std::mem::take(&mut composed.layers),
                Some(
                    composed
                        .scope
                        .context_root
                        .join(".rkat")
                        .join(crate::config::RULES_FILE_NAME),
                ),
            )),
            realm: composed.scope.realm_root(),
            revisions: Arc::clone(&composed.revisions),
            contacts: Arc::clone(&composed.contacts),
            #[cfg(any(test, feature = "test-support"))]
            profiles: Arc::clone(&composed.profiles),
            #[cfg(any(test, feature = "test-support"))]
            probe: core::probe::CoreProbe::default(),
        });
        let agents = agents::Agents::new(
            Arc::clone(&core),
            agents::endings::HeldNotes::open(&composed.scope.realm_root()),
        );
        #[cfg(any(test, feature = "test-support"))]
        if let Some(wait) = options.test.status_wait {
            agents.checkpoints().set_status_wait(wait);
        }
        bind_agents(
            &core,
            &agents,
            composed.runtime.runtime_adapter(),
            &workspace,
        )?;
        let (endings_task, endings_stop) = deliver_endings(&agents, deliveries.endings);
        let checkpoints_task = deliver_checkpoints(&agents, deliveries.checkpoints);
        deliver_replies(&agents, deliveries.replied);
        let first_agent = start_agents(
            &agents,
            &composed,
            unfinished,
            #[cfg(any(test, feature = "test-support"))]
            options.test.before_catalogs.clone(),
        )
        .await?;
        // The connections of helpers in different mobs the last daemon
        // left: those whose end is gone end, the others' sockets listen.
        core.links.reconcile().await;
        let watch_task = deliver_watches(&agents, composed.watch_batches);
        let agents_for_space = Arc::clone(&agents);
        // A marked MCP server that needs a login, from the stored state.
        composed.startup_notices.extend(
            composed
                .mcp_auth
                .startup_notices()
                .await
                .into_iter()
                .map(protocol::StartupNotice::warn),
        );
        composed.tasks.extend(composed.mcp_auth.follow());
        let local = Arc::new(local::Local::new(
            agents,
            local::LocalParts {
                desk: Arc::clone(&composed.desk),
                thinking: composed.thinking,
                project: composed.project_inputs,
                tasks_db: composed.tasks_db,
                machine: composed.runtime.runtime_adapter(),
                realm_config: composed.realm_config,
                skills: composed.skills,
                workspace: composed.scope.context_root.clone(),
                realms: composed.scope.realms_root.clone(),
                endpoints: composed.endpoints,
                startup_notices: composed.startup_notices,
                side_clients: composed.side_clients,
                mcp_auth: Arc::clone(&composed.mcp_auth),
                #[cfg(any(test, feature = "test-support"))]
                waited: waited::Wait {
                    after: options.test.waited_after.unwrap_or(waited::WAITED_AFTER),
                    hold: options.test.waited_hold.clone(),
                },
                #[cfg(not(any(test, feature = "test-support")))]
                waited: waited::Wait::standard(),
                report: local::ReportParts {
                    realm: composed.scope.realm_root(),
                    realm_id: composed.scope.realm_id.clone(),
                    confinement: args.effective_confinement().name().to_string(),
                    helper_depth: composed.helper_max_depth,
                },
            },
        ));
        settle_leftovers(&core.decisions, &local).await;
        let listener =
            serve::Listener::bind(options.listen, &file, &workspace, &started_at).await?;
        tracing::info!(
            address = %listener.address(),
            endpoint = %file.display(),
            mob = MOB_ID,
            agent = %first_agent.identity,
            session = %first_agent.session_id,
            "rkat-tui-mob serving"
        );
        // The start-up model's list the start did without, now that
        // clients can attach; a window it changed moves the figures taken
        // of it at once.
        let later_listing = later_listing.map(|listing| {
            let figures = composed.window_figures.clone();
            tokio::spawn(async move {
                if let Some(window) = listing.run().await {
                    figures.follow(Some(window));
                }
            })
        });
        // The realm's last use (`--list`, the re-home offers), written now
        // that the start no longer waits on it (and again on every attach,
        // `serve`).
        let record_use = local.record_use();
        Ok(Self {
            runtime: composed.runtime,
            config_store: composed.config_store,
            state: composed.state,
            shell_jobs: composed.shell_jobs,
            first_agent,
            lease: Some(composed.lease),
            listener,
            realm_root: composed.scope.realm_root(),
            #[cfg(any(test, feature = "test-support"))]
            seams: testing::Seams {
                origins: Arc::clone(&core.origins),
                registry: Arc::clone(&core.registry),
                engine: Arc::clone(&core.engine),
                compact_threshold: composed.root.compact_threshold,
                window_figures: composed.window_figures.clone(),
            },
            endings: Some((endings_task, endings_stop)),
            tasks: [
                watch_task,
                checkpoints_task,
                storage::watch_free_space(Arc::downgrade(&agents_for_space)),
            ]
            .into_iter()
            .chain(settings_watch::spawn(
                Arc::downgrade(&local),
                core.settings.watched(),
            ))
            .chain(composed.tasks)
            .chain(
                options
                    .oom
                    .map(|watch| oom::watch(Arc::downgrade(&agents_for_space), watch)),
            )
            .chain(later_listing)
            .chain(record_use)
            .collect(),
            local,
        })
    }

    /// The bound address clients connect to.
    #[must_use]
    pub fn address(&self) -> std::net::SocketAddr {
        self.listener.address()
    }

    /// The endpoint file naming the address and the token.
    #[must_use]
    pub fn endpoint_file(&self) -> &Path {
        self.listener.endpoint_file()
    }

    /// The agent the daemon started with (the most recent one it
    /// restored, else the one it seated for the first client).
    #[must_use]
    pub fn first_agent(&self) -> &FirstAgent {
        &self.first_agent
    }

    /// Serve clients until `shutdown` resolves or a client asks for it
    /// (`rkat/shutdown`), then stop accepting, let the connections drain
    /// (bounded), shut the runtime down, drop the realm lease and remove
    /// the endpoint file.
    ///
    /// # Errors
    ///
    /// [`DaemonError::Io`] when accepting fails, [`DaemonError::Shutdown`]
    /// when the runtime does not shut down cleanly.
    pub async fn serve_until(
        mut self,
        shutdown: impl std::future::Future<Output = ()> + Send,
    ) -> Result<(), DaemonError> {
        let lifecycle = Arc::clone(self.local.lifecycle());
        let shutdown = async move {
            tokio::select! {
                () = shutdown => {}
                () = lifecycle.shutdown_requested() => {}
            }
            // Connections ending from now on are no detach.
            lifecycle.terminating();
        };
        let served = serve::serve(
            &mut self.listener,
            &self.runtime,
            &self.config_store,
            &self.local,
            shutdown,
        )
        .await;
        // The endpoint goes first: nobody should find a daemon that no
        // longer accepts.
        self.listener.remove_files();
        // Nor an agent's socket, nor a connected helper's.
        self.local.core().wires.close();
        self.local.core().links.close();
        // The user's messages in an open run that the engine would lose
        // (not read yet, or read in a request the stop cuts off) go back
        // to their clients and are saved, not lost (`activity::typed`).
        self.local.save_unsent_at_stop().await;
        // No more idle questions: one left asking about a conversation the
        // shutdown unregisters would keep the runtime and the mobs' handles
        // past the daemon's end (`activity::Activity::stop`).
        self.local.core().activity.stop();
        // Nor a checkpoint: one under way is aborted, nothing of it is
        // stored, and the agent is idle at the next start.
        self.local.agents().checkpoints().stop();
        // "Terminate": the agents leave with the daemon (their
        // conversations stay); else they are restored at the next start.
        if self.local.lifecycle().retires_all() {
            self.local.retire_all().await;
        }
        // The realm's last use and the instructions' record that names it
        // (`instructions::Instructions::served`), written together.
        self.local.use_recorded().await;
        // The conversation log and the classifiers' transcripts as they
        // are now; a write still on its way is older and dropped.
        self.local.flush_conversations();
        self.local.audit(audit::Line::event(
            "daemon_stop",
            format!("pid {}", std::process::id()),
        ));
        let mut connections = served;
        // The helpers' endings not told yet (one within its batch's
        // window) are held for their agents, not lost.
        if let Some((task, stop)) = self.endings.take() {
            let _ = stop.send(true);
            if tokio::time::timeout(ENDINGS_SETTLE, task).await.is_err() {
                tracing::warn!("the helpers' endings were not held in time as the daemon stops");
            }
        }
        for task in &self.tasks {
            task.abort();
        }
        // After the watchers counted every model call their streams hold.
        self.local.agents().stop_watching().await;
        // Joined, so nothing they hold outlives the shutdown.
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
        // The usage counted since the last run end, off the loop.
        let ledger = Arc::clone(&self.local.core().ledger);
        let _ = tokio::task::spawn_blocking(move || ledger.flush()).await;
        // What the helpers' bindings file misses after a failed write.
        let registry = Arc::clone(&self.local.core().registry);
        if let Ok(Err(err)) = tokio::task::spawn_blocking(move || registry.bindings().flush()).await
        {
            tracing::warn!(error = %err, "the helper bindings were not saved at the stop");
        }
        // No helper's retire meets its mob's stop: none starts from now on,
        // and the ones under way end first (`mobs::endings::Retirements`).
        // A helper left seated so is retired at the next start.
        let ours_settled = self
            .local
            .core()
            .registry
            .endings()
            .retirements()
            .close(RETIRE_SETTLE)
            .await;
        stop_mobs(&self.state).await;
        // No background shell job outlives the daemon: each is ended and
        // awaited until its cancellation, committed once its processes are
        // contained, is recorded (bounded). After the mobs: an agent woken
        // by a job's end would start a run into the stop.
        self.shell_jobs.end_all().await;
        let shutdown = past_the_engines_own_retire(self.runtime.try_shutdown().await, ours_settled);
        connections.abort_all();
        while connections.join_next().await.is_some() {}
        if let Some(lease) = self.lease.take() {
            lease.shutdown().await;
        }
        // The engine's stores close some connections only at their idle
        // bound, after the last handle is gone (the schedule store's worker
        // after 250 ms): the realm is settled when the last connection of
        // every database has closed, which removes its write-ahead log.
        let realm_root = self.realm_root.clone();
        drop(self);
        settle_stores(&realm_root, STORE_SETTLE).await;
        shutdown.map_err(DaemonError::from)
    }
}

/// Test seams of the daemon.
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use std::sync::{Arc, Weak};

    use meerkat_core::ConfigStore;
    use meerkat_rpc::session_runtime::SessionRuntime;
    use serde_json::Value;

    /// What tests set of a daemon's start ([`super::DaemonOptions`]).
    #[derive(Clone, Default)]
    pub(crate) struct TestOptions {
        /// How many of the next agent spawns fail.
        pub(crate) spawn_faults: Option<Arc<std::sync::atomic::AtomicUsize>>,
        /// The start waits for this before it reads the agents' tool
        /// catalogs.
        pub(crate) before_catalogs: Option<Arc<tokio::sync::Notify>>,
        /// No follower reads the mobs' profiles, so every spawn by a
        /// profile's name reads them itself (`mobs::profiles`).
        pub(crate) profiles_unfollowed: bool,
        /// How other machines are reached, in place of `ssh`.
        pub(crate) transport: Option<Arc<dyn crate::daemon::remote_wire::Transport>>,
        /// How long a typed message waits before the waited note
        /// ([`crate::daemon::waited::WAITED_AFTER`] when `None`).
        pub(crate) waited_after: Option<std::time::Duration>,
        /// The waited note's decision waits for this too
        /// ([`crate::daemon::waited::Wait::hold`]).
        pub(crate) waited_hold: Option<Arc<tokio::sync::Notify>>,
        /// How long a checkpoint's status run may take from its start
        /// ([`crate::daemon::checkpoint::STATUS_WAIT`] when `None`).
        pub(crate) status_wait: Option<std::time::Duration>,
    }

    /// What tests reach of a started daemon ([`super::Daemon::seams`]).
    pub struct Seams {
        /// The members' tool catalogs the gate judges calls by.
        pub origins: Arc<super::approvals::DaemonToolOrigins>,
        /// The helpers' bookkeeping (owners, running set, durable bindings).
        pub registry: Arc<crate::mobs::HelperRegistry>,
        /// The approval engine every member's gate shares.
        pub engine: Arc<crate::approval::ApprovalEngine>,
        /// The agent profile's auto-compaction threshold at start.
        pub compact_threshold: Option<std::num::NonZeroU64>,
        /// The figures taken of the start-up model's window, as they are
        /// now.
        pub window_figures: super::engine::WindowFigures,
    }

    /// The engine's method router of a serving daemon, without the proxy's
    /// method allow-list ([`super::protocol::engine::SERVED`]). Holds the
    /// runtime weakly: it never keeps a stopped daemon's stores alive.
    #[derive(Clone)]
    pub struct EngineSide {
        pub(super) runtime: Weak<SessionRuntime>,
        pub(super) config_store: Weak<dyn ConfigStore>,
        pub(super) deferral: Weak<super::deferral::Deferral>,
    }

    impl EngineSide {
        /// Call `method` on the engine directly; its result, or its error
        /// as text (also when the daemon stopped).
        pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
            let (Some(runtime), Some(config_store), Some(deferral)) = (
                self.runtime.upgrade(),
                self.config_store.upgrade(),
                self.deferral.upgrade(),
            ) else {
                return Err("the daemon stopped".to_string());
            };
            let router = deferral
                .with_router(&runtime, || {
                    meerkat_rpc::router::MethodRouter::new(
                        Arc::clone(&runtime),
                        config_store,
                        meerkat_rpc::router::NotificationSink::noop(),
                    )
                })
                .await
                .map_err(|err| err.to_string())?;
            let request = serde_json::from_value(serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
            }))
            .map_err(|err| err.to_string())?;
            let response = router
                .dispatch(request)
                .await
                .ok_or_else(|| "no answer".to_string())?;
            let response = serde_json::to_value(&response).map_err(|err| err.to_string())?;
            match response.get("error") {
                Some(error) => Err(error.to_string()),
                None => Ok(response.get("result").cloned().unwrap_or(Value::Null)),
            }
        }
    }
}

/// How long a stopped daemon waits for the realm's databases to close.
const STORE_SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

/// Where the daemon may write its endpoint file: the preferred place and
/// its fallbacks.
struct EndpointPlaces {
    first: PathBuf,
    fallbacks: Vec<PathBuf>,
}

impl EndpointPlaces {
    /// The one named, the one in a state home, else the workspace's
    /// candidates (the state directory's, then the runtime directory's
    /// fallback). Refused before the realm is taken unless every place is
    /// free or proven stale (a refused connect): a live daemon keeps its
    /// endpoint, at either place, and a slow one must not be mistaken for
    /// a dead one.
    async fn find(
        named: Option<PathBuf>,
        state_home: Option<PathBuf>,
        workspace: &Path,
    ) -> Result<Self, DaemonError> {
        let (first, fallbacks) = match (named, state_home) {
            (Some(file), _) => (file, Vec::new()),
            (None, Some(state_home)) => (endpoint::file_in(&state_home, workspace), Vec::new()),
            (None, None) => {
                let mut files = endpoint::candidates(workspace).into_iter();
                match files.next() {
                    Some(first) => (first, files.collect()),
                    None => (endpoint_file(workspace)?, Vec::new()),
                }
            }
        };
        let places = Self { first, fallbacks };
        for file in places.all() {
            endpoint::check_stale(file).await?;
        }
        Ok(places)
    }

    fn all(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.first).chain(&self.fallbacks)
    }

    /// The token's directories, secret to the agent's file tools (read
    /// included) and to the classifier's: the confined shell cannot reach
    /// them ([`choose_endpoint_file`]), and neither may a `read_file` a
    /// classifier would allow.
    fn secret_roots(&self) -> Vec<PathBuf> {
        endpoint::search_dirs()
            .into_iter()
            .chain(
                self.all()
                    .filter_map(|file| file.parent().map(Path::to_path_buf)),
            )
            .collect()
    }

    /// [`choose_endpoint_file`] among them.
    fn choose(&self, plan: &bootstrap::ConfinementPlan) -> Result<PathBuf, DaemonError> {
        choose_endpoint_file(plan, &self.first, &self.fallbacks)
    }
}

/// The agents' conversations, from the realm's conversation log.
fn open_conversations(
    composed: &engine::Composed,
    #[cfg(any(test, feature = "test-support"))] spawn_faults: Option<
        Arc<std::sync::atomic::AtomicUsize>,
    >,
) -> Result<Arc<conversations::Conversations>, DaemonError> {
    let machine = composed.runtime.runtime_adapter();
    let gate = seat_gate::SeatGate::new(Box::new(move |session| {
        let machine = Arc::clone(&machine);
        Box::pin(async move {
            use meerkat_runtime::SessionServiceRuntimeExt as _;
            machine
                .list_active_inputs(&session)
                .await
                .map_or(1, |inputs| inputs.len())
        })
    }));
    let conversations = conversations::Conversations::open(
        Arc::clone(&composed.state),
        Arc::clone(&composed.root.registry),
        &composed.scope.realm_root(),
        composed.root.model.clone(),
        composed.root.auth_binding.clone(),
        gate,
    )?
    .with_deferral(Arc::clone(&composed.deferral))
    .with_shell_jobs(Arc::clone(&composed.shell_jobs));
    #[cfg(any(test, feature = "test-support"))]
    let conversations = conversations.with_spawn_faults(spawn_faults);
    let conversations = Arc::new(conversations);
    // Each conversation's classifier transcript is stored for a restart.
    if !composed
        .engine
        .set_transcript_store(Arc::new(conversations::WeakTranscriptStore(
            Arc::downgrade(&conversations),
        )))
    {
        tracing::warn!("the approval engine already has a transcript store");
    }
    Ok(conversations)
}

/// How the daemon reaches other machines: `ssh`, or a test's stand-in.
fn transport_of(options: &DaemonOptions) -> Arc<dyn remote_wire::Transport> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(transport) = &options.test.transport {
        return Arc::clone(transport);
    }
    let _ = options;
    Arc::new(remote_wire::Ssh::default())
}

/// Every agent's socket for wires to other workspaces, and the cards they
/// were wired to (none, with a start-up notice, when the records cannot
/// be read).
fn open_wires(
    composed: &mut engine::Composed,
    workspace: &Path,
    transport: Arc<dyn remote_wire::Transport>,
) -> Arc<wires::Wires> {
    let (wires, problem) = wires::Wires::open(
        Arc::clone(&composed.state),
        &composed.scope.realm_root(),
        workspace,
        transport,
    );
    let decisions = Arc::downgrade(&composed.decisions);
    wires
        .ssh()
        .set_tell(Arc::new(move |agent: &str, warn: bool, text: String| {
            if let Some(decisions) = decisions.upgrade() {
                decisions.agent_notice(agent, warn, text);
            }
        }));
    if let Some(problem) = problem {
        tracing::warn!(%problem, "no cross-workspace wires this run");
        composed
            .startup_notices
            .push(protocol::StartupNotice::warn(problem));
    }
    wires
}

/// Restore the agents (their classifier seeded with what the user asked
/// so far), else seat one for the first client; arm the schedules and read
/// the agents' tool catalogs. The agent the daemon starts with.
async fn start_agents(
    agents: &Arc<agents::Agents>,
    composed: &engine::Composed,
    unfinished: Vec<crate::mobs::starts::StartRecord>,
    #[cfg(any(test, feature = "test-support"))] before_catalogs: Option<Arc<tokio::sync::Notify>>,
) -> Result<FirstAgent, DaemonError> {
    let (first, session, created) = agents.start().await?;
    // Schedules fire while the daemon runs, from its start: the runtime
    // arms its firing host on a session's creation only, and a restored
    // agent creates none.
    if let Err(err) = composed.runtime.ensure_schedule_host_started().await {
        tracing::warn!(error = %err, "the schedule host did not start; schedules fire once a session is created");
    }
    // Records of schedules deleted while the daemon was down go.
    agents.core().schedules.reconcile().await;
    // The helpers the last daemon left: their parents are told how they
    // ended with the user's next message (each restored agent is marked
    // interrupted as it is admitted, `Agents::start`).
    agents.settle_left_helpers().await;
    // The helpers whose start the last daemon did not finish, retired
    // before the agents were admitted: each caller is told (with the
    // user's next message, as above), and the record goes.
    let registry = &agents.core().registry;
    for record in unfinished {
        registry
            .endings()
            .start_unfinished(&record.key, record.tag.clone());
        registry.starts().resolved(&record);
    }
    // Their tool catalogs. An idle agent's is read at once, before the
    // daemon serves; but the engine's read waits behind a running turn
    // (`live_visible_tool_defs`, up to `CATALOG_READ`), and a run the
    // restore resumed may already be in one (a tool call dispatched
    // again, waiting for its end). Awaited in full, that would hold the
    // start, and so every client, for 30 s: such a read goes on in the
    // background.
    #[cfg(any(test, feature = "test-support"))]
    if let Some(gate) = before_catalogs {
        gate.notified().await;
    }
    let reads = agents.live().into_iter().map(|(agent, session)| {
        let origins = Arc::clone(&composed.origins);
        async move {
            if !origins.refresh(&session).await {
                tracing::info!(
                    %agent,
                    "the agent's tool catalog is read after its first run; until then only rkat-tui's own tools are known to the gate"
                );
            }
        }
    });
    if !all_within(reads, CATALOG_AT_START).await {
        tracing::info!(
            "an agent's run is in a turn; its tool catalog is read when the turn allows"
        );
    }
    Ok(FirstAgent {
        mob_id: meerkat_mob::MobId::from(MOB_ID),
        identity: meerkat_mob::AgentIdentity::from(first.as_str()),
        session_id: session,
        created,
    })
}

/// What an earlier daemon left: the decisions it left open held dispatches
/// that ended with it (withdrawn), and a persisted plan mode the agents
/// are told of.
async fn settle_leftovers(decisions: &decisions::Decisions, local: &local::Local) {
    let leftovers = decisions.withdraw_leftovers().await;
    if leftovers > 0 {
        tracing::info!(
            leftovers,
            "withdrew the approval requests an earlier daemon left open (their tool calls did not run)"
        );
    }
    if let Some(warning) = local.announce_plan_mode().await {
        tracing::warn!(%warning, "plan mode");
    }
}

/// When a helper whose run ended is idle ([`crate::mobs::endings`]): the
/// runtime is asked for its session's unfinished inputs (one that cannot be
/// read counts; a helper whose session is not known yet has none to ask
/// about).
fn probe_helper_inputs(
    registry: &Arc<crate::mobs::HelperRegistry>,
    machine: Arc<meerkat_runtime::MeerkatMachine>,
) {
    let bindings = Arc::downgrade(registry);
    registry
        .endings()
        .probe_with(Arc::new(move |key: crate::mobs::HelperKey| {
            let bindings = std::sync::Weak::clone(&bindings);
            let machine = Arc::clone(&machine);
            Box::pin(async move {
                use meerkat_runtime::SessionServiceRuntimeExt as _;
                let session = bindings.upgrade()?.member_session(&key)?;
                Some(
                    machine
                        .list_active_inputs(&session)
                        .await
                        .map_or(1, |inputs| inputs.len()),
                )
            })
        }));
}

/// When the agents are idle ([`activity`]): the runtime is asked for a
/// conversation's unfinished inputs (one that cannot be read counts) and
/// the agent's run state; every client is told.
fn idle_activity(
    conversations: &Arc<conversations::Conversations>,
    machine: Arc<meerkat_runtime::MeerkatMachine>,
    decisions: &Arc<decisions::Decisions>,
) -> Arc<activity::Activity> {
    let probe = {
        let conversations = Arc::clone(conversations);
        Box::new(move |agent: String| {
            let conversations = Arc::clone(&conversations);
            let machine = Arc::clone(&machine);
            Box::pin(async move {
                use meerkat_runtime::SessionServiceRuntimeExt as _;
                let session = conversations.current(&agent)?;
                let unfinished = machine
                    .list_active_inputs(&session)
                    .await
                    .map_or(1, |inputs| inputs.len());
                let run = conversations.running(&agent).await;
                Some(activity::Probed {
                    session,
                    unfinished,
                    run,
                })
            }) as futures::future::BoxFuture<'static, Option<activity::Probed>>
        })
    };
    let told = Arc::clone(decisions);
    let decisions = Arc::clone(decisions);
    activity::Activity::new(
        probe,
        Box::new(move |note: &protocol::IdleNote| {
            decisions.broadcast(protocol::IDLE, note);
        }),
        Box::new(move |change: &protocol::GivenBack| {
            told.broadcast(protocol::GIVEN_BACK, change);
        }),
    )
}

/// The handles bound once the agents exist, before any of them runs (the
/// last group of the order [`engine`]'s `bind_late` states): each reads
/// the agents, which are built over [`core::Core`] and so after every
/// handle it holds.
///
/// - The contacts read the roster of the agents.
/// - A helpers' bindings write that fails, and the one that saves it
///   again, reach every agent's clients and the audit log.
/// - The helpers' endings ask the runtime what a helper still holds
///   ([`probe_helper_inputs`]); the probe reads the registry that holds
///   the endings.
/// - The approval engine learns who is with each agent (a turn no user
///   started is unattended unless a client is), which peers are the
///   workspace's agents (a message to one is tier 1), who holds its
///   settings files, and the audit log. Each is installed once: a second
///   composition over one engine is refused rather than left on the first
///   one's agents.
fn bind_agents(
    core: &core::Core,
    agents: &Arc<agents::Agents>,
    machine: Arc<meerkat_runtime::MeerkatMachine>,
    workspace: &Path,
) -> Result<(), DaemonError> {
    core.contacts.bind_roster({
        let roster: Arc<dyn contacts::Roster> = agents.clone();
        Arc::downgrade(&roster)
    });
    core.registry.bindings().on_saving({
        let agents = Arc::downgrade(agents);
        Arc::new(move |saving| storage::bindings_saving(agents.clone(), saving))
    });
    probe_helper_inputs(&core.registry, machine);
    core.show_files.bind(agents);
    let engine = &core.engine;
    let attendance = Arc::new(agents::AgentAttendance::new(agents));
    if !engine.set_attendance(Arc::clone(&attendance) as _) {
        return Err(DaemonError::Approval(
            "the approval engine already knows who is with its agents".to_string(),
        ));
    }
    if !engine.set_agent_peers(attendance) {
        return Err(DaemonError::Approval(
            "the approval engine already knows the workspace's agents".to_string(),
        ));
    }
    if !engine.set_permission_files(Arc::clone(&core.settings) as _) {
        return Err(DaemonError::Approval(
            "the approval engine already knows who holds its settings files".to_string(),
        ));
    }
    if let Some(log) = &core.audit {
        engine.set_audit(Arc::new(audit::DaemonAudit::new(Arc::clone(log), agents)));
        log.write(&audit::Line::event(
            "daemon_start",
            format!(
                "pid {} on {}, mode {}",
                std::process::id(),
                workspace.display(),
                engine.mode()
            ),
        ));
    }
    Ok(())
}

/// Tell the parents of helpers how they ended ([`agents::endings`]):
/// the registry's endings (`rx`) go to the agents.
/// The task, and what tells it the daemon stops (it then holds what it
/// has not told yet, [`agents::endings::deliver`]).
fn deliver_endings(
    agents: &Arc<agents::Agents>,
    rx: tokio::sync::mpsc::UnboundedReceiver<crate::mobs::endings::Ended>,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::watch::Sender<bool>,
) {
    let (stop, stopping) = tokio::sync::watch::channel(false);
    (
        tokio::spawn(agents::endings::deliver(
            Arc::downgrade(agents),
            rx,
            stopping,
        )),
        stop,
    )
}

/// Tell each helper's caller what the helper answered a message the user
/// wrote to it directly (`rx`, [`crate::mobs::direct`]): a note to the
/// agent whose conversation the helper works for, through the path notes
/// of direct exchanges take ([`agents::Agents::tell_direct`]). A helper
/// whose conversation no agent runs now is told to nobody.
fn deliver_replies(
    agents: &Arc<agents::Agents>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<crate::mobs::direct::Replied>,
) {
    let agents = Arc::downgrade(agents);
    tokio::spawn(async move {
        while let Some(replied) = rx.recv().await {
            let Some(agents) = agents.upgrade() else {
                return;
            };
            let Some(agent) = agents.agent_running_as(&replied.tag.owner) else {
                tracing::info!(helper = %replied.key, "a helper answered the user; its caller's conversation is not running: nobody is told");
                continue;
            };
            let note = composed::direct_answered_note(replied.tag.label(), &replied.reply);
            agents.tell_direct(&agent, &replied.tag.owner, note).await;
        }
    });
}

/// Hand every helper's run that reaches its limit (`rx`) to its
/// checkpoint ([`checkpoint`]).
fn deliver_checkpoints(
    agents: &Arc<agents::Agents>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<crate::mobs::endings::LimitReached>,
) -> tokio::task::JoinHandle<()> {
    let agents = Arc::downgrade(agents);
    tokio::spawn(async move {
        while let Some(reached) = rx.recv().await {
            let Some(agents) = agents.upgrade() else {
                return;
            };
            agents.helper_at_limit(reached);
        }
    })
}

/// The agents' file watches: each batch reaches its agent.
fn deliver_watches(
    agents: &Arc<agents::Agents>,
    mut batches: tokio::sync::mpsc::UnboundedReceiver<watches::Batch>,
) -> tokio::task::JoinHandle<()> {
    let agents = Arc::downgrade(agents);
    tokio::spawn(async move {
        while let Some(batch) = batches.recv().await {
            let Some(agents) = agents.upgrade() else {
                return;
            };
            agents.watch_event(batch).await;
        }
    })
}

/// Wait, at most `bound`, until this process holds no SQLite database
/// file under `realm_root` open (the databases, their write-ahead logs and
/// shared memory), as `/proc/self/fd` shows. Past the bound the outcome is
/// logged as unknown; where the process's descriptors cannot be listed
/// (not Linux) nothing is waited for and nothing is claimed.
async fn settle_stores(realm_root: &Path, bound: std::time::Duration) {
    let deadline = tokio::time::Instant::now() + bound;
    loop {
        let Some(open) = open_databases(realm_root) else {
            tracing::debug!(
                "the process's descriptors cannot be listed; the realm's databases are not waited for"
            );
            return;
        };
        if open.is_empty() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(?open, "the realm's databases may still be open at exit");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The SQLite files under `realm_root` this process has open, or `None`
/// when its descriptors cannot be listed.
fn open_databases(realm_root: &Path) -> Option<Vec<PathBuf>> {
    let descriptors = std::fs::read_dir("/proc/self/fd").ok()?;
    let mut open: Vec<PathBuf> = descriptors
        .flatten()
        .filter_map(|fd| std::fs::read_link(fd.path()).ok())
        .filter(|target| target.starts_with(realm_root) && is_database_file(target))
        .collect();
    open.sort();
    open.dedup();
    Some(open)
}

/// Whether `path` names a SQLite database or one of its companion files
/// that SQLite removes at the last close (the lock files beside them stay).
fn is_database_file(path: &Path) -> bool {
    let name = path.to_string_lossy();
    [".sqlite3", ".db", "-wal", "-shm", "-journal"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// How long the helpers' retirements under way get to end at exit, before
/// the mobs are stopped.
const RETIRE_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the delivery of helpers' endings gets at exit to finish the
/// note it is telling and hold the rest.
const ENDINGS_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the managed mobs get to shut down at exit.
const MOB_SHUTDOWN: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the start waits for the agents' tool catalogs before it serves
/// (an idle agent's is read well within it; a read behind a running turn
/// goes on in the background).
const CATALOG_AT_START: std::time::Duration = std::time::Duration::from_secs(3);

/// Run each of `tasks` on a task of its own, all at once, and wait at most
/// `bound` for them together; one still running then goes on in the
/// background. Whether every one ended within it.
async fn all_within<F>(tasks: impl IntoIterator<Item = F>, bound: std::time::Duration) -> bool
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let running: Vec<_> = tasks.into_iter().map(tokio::spawn).collect();
    tokio::time::timeout(bound, futures::future::join_all(running))
        .await
        .is_ok()
}

/// Shut the managed mobs down, as the engine asks of a host before the
/// runtime's own shutdown (which stands the mob state down but "does not
/// shut down the state's managed mobs"): close admission, then shut each
/// mob in a snapshot down. Their members are not retired, so the next
/// start restores them; until a mob is shut down its comms names stay
/// taken in this process.
async fn stop_mobs(state: &Arc<MobMcpState>) {
    let deadline = std::time::Instant::now() + MOB_SHUTDOWN;
    if let meerkat_mob_mcp::MobStateStandDown::Unsettled { reasons } =
        state.close_admission(deadline).await
    {
        tracing::warn!(?reasons, "mob admission did not close cleanly");
    }
    let mut handles = match state.mob_handles_snapshot().await {
        Ok(handles) => handles,
        Err(err) => {
            tracing::warn!(error = %err, "cannot list the mobs to shut down");
            return;
        }
    };
    // The agents' mob first: an agent's run stopped inside a tool call is
    // suspended there and resumes at the next start. A helper's mob shut
    // down first ended the helper's turn while the agent's run still went
    // on, and the agent read that end during the shutdown (so the next
    // start had nothing to resume, or resumed past the call).
    handles.sort_by_key(|(mob, _)| mob.as_str() != MOB_ID);
    for (mob, handle) in handles {
        match tokio::time::timeout(MOB_SHUTDOWN, handle.shutdown()).await {
            Ok(Ok(())) => tracing::info!(%mob, "mob shut down"),
            Ok(Err(err)) => tracing::warn!(%mob, error = %err, "mob shutdown failed"),
            Err(_) => tracing::warn!(%mob, "mob did not shut down in time"),
        }
    }
}

/// The runtime's shutdown `result`, but for the one refusal a retire the
/// engine starts itself inside the mobs' stop causes, which leaves nothing
/// the next start does not finish (`docs/evidence.md`, "A stop that met the
/// engine's own retire").
///
/// A fork still in its first run has that run suspended by its mob's
/// shutdown; the engine's fork supervisor takes it for a failed run and
/// retires the fork, while the same shutdown stops the fork's runtime. When
/// the retire moves the member's lifecycle to `Retired` between the two
/// reads of the stop's commit, the stop is refused ("`stop` durable persist
/// target Stopped … disagreed with generated lifecycle commit Retired")
/// and the member is marked for a reload; the retire then fails on that
/// mark, so the mob's retirement record stays started and the next start
/// finishes it, as it does for a retirement the shutdown interrupted.
/// That refusal is logged and the stop counts as clean.
///
/// It counts only when `ours_settled` (every retire the daemon made had
/// reached the engine before the mobs stopped, [`crate::mobs::endings::Retirements`]):
/// else the retire may be ours, and the refusal stands.
fn past_the_engines_own_retire(
    result: Result<(), meerkat_core::SessionError>,
    ours_settled: bool,
) -> Result<(), meerkat_core::SessionError> {
    let Err(err) = result else {
        return Ok(());
    };
    let met_a_retire = ours_settled
        && match &err {
            meerkat_core::SessionError::Store(source) => matches!(
                source.downcast_ref::<meerkat_runtime::RuntimeDriverError>(),
                Some(meerkat_runtime::RuntimeDriverError::RecoveryRepairBlocked { reason, .. })
                    if is_a_stop_that_met_a_retire(reason)
            ),
            _ => false,
        };
    if met_a_retire {
        tracing::warn!(error = %err, "a member's stop met the engine's own retire of it; the next start finishes the retire");
        return Ok(());
    }
    Err(err)
}

/// Whether `reason` is the engine's refusal of a member's stop whose
/// lifecycle a retire moved to `Retired` mid-way.
fn is_a_stop_that_met_a_retire(reason: &str) -> bool {
    reason.contains("`lifecycle_target_validation`: stop durable persist target Stopped ")
        && reason.ends_with("disagreed with generated lifecycle commit Retired")
}

/// Read the file at `path` from start to end on a thread of its own,
/// discarding what it reads, so its pages are in the page cache when they
/// are wanted: the daemon's `main` does it for its own binary, whose
/// several hundred megabytes a start after the cache lost them would
/// otherwise fault in a few pages at a time. Any error ends the read
/// quietly. The thread yields how many bytes it read.
#[must_use]
pub fn read_ahead(path: PathBuf) -> std::thread::JoinHandle<usize> {
    std::thread::spawn(move || {
        use std::io::Read as _;
        let Ok(mut file) = std::fs::File::open(path) else {
            return 0;
        };
        let mut buf = vec![0_u8; READ_AHEAD_CHUNK];
        let mut read = 0_usize;
        while let Ok(n) = file.read(&mut buf) {
            if n == 0 {
                break;
            }
            read = read.saturating_add(n);
        }
        read
    })
}

/// The size of each read of [`read_ahead`].
const READ_AHEAD_CHUNK: usize = 4 * 1024 * 1024;

/// Run the daemon in the foreground until SIGTERM or an interrupt.
pub async fn run(cli: DaemonCli) -> Result<(), DaemonError> {
    cli.check()?;
    let (mut layers, config) = bootstrap::prepare(&cli.tui).await?;
    init_logging(&layers.scope.realm_root());
    // Its out-of-memory score and its scope's limits, before it starts
    // anything ([`limits`]).
    let limit_notices = limits::at_start(&layers.layered.layers);
    layers.notices.extend(limit_notices);
    let daemon = Daemon::start_with(
        layers,
        config,
        &cli.tui,
        DaemonOptions {
            listen: cli.listen,
            endpoint_file: cli.endpoint_file.clone(),
            start_token: std::env::var(lifecycle::START_TOKEN_ENV).ok(),
            oom: oom::Counter::at_start().map(|counter| oom::Watch {
                counter,
                every: oom::EVERY,
            }),
            ..DaemonOptions::default()
        },
    )
    .await?;
    eprintln!(
        "rkat-tui-mob: serving {} (endpoint file {}; mob `{MOB_ID}`, agent `{}`, session {})",
        daemon.address(),
        daemon.endpoint_file().display(),
        daemon.first_agent().identity,
        daemon.first_agent().session_id
    );
    daemon.serve_until(termination_signal()).await
}

/// Resolves on SIGTERM or an interrupt (Ctrl+C).
async fn termination_signal() {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::warn!(error = %err, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => tracing::info!("interrupted: shutting down"),
        () = terminate => tracing::info!("SIGTERM: shutting down"),
    }
}

/// Where the daemon's log lines go besides stderr, by whether stderr is
/// a terminal: there they are coloured and kept, like the TUI's, in
/// `<realm>/logs/rkat-tui-mob.log`; else stderr already is a file (the
/// launching client's `rkat-tui-mob.stderr.log`), written plain and once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogPlan {
    /// ANSI colour on the stderr lines.
    ansi: bool,
    /// The lines also go to `rkat-tui-mob.log`.
    file: bool,
}

impl LogPlan {
    fn for_stderr(is_terminal: bool) -> Self {
        Self {
            ansi: is_terminal,
            file: is_terminal,
        }
    }
}

/// Log to stderr and, when it is a terminal, also to
/// `<realm>/logs/rkat-tui-mob.log` ([`LogPlan`]; rotated when it is over
/// the limit, [`crate::paths::open_log`]; the file is skipped, with a
/// warning, when it cannot be opened).
fn init_logging(realm_root: &Path) {
    use std::io::IsTerminal as _;
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let plan = LogPlan::for_stderr(std::io::stderr().is_terminal());
    let filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    };
    let log_dir = realm_root.join("logs");
    let opened = plan
        .file
        .then(|| {
            std::fs::create_dir_all(&log_dir)
                .and_then(|()| crate::paths::open_log(&log_dir.join("rkat-tui-mob.log")))
                .map_err(|err| {
                    eprintln!("rkat-tui-mob: no log file in {}: {err}", log_dir.display());
                })
                .ok()
        })
        .flatten();
    let (file, not_rotated) = opened.map_or((None, None), |opened| {
        (Some(opened.file), opened.not_rotated)
    });
    let stderr = tracing_subscriber::fmt::layer()
        .with_ansi(plan.ansi)
        .with_writer(std::io::stderr)
        .with_filter(filter());
    let file = file.map(|file| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .with_filter(filter())
    });
    let _ = tracing_subscriber::registry()
        .with(stderr)
        .with(file)
        .try_init();
    if let Some(err) = not_rotated {
        tracing::warn!(error = %err, "rkat-tui-mob.log was not rotated: appending to it");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    /// The runtime shutdown's refusal of a stop that met a retire, with
    /// the engine's own wording.
    fn refused(reason: &str) -> Result<(), meerkat_core::SessionError> {
        Err(meerkat_core::SessionError::Store(Box::new(
            meerkat_runtime::RuntimeDriverError::RecoveryRepairBlocked {
                evidence_digest: None,
                reason: reason.to_string(),
            },
        )))
    }

    const STOP_MET_RETIRE: &str = "durability reload required after `lifecycle_target_validation`: stop durable persist target Stopped from live Stopped disagreed with generated lifecycle commit Retired";

    /// The refusal a retire of the engine's own causes in the mobs' stop
    /// counts as a clean stop once every retire of ours had settled, and
    /// only then: a retire of ours still under way, another lifecycle
    /// target, another step or another error keeps the refusal.
    #[test]
    fn only_a_stop_that_met_the_engine_s_own_retire_counts_as_clean() {
        assert!(past_the_engines_own_retire(Ok(()), true).is_ok());
        assert!(past_the_engines_own_retire(Ok(()), false).is_ok());
        assert!(past_the_engines_own_retire(refused(STOP_MET_RETIRE), true).is_ok());
        // The retire may be ours.
        assert!(past_the_engines_own_retire(refused(STOP_MET_RETIRE), false).is_err());
        // Another step, another commit, another target.
        for reason in [
            "durability reload required after `lifecycle_target_validation`: retire durable persist target Retired from live Retired disagreed with generated lifecycle commit Stopped",
            "durability reload required after `lifecycle_target_validation`: stop durable persist target Stopped from live Stopped disagreed with generated lifecycle commit Destroyed",
            "durability reload required after `lifecycle_commit`: stop persist failed: disk I/O error",
        ] {
            assert!(
                past_the_engines_own_retire(refused(reason), true).is_err(),
                "{reason}"
            );
        }
        let other =
            meerkat_core::SessionError::Store(Box::new(std::io::Error::other(STOP_MET_RETIRE)));
        assert!(past_the_engines_own_retire(Err(other), true).is_err());
    }

    /// A database file this process holds open is listed, its lock files
    /// are not, and the settle waits for the close (the negative case: an
    /// open file is never taken as closed).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_shutdown_waits_for_the_realms_open_databases() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let db = root.join("sessions.sqlite3");
        let lock = root.join("sessions.sqlite3.mfence");
        let held = std::fs::File::create(&db).unwrap();
        let _lock = std::fs::File::create(&lock).unwrap();
        assert_eq!(open_databases(&root), Some(vec![db.clone()]));
        let closer = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            drop(held);
        });
        let started = std::time::Instant::now();
        settle_stores(&root, std::time::Duration::from_secs(10)).await;
        assert!(started.elapsed() >= std::time::Duration::from_millis(100));
        assert_eq!(open_databases(&root), Some(Vec::new()));
        closer.await.unwrap();
    }

    /// The read-ahead reads a file whole, and a file it cannot open ends
    /// it quietly.
    #[test]
    fn the_read_ahead_reads_the_whole_file_and_never_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("binary");
        let size = READ_AHEAD_CHUNK * 2 + 123;
        std::fs::write(&file, vec![7_u8; size]).unwrap();
        assert_eq!(read_ahead(file).join().unwrap(), size);
        assert_eq!(read_ahead(dir.path().join("missing")).join().unwrap(), 0);
    }

    /// The start's catalog reads share one bound: two reads held behind
    /// running turns keep the start 3 s, not 3 s each; reads that end are
    /// all waited for.
    #[tokio::test(start_paused = true)]
    async fn the_catalog_reads_at_start_share_one_bound() {
        let started = tokio::time::Instant::now();
        let held = (0..2).map(|_| std::future::pending::<()>());
        assert!(!all_within(held, CATALOG_AT_START).await);
        assert_eq!(started.elapsed(), CATALOG_AT_START);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reads = (0..3).map(|_| {
            let done = std::sync::Arc::clone(&done);
            async move {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let started = tokio::time::Instant::now();
        assert!(all_within(reads, CATALOG_AT_START).await);
        assert_eq!(done.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(started.elapsed(), std::time::Duration::from_secs(1));
    }

    /// A daemon whose stderr is the launching client's log file writes it
    /// plain (no escape codes), and only there.
    #[test]
    fn a_daemon_logs_plain_and_once_when_its_stderr_is_a_file() {
        assert_eq!(
            LogPlan::for_stderr(false),
            LogPlan {
                ansi: false,
                file: false
            }
        );
        assert_eq!(
            LogPlan::for_stderr(true),
            LogPlan {
                ansi: true,
                file: true
            }
        );
    }

    #[test]
    fn the_daemon_shares_the_tui_engine_flags_and_refuses_the_ui_ones() {
        let cli = DaemonCli::try_parse_from([
            "rkat-tui-mob",
            "-w",
            "/tmp/ws",
            "--listen",
            "127.0.0.1:7777",
            "--model",
            "claude-sonnet-4-6",
            "--no-confinement",
        ])
        .unwrap();
        assert_eq!(cli.listen.port(), 7777);
        assert_eq!(
            DaemonCli::try_parse_from(["rkat-tui-mob"]).unwrap().listen,
            DEFAULT_LISTEN.parse().unwrap()
        );
        // No `--foreground` flag: the foreground is the only mode.
        assert!(DaemonCli::try_parse_from(["rkat-tui-mob", "--foreground"]).is_err());
        assert_eq!(cli.tui.model.as_deref(), Some("claude-sonnet-4-6"));
        assert!(cli.check().is_ok());
        for argv in [
            vec!["rkat-tui-mob", "hello"],
            vec!["rkat-tui-mob", "--resume", "last"],
            vec!["rkat-tui-mob", "-c"],
        ] {
            let cli = DaemonCli::try_parse_from(argv).unwrap();
            assert!(matches!(cli.check(), Err(DaemonError::Unsupported(_))));
        }
    }

    #[test]
    fn the_endpoint_file_lives_in_the_user_state_dir_keyed_by_workspace() {
        let state = Path::new("/state");
        let file = endpoint::file_in(state, Path::new("/w"));
        let key = endpoint::workspace_key(Path::new("/w"));
        assert_eq!(key.len(), endpoint::KEY_DIGITS);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(file, state.join("rkat-tui").join(&key).join(ENDPOINT_NAME));
        assert_ne!(key, endpoint::workspace_key(Path::new("/v")));
        let default = endpoint_file(Path::new("/w")).unwrap();
        assert!(!default.starts_with("/w"), "{}", default.display());
        assert!(default.ends_with(Path::new("rkat-tui").join(&key).join(ENDPOINT_NAME)));
    }

    /// No grant of the agent's confined shell holds the endpoint file and
    /// its token; a place in the workspace (`<workspace>/.rkat/tui`) is refused.
    #[test]
    fn the_confined_shell_is_granted_nothing_that_holds_the_endpoint_file() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace = std::fs::canonicalize(workspace.path()).unwrap();
        let requirement = bootstrap::confinement::lower(
            crate::cli::ConfinementArg::Workspace,
            &workspace,
            &bootstrap::HostPaths::detect(),
        )
        .unwrap()
        .unwrap();
        let spec = requirement.specification();
        let meerkat_core::confinement::FilesystemAccess::Paths(granted) = &spec.read else {
            panic!("a workspace plan grants named paths");
        };
        let default = endpoint_file(&workspace).unwrap();
        let dir = default.parent().unwrap();
        // The state directory may not exist yet: resolve its deepest
        // existing ancestor, as the grants are canonical.
        let mut existing = dir.to_path_buf();
        while !existing.exists() {
            existing.pop();
        }
        let resolved = std::fs::canonicalize(&existing)
            .unwrap()
            .join(dir.strip_prefix(&existing).unwrap());
        for grant in granted {
            assert!(
                !resolved.starts_with(grant.path()) && !dir.starts_with(grant.path()),
                "{} is inside the grant {}",
                dir.display(),
                grant.path().display()
            );
        }
        let plan = bootstrap::ConfinementPlan {
            shell: meerkat_tools::builtin::shell::ShellConfinement::Required { requirement },
            notices: Vec::new(),
            shell_env: None,
            granted: Default::default(),
            home: Default::default(),
        };
        assert_eq!(endpoint::exposing_grant(&plan, &resolved), None);
        // The old place, and any place in the workspace, is refused (the
        // grant is the workspace, or the temp dir that holds it).
        let old = workspace.join(".rkat").join("tui").join(ENDPOINT_NAME);
        assert!(matches!(
            check_endpoint_private(&plan, &old),
            Err(DaemonError::EndpointExposed { grant, .. }) if workspace.starts_with(&grant)
        ));
        // An unconfined shell is the trusted host: nothing to keep from it.
        let off = bootstrap::ConfinementPlan {
            shell: meerkat_tools::builtin::shell::ShellConfinement::TrustedHost,
            notices: Vec::new(),
            shell_env: None,
            granted: Default::default(),
            home: Default::default(),
        };
        check_endpoint_private(&off, &old).unwrap();
        // A refused place falls back to the next; with none safe, the
        // first refusal is the error.
        let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let fallback = outside.path().join("rt").join(ENDPOINT_NAME);
        let exposed_plan = plan;
        let granted_fallback = endpoint::exposing_grant(
            &exposed_plan,
            &std::fs::canonicalize(outside.path()).unwrap(),
        );
        if granted_fallback.is_none() {
            assert_eq!(
                choose_endpoint_file(&exposed_plan, &old, std::slice::from_ref(&fallback)).unwrap(),
                fallback
            );
        } else {
            eprintln!("SKIPPED: the current directory is granted to the shell here");
        }
        assert!(matches!(
            choose_endpoint_file(&exposed_plan, &old, &[]),
            Err(DaemonError::EndpointExposed { file, .. }) if file == old
        ));
    }
}
