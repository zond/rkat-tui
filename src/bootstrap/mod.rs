//! What the daemon builds before it composes its engine host: the realm,
//! the config, the agent factory, the approval engine and the client's
//! view of the workspace.
//!
//! 1. [`read_layers`] resolves the [`RuntimeScope`] and reads the layered
//!    `tui.toml` once ([`Layers`]); [`prepare`] adds the realm [`Config`].
//! 2. [`assemble`] picks the start-up model ([`plan_model`]) on the
//!    discovered endpoints ([`crate::endpoints`]), lowers `--confinement`
//!    into the shell's OS confinement ([`confinement::plan`], installed
//!    with `AgentFactory::with_shell_confinement`), builds the approval
//!    engine ([`approval::build`]), opens the realm persistence, takes the
//!    realm lease and builds the factory; the daemon composes its
//!    JSON-RPC runtime and mob host over the result (`crate::daemon`),
//!    and every member and helper it seats carries the gate as its
//!    `ToolDispatchAdmission`.
//!
//! The factory reads the realm's own `config.toml` through its owner
//! ([`realm_config`]) on every build. The configured endpoints are
//! projected into that document as realm connections
//! ([`crate::endpoints::project_endpoints`]), and a self-hosted endpoint's
//! models become aliases there ([`crate::endpoints::ensure_aliases`]), so
//! a session's auth binding and model resolve for `rkat`, REST and RPC on
//! the same realm too. Anywhere else the start-up model must be one the
//! catalog knows ([`crate::endpoints::check_catalogued`]).
//!
//! Context ([`instructions`], [`memory_probe`], [`mcp`]): a user-global
//! `SYSTEM.md` becomes the config's `system_prompt_file` when the realm sets
//! no prompt; the factory runs with native semantic memory (`memory_search`,
//! compaction-time indexing) when the realm's index opens; the effective
//! MCP set (realm `[[tools.mcp_servers]]`, project and user `mcp.toml`) is
//! loaded once and given to every session build as its declarative servers.

pub mod approval;
pub mod confinement;
pub mod credentials;
pub mod dirs;
pub mod instructions;
pub mod mcp;
pub mod mcp_import;
pub mod persona;
pub mod project_trust;
pub mod realm_config;
pub mod realm_home;
pub mod scope;
pub mod skills;
pub mod trust;

use std::path::PathBuf;
use std::sync::Arc;

use meerkat::{AgentFactory, LlmClient};
use meerkat_core::connection::RealmId;
use meerkat_core::{AuthBindingRef, Config, ConfigStore, McpServerConfig, Provider};
use meerkat_store::{
    RealmBackend, RealmLeaseGuard, RealmOrigin, realm_lease_dir, realm_paths_in,
    start_realm_lease_in,
};
use meerkat_tools::builtin::shell::ShellConfinement;

use crate::cli::Args;
use crate::endpoints::{
    EndpointError, EndpointRef, EndpointRegistry, ModelRefError, StartupPlan, StartupRequest,
    check_catalogued, check_ref, ensure_aliases, needs_lookup, plan_startup, project_endpoints,
};
use crate::error::TuiError;
use crate::models::{
    ModelCache, ModelLister, START_LIST_BOUND, fetch_lists, fetch_lists_within, live_lister,
};
use crate::thinking::ThinkingTable;
use meerkat_core::lifecycle::run_primitive::AnthropicThinkingConfig;

pub use approval::{ApprovalOverrides, ApprovalParts};
pub use confinement::{ConfinementPlan, HostPaths};
pub use dirs::GlobalDirs;
pub use instructions::InstructionSources;
pub use persona::HELPER_PERSONA;
pub use realm_config::RealmConfigStore;
pub use scope::{RuntimeScope, load_config, resolve_scope};

/// The model a session runs on, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    /// Endpoint name (`anthropic`, `litellm`, …).
    pub endpoint: String,
    /// Model id as the endpoint knows it.
    pub model: String,
    /// The provider whose client speaks the endpoint's dialect.
    pub provider: Provider,
    /// The explicit auth binding of a configured endpoint (`None`: default
    /// resolution, the built-in endpoints).
    pub auth_binding: Option<AuthBindingRef>,
    /// The Anthropic thinking `[thinking]` configures for the model on
    /// this endpoint (`None`: no override; see [`crate::thinking`]).
    pub thinking: Option<AnthropicThinkingConfig>,
    /// The engine's model id: the alias `<endpoint>:<model>` on a
    /// self-hosted endpoint ([`crate::endpoints::Endpoint::engine_model`]),
    /// else the model.
    pub engine_model: String,
    /// The engine's provider ([`Provider::SelfHosted`] on a self-hosted
    /// endpoint, else [`Self::provider`]).
    pub engine_provider: Provider,
    /// The engine's self-hosted server (the endpoint's name), on a
    /// self-hosted endpoint.
    pub self_hosted_server: Option<String>,
}

impl ModelChoice {
    /// The choice with the thinking `table` configures for it.
    #[must_use]
    pub fn with_thinking(mut self, table: &ThinkingTable) -> Self {
        self.thinking = table.resolve(Some(self.endpoint.as_str()), self.provider, &self.model);
        self
    }

    /// The choice as an `endpoint:model` reference.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn reference(&self) -> EndpointRef {
        EndpointRef::new(self.endpoint.as_str(), self.model.clone())
    }
}

/// The choice for `reference` on `endpoints`.
fn choice_for(
    endpoints: &EndpointRegistry,
    reference: &EndpointRef,
) -> Result<ModelChoice, TuiError> {
    let endpoint = endpoints.get(&reference.endpoint).ok_or_else(|| {
        EndpointError::from(ModelRefError::UnknownEndpoint {
            name: reference.endpoint.clone(),
            known: endpoints.names(),
        })
    })?;
    Ok(ModelChoice {
        endpoint: endpoint.name.clone(),
        model: reference.model.clone(),
        provider: endpoint.provider(),
        auth_binding: endpoint.binding(),
        thinking: None,
        engine_model: endpoint.engine_model(&reference.model),
        engine_provider: endpoint.engine_provider(),
        self_hosted_server: endpoint.self_hosted_server(),
    })
}

/// Engine-level overrides for [`assemble`].
#[derive(Default, Clone)]
pub struct BootstrapOptions {
    /// Serve every session with this client instead of resolving provider
    /// credentials (tests, or a host that already built a client). With an
    /// override the user's provider token store is not opened, the
    /// classifier runs on the same client, and every built-in endpoint
    /// exists (keyless, so its list is not fetched).
    pub llm_override: Option<Arc<dyn LlmClient>>,
    /// Approval-engine overrides (classifier, escalation timeout).
    pub approval: ApprovalOverrides,
    /// Fetch model lists with this instead of the live endpoints.
    pub lister: Option<ModelLister>,
    /// The directories outside the workspace a confined shell may use
    /// (default: [`HostPaths::detect`]).
    pub host_paths: Option<HostPaths>,
    /// Tests that run the engine's own clients against a fake endpoint:
    /// never open the user's provider token store.
    #[cfg(any(test, feature = "test-support"))]
    pub without_token_store: bool,
    /// Tests: keep the credentials (the MCP logins) in this directory, a
    /// file store of its own, even beside an LLM override (the user's
    /// `<config dir>/meerkat/credentials` otherwise).
    #[cfg(any(test, feature = "test-support"))]
    pub credential_root: Option<PathBuf>,
}

/// The names of the variables holding this daemon's LLM keys: the
/// built-in providers' ([`credentials::builtin_key_variables`]), every
/// `api_key_env` the layered `[endpoints.<name>]` give (one skipped for a
/// missing key included), and every key variable an endpoint in force
/// reads. Names only, sorted, each once.
fn llm_key_variables(
    config: &Config,
    realm: Option<&RealmId>,
    configured: &std::collections::BTreeMap<String, crate::config::LayeredEndpoint>,
    endpoints: &EndpointRegistry,
) -> Vec<String> {
    let mut names = credentials::builtin_key_variables(config, realm);
    names.extend(
        configured
            .values()
            .filter_map(|layered| layered.section.api_key_env.clone()),
    );
    names.extend(
        endpoints
            .iter()
            .filter_map(|e| e.key_env().map(str::to_string)),
    );
    names.retain(|name| !name.is_empty());
    names.sort();
    names.dedup();
    names
}

/// The shell's extra grants: the command line's `--confinement-read`/
/// `--confinement-write`, then the `[confinement]` grants of the user's own
/// `tui.toml` layers (which yield to the flags, see
/// [`confinement::grants_with`]).
fn extra_grants(args: &Args, layered: &crate::config::Layered) -> confinement::ExtraGrants {
    let mut extra = confinement::ExtraGrants::from_args(args);
    extra.extend_from(&layered.confinement);
    extra.ssh_keys = crate::config::registry::sandbox_ssh_keys_in_force(&layered.layers);
    extra.git_config = crate::config::registry::sandbox_git_config_in_force(&layered.layers);
    extra
}

/// Refuse a shell confinement `plan` that reaches the realm directory
/// `realm` ([`realm_home::exposing_grant`]): the confined shell must not
/// read or rewrite the sessions, approvals, rules or the audit log. An
/// unconfined shell is the trusted host and passes.
///
/// # Errors
///
/// [`TuiError::RealmExposed`] naming the grant.
pub fn check_realm_private(
    plan: &ConfinementPlan,
    realm: &std::path::Path,
) -> Result<(), TuiError> {
    match realm_home::exposing_grant(plan, realm) {
        Some(grant) => Err(TuiError::RealmExposed {
            realm: realm.to_path_buf(),
            grant,
        }),
        None => Ok(()),
    }
}

/// The user's `!` shell of `layers`: the user's shell in the workspace,
/// with the `[shell]` timeout (see [`crate::user_shell`]).
#[must_use]
pub fn user_shell(layers: &Layers) -> crate::user_shell::UserShell {
    let Layers { scope, layered, .. } = layers;
    crate::user_shell::UserShell::of_user(
        scope.project_root.as_path(),
        std::time::Duration::from_secs(layered.shell.user_timeout_secs),
    )
}

/// The workspace and its layered `tui.toml`, read once at start and handed
/// to the process that runs (the client or the daemon).
#[derive(Debug)]
pub struct Layers {
    /// The workspace and realm.
    pub scope: RuntimeScope,
    /// The `tui.toml` layers (global, realm, project, command line).
    pub layered: crate::config::Layered,
    /// What reading them had to say.
    pub notices: Vec<String>,
}

/// Resolve the runtime scope and read its `tui.toml` layers.
///
/// # Errors
///
/// See [`resolve_scope`]; [`TuiError::Overlay`] / [`TuiError::Approval`]
/// when the layers cannot be read.
pub fn read_layers(args: &Args) -> Result<Layers, TuiError> {
    let scope = resolve_scope(args)?;
    let (layered, layer_notices) = approval::load_layers(&scope, args)?;
    let notices = scope
        .offer
        .clone()
        .into_iter()
        .chain(layer_notices)
        .collect();
    Ok(Layers {
        scope,
        layered,
        notices,
    })
}

/// [`read_layers`], then the realm config.
///
/// # Errors
///
/// See [`read_layers`] and [`load_config`].
pub async fn prepare(args: &Args) -> Result<(Layers, Config), TuiError> {
    let layers = read_layers(args)?;
    let config = load_config(&layers.scope).await?;
    Ok((layers, config))
}

/// What the daemon builds before it composes its engine host
/// (`crate::daemon`: the JSON-RPC `SessionRuntime` and its mob state).
/// The persistence is still unopened by any service; the realm lease is
/// held.
pub struct Assembled {
    /// Project, conventions roots and realm.
    pub scope: RuntimeScope,
    /// The realm document the factory reads on every build.
    pub realm_config: Arc<RealmConfigStore>,
    /// The effective config at start-up.
    pub effective: Config,
    /// Model of new sessions.
    pub choice: ModelChoice,
    /// The `[thinking]` settings.
    pub thinking: ThinkingTable,
    /// The LLM endpoints of this process.
    pub endpoints: EndpointRegistry,
    /// The shell's OS confinement.
    pub confinement: ConfinementPlan,
    /// The realm's stores, for the session substrate to take.
    pub persistence: meerkat::PersistenceBundle,
    /// Backend pinned in the realm manifest.
    pub backend: RealmBackend,
    /// This process's realm lease.
    pub realm_lease: RealmLeaseGuard,
    /// The agent factory every session and member is built with.
    pub factory: AgentFactory,
    /// The approval engine and the channels a UI serves.
    pub approval: ApprovalParts,
    /// The declarative MCP servers every session build carries.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Where each of them is defined, and the untrusted project file's
    /// servers that do not start (`/mcp`).
    pub mcp_sources: (
        Vec<(String, crate::daemon::protocol::McpSource)>,
        Vec<(McpServerConfig, crate::daemon::protocol::McpSource)>,
    ),
    /// The workspace files that make the host run something, and their trust.
    pub project_inputs: project_trust::ProjectInputs,
    /// Whether sessions get native semantic memory.
    pub memory: bool,
    /// The engine's task store.
    pub tasks_db: PathBuf,
    /// The context-compaction policy of the `tui.toml` `[auto]` settings.
    pub compaction: crate::ui::compaction::CompactionPolicy,
    /// `[auto] compact_prepare` and `compact_prepare_at`
    /// (`crate::daemon::prepare`).
    pub compact_prepare: crate::config::settings::PrepareSetting,
    /// Every `tui.toml` layer's raw table as read at start: what the
    /// daemon's settings resolve from (`crate::daemon::settings`).
    pub layers: crate::config::registry::Layers,
    /// The start-up model's context window ([`model_window`]): what the
    /// compaction threshold is computed from.
    pub context_window: Option<u64>,
    /// How deep helpers may nest.
    pub helper_max_depth: u8,
    /// How far the agents' and helpers' `glob` and `grep` may go.
    pub search_limits: crate::tools::SearchLimits,
    /// `[daemon] principal` of the user's `tui.toml` layers.
    pub daemon_principal: Option<String>,
    /// Start-up notices (warnings).
    pub notices: Vec<String>,
    /// The client every session uses instead of resolving credentials
    /// ([`BootstrapOptions::llm_override`]).
    pub llm_override: Option<Arc<dyn LlmClient>>,
    /// The start-up model's endpoint list this start did without, to read
    /// once the daemon serves.
    pub later_listing: Option<LaterListing>,
}

impl Assembled {
    /// Where the instruction files of every session build come from.
    #[must_use]
    pub fn instructions(&self) -> InstructionSources {
        InstructionSources::of(&self.scope)
    }
}

/// Make the start-up model known to the realm config before a session is
/// built on it. Every fact of a self-hosted endpoint's models is its own:
/// the start-up model, the classifier's and every model it lists get an
/// alias, so a switch or a helper finds its model in the registry the
/// session was built with. Anywhere else only a model the engine's catalog
/// knows runs.
async fn register_start_model(
    realm_config: &RealmConfigStore,
    endpoints: &EndpointRegistry,
    choice: &ModelChoice,
    models: Option<&ModelCache>,
    settings: &crate::config::AutoSettings,
) -> Result<(), TuiError> {
    match endpoints.get(choice.endpoint.as_str()) {
        Some(endpoint) if endpoint.is_self_hosted() => {
            let classifier = approval::classifier_model(settings, &choice.model);
            self_hosted_aliases(realm_config, endpoint, &choice.model, &classifier, models).await?;
        }
        Some(endpoint) => {
            let config = realm_config
                .get()
                .await
                .map_err(EndpointError::ConfigRead)?;
            check_catalogued(&config, endpoint, &choice.model)?;
        }
        None => {}
    }
    Ok(())
}

/// The aliases [`register_start_model`] gives a self-hosted `endpoint`:
/// `model`, the `classifier`'s and every model `models` lists for it, each
/// with what the list says of it. Returns whether the document changed.
async fn self_hosted_aliases(
    realm_config: &RealmConfigStore,
    endpoint: &crate::endpoints::Endpoint,
    model: &str,
    classifier: &str,
    models: Option<&ModelCache>,
) -> Result<bool, EndpointError> {
    let listed = models.and_then(|cache| cache.entry(&endpoint.name, model));
    let mut wanted: Vec<(&str, Option<&crate::models::ModelEntry>)> = vec![(model, listed)];
    if classifier != model {
        let entry = models.and_then(|cache| cache.entry(&endpoint.name, classifier));
        wanted.push((classifier, entry));
    }
    if let Some(Ok(list)) = models.and_then(|cache| cache.get(&endpoint.name)) {
        for entry in list {
            if !wanted.iter().any(|(id, _)| *id == entry.id) {
                wanted.push((entry.id.as_str(), Some(entry)));
            }
        }
    }
    ensure_aliases(realm_config.runtime(), endpoint, &wanted).await
}

/// The realm's configuration as it is now, for a model client built after
/// the start (`/btw`'s, the classifier's): a model's alias written since
/// (`/model`, `/auto model`, a model list read once the daemon serves) is
/// in it. `at_start` when it cannot be read (logged).
pub(crate) async fn current_config(realm_config: &RealmConfigStore, at_start: Config) -> Config {
    match realm_config.get().await {
        Ok(config) => config,
        Err(err) => {
            tracing::warn!(error = %err, "cannot read the realm's configuration for a model client; using the start's");
            at_start
        }
    }
}

/// Whether the realm document holds what `endpoint`'s last list said of
/// `model`: a self-hosted endpoint's alias of it with a context window. A
/// start on such a model need not wait for the list ([`LaterListing`]).
fn listed_before(config: &Config, endpoint: &crate::endpoints::Endpoint, model: &str) -> bool {
    endpoint.is_self_hosted()
        && config
            .self_hosted
            .models
            .get(&endpoint.engine_model(model))
            .is_some_and(|alias| alias.context_window.is_some())
}

/// The start-up model's endpoint list a start did without, because the
/// realm document holds what the last one said ([`listed_before`]): read
/// once the daemon serves ([`LaterListing::run`]), and the aliases written
/// from it as the start would have. Until then the start-up model runs on
/// the stored alias: its context window (and so the compaction
/// thresholds), output limit and capabilities as the last list gave them.
pub struct LaterListing {
    realm_config: Arc<RealmConfigStore>,
    endpoint: crate::endpoints::Endpoint,
    model: String,
    classifier: String,
    lister: ModelLister,
    /// The window the start took from the stored alias.
    window: Option<u64>,
}

impl LaterListing {
    /// Read the list (each request bounded by the lister's own timeout) and
    /// write the aliases it gives: every session built from then on (a new
    /// agent or conversation, a helper) gets the new figures, as the
    /// factory reads the realm document on every build. A list that fails
    /// changes nothing. The start-up model's window when the list gave it
    /// another than the start took (`None`: the same, or none): the caller
    /// moves the compaction thresholds computed of it
    /// (`crate::daemon::engine::WindowFigures`); the agents seated at
    /// start keep the stored figures until they are built again.
    pub async fn run(self) -> Option<u64> {
        let results = fetch_lists(&self.lister, vec![self.endpoint.clone()]).await;
        let (cache, _) = ModelCache::from_results(results);
        if let Some(Err(err)) = cache.get(&self.endpoint.name) {
            tracing::warn!(endpoint = %self.endpoint.name, error = %err, "the model list read after the start failed; the stored aliases stay");
            return None;
        }
        let window = cache
            .entry(&self.endpoint.name, &self.model)
            .and_then(|entry| entry.context_window);
        match self_hosted_aliases(
            &self.realm_config,
            &self.endpoint,
            &self.model,
            &self.classifier,
            Some(&cache),
        )
        .await
        {
            Ok(changed) => {
                tracing::info!(endpoint = %self.endpoint.name, changed, "read the model list after the start");
            }
            Err(err) => {
                tracing::warn!(endpoint = %self.endpoint.name, error = %err, "the aliases of the model list read after the start were not written");
                return None;
            }
        }
        if window.is_some() && window != self.window {
            tracing::warn!(
                endpoint = %self.endpoint.name,
                model = %self.model,
                was = ?self.window,
                now = ?window,
                "the start-up model's context window changed; the compaction thresholds follow it now, and each agent's own window when it is built again"
            );
            return window;
        }
        None
    }
}

/// Open the workspace realm's persistence and take its lease (one daemon
/// per realm).
async fn open_realm(
    scope: &RuntimeScope,
    lease_surface: &str,
) -> Result<
    (
        meerkat_store::RealmManifest,
        meerkat::PersistenceBundle,
        RealmLeaseGuard,
    ),
    TuiError,
> {
    let realm_root = realm_paths_in(&scope.realms_root, &scope.realm_id).root;
    let (manifest, persistence) = meerkat::open_realm_persistence_in(
        &scope.realms_root,
        &scope.realm_id,
        None,
        Some(RealmOrigin::Workspace),
    )
    .await
    .map_err(|source| TuiError::PersistenceOpen {
        realm_root,
        source: Box::new(source),
    })?;
    let lease = start_realm_lease_in(&scope.realms_root, &scope.realm_id, None, lease_surface)
        .await
        .map_err(|source| TuiError::RealmLease {
            realm_id: scope.realm_id.clone(),
            lease_dir: realm_lease_dir(&realm_paths_in(&scope.realms_root, &scope.realm_id)),
            source: Box::new(source),
        })?;
    Ok((manifest, persistence, lease))
}

/// Resolve endpoints, model, confinement, trust, approval engine and MCP
/// set, open the realm persistence, take the realm lease under
/// `lease_surface` and build the factory: everything the daemon composes
/// its engine host over.
///
/// # Errors
///
/// [`TuiError::Endpoint`] when no start-up model can be chosen,
/// [`TuiError::Confinement`] when `--confinement` cannot be enforced,
/// [`TuiError::PersistenceOpen`] / [`TuiError::RealmLease`] when the realm
/// cannot be opened, and [`TuiError::Overlay`] / [`TuiError::Approval`]
/// when the approval rules cannot be loaded.
pub async fn assemble(
    layers: Layers,
    config: Config,
    args: &Args,
    options: BootstrapOptions,
    lease_surface: &str,
) -> Result<Assembled, TuiError> {
    let Layers {
        scope,
        mut layered,
        notices: mut approval_notices,
    } = layers;
    let realm = RealmId::parse(scope.realm_id.clone()).ok();
    let trust = Arc::new(parking_lot::Mutex::new(approval::trust_record(&scope)));
    let project_inputs = project_trust::ProjectInputs::new(&scope, trust, args.trust_project);
    let (mut endpoints, endpoint_notices) =
        EndpointRegistry::discover(&config, realm.as_ref(), &layered.endpoints)?;
    if options.llm_override.is_some() {
        endpoints.add_keyless_builtins();
    }
    let lister = options.lister.clone().unwrap_or_else(live_lister);
    let (thinking, thinking_notices) =
        ThinkingTable::validate(std::mem::take(&mut layered.thinking), endpoints.as_slice());
    let (choice, mut models) = plan_model(args, &config, &endpoints, &lister).await?;
    // A configured endpoint is the authority for its models' facts: its
    // list is read even when the model was named explicitly. When the
    // realm document holds what its last list said of the model, after
    // the daemon serves; else now, for at most [`START_LIST_BOUND`].
    let mut list_later = None;
    let mut list_notices = Vec::new();
    if models.is_none()
        && let Some(endpoint) = endpoints
            .get(choice.endpoint.as_str())
            .filter(|e| !e.is_builtin() && e.has_key())
    {
        if listed_before(&config, endpoint, &choice.model) {
            list_later = Some(endpoint.clone());
        } else {
            let results =
                fetch_lists_within(&lister, vec![endpoint.clone()], START_LIST_BOUND).await;
            let cache = ModelCache::from_results(results).0;
            if let Some(Err(err)) = cache.get(&endpoint.name) {
                list_notices.push(format!(
                    "endpoint `{}` did not list its models at start ({err}): the model's context window and limits are unknown until a start that reads them",
                    endpoint.name
                ));
            }
            models = Some(cache);
        }
    }
    let choice = choice.with_thinking(&thinking);

    let realm_config = Arc::new(
        RealmConfigStore::new(
            &scope.config_path(),
            scope.config_state_path(),
            Some(scope.global.clone()),
        )
        .with_inputs(project_inputs.clone()),
    );
    realm_config.set_turn_limit(crate::config::registry::int_in_force(
        &crate::config::registry::CHECKPOINT_STEPS,
        &layered.layers,
    ));
    project_inputs.set_claude_skills(crate::config::registry::claude_project_in_force(
        &layered.layers,
    ));
    project_inputs.set_mcp_project_files(crate::config::registry::mcp_project_files_in_force(
        &layered.layers,
    ));
    let mcp_files = mcp::Files {
        listed: crate::config::registry::mcp_files_in_force(&layered.layers),
        shared: crate::config::registry::mcp_shared_in_force(&layered.layers)
            .then(|| scope.global.shared_mcp_dir())
            .flatten(),
        llm_keys: llm_key_variables(&config, realm.as_ref(), &layered.endpoints, &endpoints),
        oauth_servers: crate::config::registry::mcp_oauth_servers_in_force(&layered.layers),
    };
    let claude = project_inputs
        .claude_skills_on()
        .then(|| project_inputs.claude_skills_dir());
    let project_skills = scope.context_root.join(".rkat").join("skills");
    let shared_skills = crate::config::registry::skills_shared_in_force(&layered.layers)
        .then(|| scope.global.shared_skills_dir())
        .flatten();
    let mut skill_notices_early = Vec::new();
    if let Some(dir) = shared_skills.as_deref().filter(|dir| dir.is_dir())
        && let Some(why) = skills::skipped(dir, &project_skills, claude.as_deref())
    {
        skill_notices_early.push(format!(
            "skills.shared: {} is skipped ({why}); set skills.shared = false to stop reading it",
            dir.display()
        ));
    }
    realm_config.set_skill_directories(skills::for_workspace(
        skills::with_shared(
            crate::config::registry::skill_directories_in_force(&layered.layers),
            shared_skills,
        ),
        &project_skills,
        claude.as_deref(),
    ));
    project_endpoints(realm_config.runtime(), endpoints.as_slice()).await?;
    let listed = models
        .as_ref()
        .and_then(|cache| cache.entry(choice.endpoint.as_str(), &choice.model));
    register_start_model(
        &realm_config,
        &endpoints,
        &choice,
        models.as_ref(),
        &layered.settings,
    )
    .await?;
    let effective = realm_config
        .get()
        .await
        .map_err(EndpointError::ConfigRead)?;
    let context_window = model_window(&effective, &endpoints, &choice, listed);
    let later_listing = list_later.map(|endpoint| LaterListing {
        realm_config: Arc::clone(&realm_config),
        endpoint,
        model: choice.model.clone(),
        classifier: approval::classifier_model(&layered.settings, &choice.model),
        lister: lister.clone(),
        window: context_window,
    });

    let host_paths = options
        .host_paths
        .clone()
        .unwrap_or_else(HostPaths::detect_with_home);
    let realm_root = realm_paths_in(&scope.realms_root, &scope.realm_id).root;
    let settings_file = scope.global.rules_file();
    let token_store = credential_store(&options);
    let credential_root = token_store
        .as_ref()
        .and_then(meerkat::TokenStoreBackend::credential_root);
    // The user's skill directories, read-only: each one that would reach
    // what the checks below keep from the shell is left out with a notice.
    let mut extra = extra_grants(args, &layered);
    let (readable, skill_notices) = {
        let mut kept: Vec<PathBuf> = vec![realm_root.clone(), settings_file.clone()];
        kept.extend(scope.project_root.secret_roots().iter().cloned());
        kept.extend(credential_root.clone());
        kept.extend(crate::daemon::endpoint::search_dirs());
        kept.extend(
            scope
                .user_config_root
                .as_ref()
                .map(|root| root.join(".rkat")),
        );
        skills::reach(
            Some(&scope.global),
            &realm_config.skill_directories(),
            &kept,
        )
    };
    extra.skills = readable;
    let mut confinement = confinement::plan(
        args.effective_confinement(),
        scope.project_root.as_path(),
        &config,
        &host_paths,
        &extra,
    )?;
    confinement.notices.extend(skill_notices);
    realm_config.set_skill_reach(confinement.granted.skills.clone());

    check_realm_private(&confinement, &realm_root)?;
    if let Some(grant) = realm_home::exposing_grant(&confinement, &settings_file) {
        return Err(TuiError::SettingsExposed {
            file: settings_file,
            grant,
        });
    }
    // The provider tokens and the MCP logins: never in the shell's reach.
    if let Some(root) = credential_root {
        check_credentials_private(&confinement, &root)?;
    }
    let (manifest, persistence, realm_lease) = open_realm(&scope, lease_surface).await?;
    let store_path = persistence
        .store_path()
        .map_or_else(|| realm_root.clone(), PathBuf::from);

    let mut notices: Vec<String> = list_notices;
    let memory = memory_probe(&store_path, manifest.backend, &mut notices);
    let tasks_db = tasks_db(&store_path);
    let factory = build_factory(
        &scope,
        store_path,
        FactoryToggles {
            token_store,
            memory,
        },
        &confinement.shell,
        Arc::new(project_inputs.clone()),
    );
    let compaction = layered.settings.compaction_policy(None);
    let compact_prepare = crate::config::settings::PrepareSetting::of(&layered.layers);
    let layers = layered.layers.clone();
    approval_notices.extend(endpoint_notices.iter().map(ToString::to_string));
    approval_notices.extend(thinking_notices);
    let helper_depth = layered.helpers.max_depth;
    let search_limits = layered.search;
    let daemon_principal = layered.daemon_principal.clone();
    let containment = {
        use crate::approval::classifier::Containment;
        match args.effective_confinement() {
            crate::cli::ConfinementArg::Workspace => Containment::Sandbox {
                network: true,
                ssh_keys: confinement.home.ssh.is_some(),
            },
            crate::cli::ConfinementArg::Strict => Containment::Sandbox {
                network: false,
                ssh_keys: confinement.home.ssh.is_some(),
            },
            crate::cli::ConfinementArg::Off => Containment::None,
            crate::cli::ConfinementArg::External => Containment::External {
                network: !args.external_no_network,
            },
        }
    };
    // The choice was made on one of `endpoints` ([`choice_for`]).
    let start_endpoint = endpoints
        .get(choice.endpoint.as_str())
        .cloned()
        .ok_or_else(|| {
            EndpointError::from(ModelRefError::UnknownEndpoint {
                name: choice.endpoint.clone(),
                known: endpoints.names(),
            })
        })?;
    let approval = approval::build(
        &scope,
        layered,
        approval_notices,
        (
            confinement.granted.clone(),
            containment,
            confinement.background_jobs(),
        ),
        approval::ClassifierSource {
            factory: &factory,
            config: &effective,
            store: Arc::clone(&realm_config),
            endpoint: start_endpoint,
            model: choice.model.clone(),
            llm_override: options.llm_override.clone(),
            endpoints: &endpoints,
        },
        &options.approval,
    )
    .await?;
    let mcp = mcp::load(&scope, &config, &project_inputs, &mcp_files)
        .await?
        .with_command_line(mcp::command_line_servers(&args.mcp_server)?);
    let mut refused = mcp.refused;
    // What the project's inputs would add that is not trusted.
    for item in project_inputs.guard(&mut config.clone()).await {
        if !refused.contains(&item) {
            refused.push(item);
        }
    }
    notices.extend(skill_notices_early);
    notices.extend(project_inputs.notice(&refused));
    notices.extend(project_inputs.claude_skills_notice());
    // A skill of a trusted project `.claude/skills` that is left out is
    // said as for the user's directories.
    if realm_config.skills_mirror().project_read().is_some() {
        let dir = project_inputs.claude_skills_dir();
        let skills = skills::left_out(&dir);
        if !skills.is_empty() {
            notices.push(crate::config::Notice::SkillsLeftOut { path: dir, skills }.to_string());
        }
    }
    notices.extend(mcp.notices);
    Ok(Assembled {
        scope,
        realm_config,
        effective,
        choice,
        thinking,
        endpoints,
        confinement,
        persistence,
        backend: manifest.backend,
        realm_lease,
        factory,
        approval,
        mcp_servers: mcp.servers,
        mcp_sources: (mcp.sources, mcp.untrusted),
        project_inputs,
        memory,
        tasks_db,
        compaction,
        compact_prepare,
        layers,
        context_window,
        helper_max_depth: helper_depth,
        search_limits,
        daemon_principal,
        notices,
        llm_override: options.llm_override,
        later_listing,
    })
}

/// The context window of `choice`'s model: a configured endpoint's own
/// listing (`listed`), else the realm's model registry; for a built-in
/// endpoint the registry (the catalog, or a profile written from a
/// listing), else the listing.
#[must_use]
pub fn model_window(
    config: &Config,
    endpoints: &EndpointRegistry,
    choice: &ModelChoice,
    listed: Option<&crate::models::ModelEntry>,
) -> Option<u64> {
    let registry = || {
        crate::endpoints::registry_context_window(
            config,
            choice.engine_provider,
            &choice.engine_model,
        )
    };
    let configured = endpoints
        .get(choice.endpoint.as_str())
        .is_some_and(|e| !e.is_builtin());
    crate::endpoints::context_window(configured, registry, || {
        listed.and_then(|entry| entry.context_window)
    })
}

/// Whether `options` keep the user's token store closed (tests only).
#[cfg(any(test, feature = "test-support"))]
fn without_token_store(options: &BootstrapOptions) -> bool {
    options.without_token_store
}

#[cfg(not(any(test, feature = "test-support")))]
fn without_token_store(_: &BootstrapOptions) -> bool {
    false
}

/// The canonical home directory, if any.
fn dirs_home() -> Option<PathBuf> {
    ::dirs::home_dir().map(|home| std::fs::canonicalize(&home).unwrap_or(home))
}

/// The SQLite file the factory keeps every session's tasks in (the task
/// tools' [`meerkat_tools::SqliteTaskStore`], scoped by session id).
/// Upstream ask: the facade names this path only inside its dispatcher
/// build (`store_path.join("tasks.db")`), so it is mirrored here.
#[must_use]
pub fn tasks_db(store_path: &std::path::Path) -> PathBuf {
    store_path.join("tasks.db")
}

/// Directory of the realm's semantic-memory index (where the factory opens
/// its `HnswMemoryStore`).
#[must_use]
pub fn memory_dir(store_path: &std::path::Path) -> PathBuf {
    store_path.join("memory")
}

/// Whether sessions get native semantic memory: the realm keeps files (not
/// an in-memory backend) and its index opens. The index is opened once
/// here so a failure (an unwritable or damaged index) degrades
/// to a start-up notice instead of failing every session build.
fn memory_probe(
    store_path: &std::path::Path,
    backend: RealmBackend,
    notices: &mut Vec<String>,
) -> bool {
    if backend == RealmBackend::Memory {
        return false;
    }
    let dir = memory_dir(store_path);
    match meerkat_memory::HnswMemoryStore::open(&dir) {
        Ok(_) => true,
        Err(err) => {
            notices.push(format!(
                "semantic memory is off for this run (memory_search unavailable, compaction does not index): cannot open {}: {err}",
                dir.display()
            ));
            false
        }
    }
}

/// The credential store the factory attaches: the user's default
/// (`<config dir>/meerkat/credentials`), or a test's own directory.
/// `None`: none (environment keys only, no MCP login).
fn credential_store(options: &BootstrapOptions) -> Option<meerkat::TokenStoreBackend> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(root) = &options.credential_root {
        return Some(meerkat::TokenStoreBackend::File { root: root.clone() });
    }
    if options.llm_override.is_some() || without_token_store(options) {
        return None;
    }
    match meerkat::TokenStoreBackend::default_auto() {
        Ok(backend) => Some(backend),
        Err(err) => {
            tracing::warn!(error = %err, "provider token store unavailable; using environment keys only");
            None
        }
    }
}

/// Refuse a shell confinement `plan` that reaches the credential store's
/// directory `root` (the provider tokens and the MCP logins), as the realm
/// is refused ([`check_realm_private`]).
///
/// # Errors
///
/// [`TuiError::CredentialsExposed`] naming the grant.
pub fn check_credentials_private(
    plan: &ConfinementPlan,
    root: &std::path::Path,
) -> Result<(), TuiError> {
    match realm_home::exposing_grant(plan, root) {
        Some(grant) => Err(TuiError::CredentialsExposed {
            root: root.to_path_buf(),
            grant,
        }),
        None => Ok(()),
    }
}

/// Optional factory capabilities.
#[derive(Debug, Clone)]
struct FactoryToggles {
    /// The credential store to attach ([`credential_store`]).
    token_store: Option<meerkat::TokenStoreBackend>,
    /// Native semantic memory (`memory_search`, compaction indexing).
    memory: bool,
}

/// The agent factory every session is built with.
///
/// `project_root` and `context_root` are the workspace, so the factory's
/// native `AGENTS.md`, skills and hooks discovery see the project. Builtin
/// tools and the shell are on: every call passes the approval gate each
/// member carries, and the shell runs under the OS confinement the caller
/// installs ([`confinement::plan`]). Mob tools are on (helpers, see
/// [`crate::mobs`]); semantic memory when `toggles.memory`
/// (the index lives under `store_path`, see [`memory_dir`]). The file
/// and note tools come in per member as external tools (see
/// `crate::daemon::engine`). The factory's `runtime_root` is the realm, so every
/// shell call runs in durable process custody (`<realm>/process_custody`),
/// which the runtime-backed composition settles on every attachment.
/// `with_token_store` attaches the user's provider token store, so OAuth and
/// stored keys resolve like they do for `rkat`.
fn build_factory(
    scope: &RuntimeScope,
    store_path: PathBuf,
    toggles: FactoryToggles,
    shell_confinement: &ShellConfinement,
    hook_source_trust: Arc<dyn meerkat::HookSourceTrust>,
) -> AgentFactory {
    let mut factory = AgentFactory::new(store_path)
        .with_shell_confinement(shell_confinement.clone())
        // The factory judges the project hook file over the bytes it reads
        // on each build (see `project_trust`).
        .with_hook_source_trust(hook_source_trust)
        .runtime_root(scope.realm_root())
        .project_root(scope.project_root.as_path())
        .context_root(scope.context_root.clone())
        .builtins(true)
        .shell(true)
        .memory(toggles.memory)
        .mob(true)
        // The engine's schedule tools (`meerkat_schedule_*`); the firing
        // host is the runtime's (`crate::daemon::engine`).
        .schedule(true);
    if let Some(user_root) = &scope.user_config_root {
        factory = factory.user_config_root(user_root.clone());
    }
    if let Some(backend) = &toggles.token_store {
        factory = match backend.clone().open_with_refresh_authority() {
            Ok(persistence) => factory.with_provider_auth_persistence(persistence),
            Err(err) => {
                tracing::warn!(error = %err, "provider token store unavailable; using environment keys only");
                factory
            }
        };
    }
    protect_host_inputs(factory, scope, toggles.token_store.as_ref())
}

/// Declare to `factory` what the engine's own file tools (`apply_patch`,
/// `blob_save_file`, which run in this process, outside the shell's
/// confinement) must never write, besides the `.rkat` directories the
/// engine always refuses: the realm state root and the realm's
/// documents, the user config document, rkat-tui's global config
/// directory (`tui.toml`, the trust record), the convention sources and,
/// with `token_store`, the credential store. The engine applies only the
/// paths strictly inside a dispatcher's project root, so with the default
/// layout (the realm under `~/.rkat/tui/workspaces/`) this matters when
/// `--config-dir` or `--user-config-root` put state inside the workspace
/// (`--no-confinement` allows that).
fn protect_host_inputs(
    factory: AgentFactory,
    scope: &RuntimeScope,
    token_store: Option<&meerkat::TokenStoreBackend>,
) -> AgentFactory {
    use meerkat::{HostConfinement, HostInput};

    let user_document = scope
        .user_config_root
        .as_ref()
        .map(|root| root.join(".rkat").join("config.toml"));
    let mut inputs = HostConfinement::host_inputs(&scope.realms_root, user_document.as_deref());
    inputs.push((HostInput::RealmState, scope.realm_root()));
    inputs.push((HostInput::RealmState, scope.global.config.clone()));
    if let Some(backend) = token_store {
        inputs.extend(HostConfinement::credential_store_input(backend));
    }
    factory.with_protected_host_inputs(
        &inputs,
        &HostConfinement::realm_documents(&scope.realm_root()),
        &HostConfinement::convention_sources(
            Some(&scope.context_root),
            scope.user_config_root.as_deref(),
        ),
    )
}

/// The model of new sessions, and the lists fetched to choose it.
///
/// `--model` (`endpoint:id` or a bare id), `--endpoint` and the
/// realm config's `agent.model` are planned with [`plan_startup`]; the
/// endpoints' lists are fetched first when a bare `--model` id could belong
/// to several endpoints, or when the plan asks for an endpoint's first listed
/// model.
///
/// # Errors
///
/// [`TuiError::Endpoint`] when no endpoint is configured, the reference does
/// not resolve, or the endpoint to take the first model of lists none.
pub async fn plan_model(
    args: &Args,
    config: &Config,
    endpoints: &EndpointRegistry,
    lister: &ModelLister,
) -> Result<(ModelChoice, Option<ModelCache>), TuiError> {
    let request = StartupRequest {
        model: args.model.as_deref(),
        endpoint: args.endpoint.as_deref(),
        config_model: &config.agent.model,
    };
    let fetch = || async {
        let listable = endpoints.iter().filter(|e| e.has_key()).cloned().collect();
        ModelCache::from_results(fetch_lists_within(lister, listable, START_LIST_BOUND).await).0
    };
    let mut cache = None;
    if request.endpoint.is_none()
        && request
            .model
            .is_some_and(|model| needs_lookup(model, endpoints.as_slice()))
    {
        cache = Some(fetch().await);
    }
    let index = cache.as_ref().map(ModelCache::index).unwrap_or_default();
    let reference =
        match plan_startup(request, endpoints.as_slice(), &index).map_err(EndpointError::from)? {
            StartupPlan::Resolved(reference) => reference,
            StartupPlan::FirstListed(name) => {
                if cache.is_none() {
                    cache = Some(fetch().await);
                }
                let first = cache
                    .as_ref()
                    .and_then(|cache| cache.first(&name))
                    .ok_or_else(|| {
                        let why = cache
                            .as_ref()
                            .and_then(|cache| cache.get(&name))
                            .and_then(|list| list.as_ref().err().map(ToString::to_string))
                            .unwrap_or_else(|| "it lists no models".to_string());
                        TuiError::from(EndpointError::NothingListed {
                            endpoint: name.clone(),
                            why,
                        })
                    })?;
                EndpointRef::new(name, first.id.clone())
            }
        };
    check_ref(&reference, endpoints.as_slice()).map_err(EndpointError::from)?;
    Ok((choice_for(endpoints, &reference)?, cache))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::endpoints::{Endpoint, SecretString, WireDialect};
    use crate::models::{EndpointListing, ModelEntry, ModelSource};
    use clap::Parser;

    /// The engine's own `apply_patch` (in every dispatcher the factory
    /// builds, though the members' policy withholds it) refuses rkat-tui's
    /// state when the command line put it inside the workspace, and any
    /// `.rkat`; an ordinary source file is still written.
    #[tokio::test]
    async fn the_engines_file_tools_refuse_the_hosts_state_inside_the_workspace() {
        use meerkat_core::ToolCallView;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let at = |name: &str| root.join(name).to_str().unwrap().to_string();
        let (workspace, cfg) = (at(""), at("cfg"));
        let scope = resolve_scope(&args(&[
            "-w",
            &workspace,
            "--user-config-root",
            &workspace,
            "--config-dir",
            &cfg,
        ]))
        .unwrap();
        let realm_notes = scope
            .realm_root()
            .strip_prefix(&root)
            .unwrap()
            .join("notes.toml")
            .display()
            .to_string();
        let factory = protect_host_inputs(
            AgentFactory::new(root.join("store")).project_root(root.as_path()),
            &scope,
            None,
        );
        let dispatcher = factory
            .build_builtin_dispatcher(
                Arc::new(meerkat::MemoryTaskStore::new()),
                meerkat::BuiltinToolConfig::default(),
                Some(root.clone()),
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        for (target, refused) in [
            (realm_notes.as_str(), true),
            ("cfg/tui.toml", true),
            (".rkat/tui.toml", true),
            ("sub/.rkat/mcp.toml", true),
            ("src/x.rs", false),
        ] {
            let patch =
                format!("*** Begin Patch\n*** Add File: {target}\n+written\n*** End Patch\n");
            let call =
                serde_json::value::to_raw_value(&serde_json::json!({ "patch": patch })).unwrap();
            let outcome = dispatcher
                .dispatch(ToolCallView {
                    id: "call-1",
                    name: "apply_patch",
                    args: &call,
                })
                .await;
            assert_eq!(
                root.join(target).is_file(),
                !refused,
                "{target}: {outcome:?}"
            );
            if refused {
                assert!(
                    outcome.as_ref().map_or(true, |done| done.result.is_error),
                    "{target} is refused: {outcome:?}"
                );
            }
        }
    }

    fn args(extra: &[&str]) -> Args {
        let mut argv = vec!["rkat-tui"];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv).unwrap()
    }

    fn ep(name: &str, dialect: WireDialect, builtin: bool) -> Endpoint {
        let mut endpoint = if builtin {
            Endpoint::builtin(dialect, None, SecretString::new("k"))
        } else {
            Endpoint::configured(
                name,
                dialect,
                Some("http://127.0.0.1:4000".to_string()),
                SecretString::new("k"),
                "KEY",
                0,
                crate::endpoints::ApiStyle::default(),
            )
        };
        endpoint.name = name.to_string();
        endpoint
    }

    fn entry(id: &str) -> ModelEntry {
        ModelEntry {
            id: id.to_string(),
            display_name: None,
            source: ModelSource::Provider,
            context_window: Some(64_000),
            max_output_tokens: None,
            capabilities: Default::default(),
        }
    }

    /// Lists `litellm: [llama3:8b, gpt-5.5]`, `openai: [gpt-5.5]`.
    fn lister() -> ModelLister {
        Arc::new(|endpoints: Vec<Endpoint>| {
            Box::pin(async move {
                endpoints
                    .into_iter()
                    .map(|e| {
                        let models = match e.name.as_str() {
                            "litellm" => vec![entry("llama3:8b"), entry("gpt-5.5")],
                            "openai" => vec![entry("gpt-5.5")],
                            _ => Vec::new(),
                        };
                        (
                            e.name,
                            Ok(EndpointListing {
                                models,
                                prices: Vec::new(),
                            }),
                        )
                    })
                    .collect()
            })
        })
    }

    fn registry() -> EndpointRegistry {
        EndpointRegistry::from_endpoints(vec![
            ep("anthropic", WireDialect::Anthropic, true),
            ep("openai", WireDialect::OpenAi, true),
            ep("litellm", WireDialect::OpenAi, false),
        ])
    }

    async fn plan(extra: &[&str], config_model: &str) -> Result<ModelChoice, TuiError> {
        let mut config = Config::default();
        config.agent.model = config_model.to_string();
        plan_model(&args(extra), &config, &registry(), &lister())
            .await
            .map(|(choice, _)| choice)
    }

    #[tokio::test]
    async fn startup_model_planning() {
        let choice = plan(&["--model", "claude-sonnet-4-6"], "").await.unwrap();
        assert_eq!(choice.endpoint.as_str(), "anthropic");
        assert_eq!(choice.provider, Provider::Anthropic);
        assert!(choice.auth_binding.is_none());
        // A bare id only one endpoint lists resolves by lookup.
        let choice = plan(&["--model", "llama3:8b"], "").await.unwrap();
        assert_eq!(
            (choice.endpoint.as_str(), choice.model.as_str()),
            ("litellm", "llama3:8b")
        );
        let binding = choice.auth_binding.unwrap();
        assert_eq!(binding.realm.as_str(), crate::endpoints::ENDPOINT_REALM);
        assert_eq!(binding.binding.as_str(), "litellm");
        // An OpenAI-dialect proxy runs the model as its alias.
        assert_eq!(choice.engine_model, "litellm:llama3:8b");
        assert_eq!(choice.engine_provider, Provider::SelfHosted);
        assert_eq!(choice.self_hosted_server.as_deref(), Some("litellm"));
        // Listed by both: the built-in of its dialect wins.
        let choice = plan(&["--model", "gpt-5.5"], "").await.unwrap();
        assert_eq!(choice.endpoint.as_str(), "openai");
        // Explicit endpoint.
        let choice = plan(&["--model", "litellm:gpt-5.5"], "").await.unwrap();
        assert_eq!(choice.endpoint.as_str(), "litellm");
        assert_eq!(choice.provider, Provider::OpenAI);
        // `--endpoint` with a bare id.
        let choice = plan(&["--endpoint", "litellm", "--model", "x"], "")
            .await
            .unwrap();
        assert_eq!(choice.reference().to_string(), "litellm:x");
        // `--endpoint` alone on a configured endpoint: its first listed model.
        let choice = plan(&["--endpoint", "litellm"], "").await.unwrap();
        assert_eq!(choice.reference().to_string(), "litellm:llama3:8b");
        // The config model.
        let choice = plan(&[], "gpt-5.5").await.unwrap();
        assert_eq!(choice.reference().to_string(), "openai:gpt-5.5");
        let err = plan(&["--endpoint", "nope"], "").await.unwrap_err();
        assert!(err.to_string().contains("unknown endpoint `nope`"), "{err}");
    }

    /// With `endpoints.<name>.models`, the endpoint's first listed model is
    /// the list's first (not the fetch's), and a model the list does not
    /// allow stops the plan, the fetched list naming it or not.
    #[tokio::test]
    async fn the_start_up_plan_takes_the_allowed_models() {
        let registry = EndpointRegistry::from_endpoints(vec![
            ep("litellm", WireDialect::OpenAi, false)
                .with_models(Some(vec!["gpt-5.5".into(), "model-a".into()])),
        ]);
        let plan = |extra: &'static [&'static str]| {
            let registry = registry.clone();
            async move {
                plan_model(&args(extra), &Config::default(), &registry, &lister())
                    .await
                    .map(|(choice, _)| choice.reference().to_string())
            }
        };
        assert_eq!(
            plan(&["--endpoint", "litellm"]).await.unwrap(),
            "litellm:gpt-5.5"
        );
        assert_eq!(
            plan(&["--model", "model-a"]).await.unwrap(),
            "litellm:model-a"
        );
        for refused in [
            &["--model", "litellm:llama3:8b"][..],
            &["--model", "llama3:8b"],
        ] {
            let err = plan(refused).await.unwrap_err().to_string();
            assert!(
                err.contains("endpoints.litellm.models allows only gpt-5.5, model-a"),
                "{err}"
            );
        }
    }

    #[test]
    fn tui_toml_confinement_grants_reach_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let ws = root.join("ws");
        let cfg = root.join("cfg");
        let (global_dir, overlay_dir, flag_dir) =
            (root.join("global"), root.join("overlay"), root.join("flag"));
        for d in [&ws, &cfg, &global_dir, &overlay_dir, &flag_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            cfg.join("tui.toml"),
            format!(
                "[confinement]\nextra_read = [{:?}]\nextra_write = [{:?}]\n",
                global_dir.to_str().unwrap(),
                flag_dir.to_str().unwrap()
            ),
        )
        .unwrap();
        let set = format!(
            "confinement.extra_read=[{:?}]",
            overlay_dir.to_str().unwrap()
        );
        let args = args(&[
            "-w",
            ws.to_str().unwrap(),
            "--config-dir",
            cfg.to_str().unwrap(),
            "--set",
            &set,
            "--confinement-read",
            flag_dir.to_str().unwrap(),
        ]);
        let scope = resolve_scope(&args).unwrap();
        let (layered, _) = approval::load_layers(&scope, &args).unwrap();
        let extra = extra_grants(&args, &layered);
        assert_eq!(extra.read, vec![flag_dir.clone()]);
        assert_eq!(
            extra.file.extra_read,
            vec![global_dir.clone(), overlay_dir.clone()]
        );
        assert_eq!(extra.file.extra_write, vec![flag_dir.clone()]);
        // The flag wins over the file's write grant of the same directory.
        let confinement::Grants { write, read, .. } =
            confinement::grants_with(&ws, &HostPaths::default(), &extra).unwrap();
        assert!(
            read.contains(&flag_dir) && !write.contains(&flag_dir),
            "{write:?}"
        );
        assert!(
            read.contains(&global_dir) && read.contains(&overlay_dir),
            "{read:?}"
        );
        let requirement = confinement::lower_with(
            args.effective_confinement(),
            scope.project_root.as_path(),
            &HostPaths::default(),
            &extra,
        )
        .unwrap()
        .unwrap();
        let shown = format!("{requirement:?}");
        assert!(shown.contains(global_dir.to_str().unwrap()), "{shown}");
    }

    #[test]
    fn each_confinement_mode_reaches_the_factory_shell() {
        let dir = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(dir.path()).unwrap();
        let ws_arg = ws.to_str().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let cfg_arg = cfg.path().to_str().unwrap();
        for mode in ["workspace", "strict", "off"] {
            let args = args(&["-w", ws_arg, "--config-dir", cfg_arg, "--confinement", mode]);
            let scope = resolve_scope(&args).unwrap();
            let shell = match confinement::lower(
                args.effective_confinement(),
                scope.project_root.as_path(),
                &HostPaths::default(),
            )
            .unwrap()
            {
                Some(requirement) => ShellConfinement::Required { requirement },
                None => ShellConfinement::TrustedHost,
            };
            let factory = build_factory(
                &scope,
                ws.join("store"),
                FactoryToggles {
                    token_store: None,
                    memory: false,
                },
                &shell,
                Arc::new(project_trust::ProjectInputs::new(
                    &scope,
                    Arc::new(parking_lot::Mutex::new(approval::trust_record(&scope))),
                    false,
                )),
            );
            assert_eq!(factory.shell_confinement(), &shell, "{mode}");
            assert_eq!(
                mode == "off",
                shell == ShellConfinement::TrustedHost,
                "{mode}"
            );
        }
    }
}
