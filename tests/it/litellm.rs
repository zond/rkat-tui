//! A LiteLLM-shaped OpenAI-dialect endpoint on the engine's own clients:
//! the daemon reaches a configured OpenAI-dialect endpoint as one of the
//! engine's `self_hosted` servers, each of its models as the alias
//! `<endpoint>:<model>` whose facts all come from the endpoint
//! (`/v1/models` and `/model/info`). Every test here runs the real HTTP
//! clients against a fake endpoint in the test process
//! (`common/fake_openai.rs`); none uses a provider key, the user's token
//! store or the network. The key is read from `CARGO_MANIFEST_DIR`, which
//! Cargo sets for every test process and the confined shell's environment
//! never carries.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::fake;
use crate::rig;

use std::sync::Arc;
use std::time::Duration;

use common::{ScriptedLlmClient, Step, Workspace};
use fake::{FakeEndpoint, FakeModel, Reply};
use meerkat_core::{ConfigStore, Provider};
use rig::{Attached, Setup, stored_session};
use rkat_tui::bootstrap;
use rkat_tui::endpoints::{ENDPOINT_REALM, Endpoint};
use rkat_tui::models::ModelLister;
use rkat_tui::pricing::PriceSource;
use rkat_tui::ui::{Effect, Msg, StatusUpdate};
use serde_json::json;

/// The catalogued Claude id the endpoint serves (the catalog gives it
/// another window and Anthropic's request shaping).
const CLAUDE: &str = "claude-opus-5-5";
/// A model only the endpoint knows.
const LOCAL: &str = "local-coder";
/// The variable the endpoint's key is read from.
const KEY_ENV: &str = "CARGO_MANIFEST_DIR";

fn key() -> String {
    std::env::var(KEY_ENV).expect("Cargo sets it for tests")
}

fn models() -> Vec<FakeModel> {
    vec![
        FakeModel {
            id: CLAUDE,
            max_input_tokens: 50_000,
            max_output_tokens: 4_096,
            input_cost: 3e-6,
            output_cost: 15e-6,
            supports_reasoning: true,
        },
        FakeModel {
            id: LOCAL,
            // Room for the agent's tool definitions (the schedule tools
            // alone are about 9k tokens), or the first turn compacts.
            max_input_tokens: 64_000,
            max_output_tokens: 2_048,
            input_cost: 1e-6,
            output_cost: 2e-6,
            supports_reasoning: false,
        },
    ]
}

/// Lists only the configured endpoints, over HTTP (a built-in endpoint a
/// developer's environment may have a key for is never asked).
fn configured_lister() -> ModelLister {
    Arc::new(|endpoints: Vec<Endpoint>| {
        Box::pin(async move {
            let configured: Vec<Endpoint> =
                endpoints.into_iter().filter(|e| !e.is_builtin()).collect();
            rkat_tui::models::list_all_endpoints(&configured, Duration::from_secs(10)).await
        })
    })
}

/// A daemon on the engine's own clients with the endpoint `litellm` at
/// `fake`, started on `litellm:<model>`.
fn setup(fake: &FakeEndpoint, model: &str, extra: &[&str]) -> Setup {
    let mut args: Vec<String> = [
        "--set",
        "endpoints.litellm.dialect=openai",
        "--set",
        &format!("endpoints.litellm.base_url={}", fake.base_url),
        "--set",
        &format!("endpoints.litellm.api_key_env={KEY_ENV}"),
        "--model",
        &format!("litellm:{model}"),
    ]
    .map(|arg| arg.to_string())
    .to_vec();
    args.extend(extra.iter().map(ToString::to_string));
    Setup {
        args,
        lister: Some(configured_lister()),
        engine_clients: true,
        ..Setup::default()
    }
}

fn is_model(msg: &Msg, endpoint: &str, model: &str) -> bool {
    matches!(msg, Msg::Status(StatusUpdate::Model { endpoint: shown, model: m }) if shown == endpoint && m == model)
}

/// The realm's config document as another surface reads it.
async fn document(ws: &Workspace) -> (meerkat_core::Config, String) {
    let path = bootstrap::resolve_scope(&common::args_with(&ws.root, &[]))
        .unwrap()
        .realm_root()
        .join("config.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (meerkat_core::Config::default(), String::new());
    };
    let config = meerkat_core::FileConfigStore::new(path, meerkat_models::canonical())
        .get()
        .await
        .unwrap();
    (config, text)
}

/// Whether `value` holds the key `name` anywhere.
fn has_key(value: &serde_json::Value, name: &str) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.contains_key(name) || map.values().any(|v| has_key(v, name))
        }
        serde_json::Value::Array(items) => items.iter().any(|v| has_key(v, name)),
        _ => false,
    }
}

/// A LiteLLM endpoint serving the catalogued `claude-opus-5-5` runs it on
/// the endpoint's facts, not the catalog's. The request names the model as
/// the endpoint does and carries the endpoint's key, no Anthropic beta
/// header and no thinking field; the gauge and the agent's threshold
/// follow the endpoint's 50k window; the cost uses the endpoint's prices;
/// the realm document holds the alias and no `[models."claude-opus-5-5"]`,
/// and names the key's variable, never the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_litellm_endpoint_runs_a_catalogued_claude_id_on_its_own_facts() {
    let fake = FakeEndpoint::start(models(), vec![Reply::Text("hello from the proxy")]).await;
    let ws = Workspace::new();
    let setup = setup(&fake, CLAUDE, &["--set", "auto.compact=auto"]);
    let policy = bootstrap::read_layers(&setup.command_line(&ws.root))
        .unwrap()
        .layered
        .settings
        .compaction_policy(None);
    let catalog = rkat_tui::endpoints::registry_context_window(
        &meerkat_core::Config::default(),
        Provider::Anthropic,
        CLAUDE,
    )
    .expect("a catalogued window");
    assert_ne!(catalog, 50_000);
    let llm = ScriptedLlmClient::new(Vec::new());
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    rig.saw(|m| is_model(m, "litellm", CLAUDE)).await;
    rig.saw(|m| matches!(m, Msg::Status(StatusUpdate::ContextWindow(Some(50_000)))))
        .await;
    assert_eq!(
        rig.daemon.compact_threshold,
        policy.trigger(Some(50_000)).threshold_override()
    );

    rig.send(Effect::StartTurn("hi".into()));
    let outcome = rig.turn_finished().await;
    assert_eq!(outcome.unwrap().text, "hello from the proxy");
    assert!(llm.recorded().is_empty(), "the engine's own client ran");
    let turns = fake.turns();
    assert_eq!(turns.len(), 1);
    let request = &turns[0];
    assert_eq!(request.path, "/v1/responses");
    assert_eq!(request.body["model"], CLAUDE);
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {}", key()).as_str())
    );
    assert!(request.header("anthropic-beta").is_none(), "{request:?}");
    assert!(!has_key(&request.body, "thinking"), "{}", request.body);

    // The endpoint's prices.
    let has_prices =
        |m: &Msg| matches!(m, Msg::Status(StatusUpdate::Prices(p)) if p.lookup(CLAUDE).is_some());
    rig.saw(has_prices).await;
    let prices = rig
        .seen
        .iter()
        .rev()
        .find_map(|m| match m {
            Msg::Status(StatusUpdate::Prices(p)) if has_prices(m) => Some(Arc::clone(p)),
            _ => None,
        })
        .unwrap();
    let (price, source) = prices.lookup(CLAUDE).unwrap();
    assert_eq!(source, PriceSource::Endpoint);
    assert!((price.input - 3.0).abs() < 1e-9);
    // The turn's usage is accounted to the alias, which the client
    // prices as the endpoint's model, as the cost readout does.
    let usage = rig
        .seen
        .iter()
        .find_map(|m| match m {
            Msg::Agent(env) => match &env.payload {
                meerkat_core::AgentEvent::TurnCompleted {
                    usage: Some(usage), ..
                } => Some(usage.clone()),
                _ => None,
            },
            _ => None,
        })
        .expect("the turn's usage");
    let accounted = usage.accounting().model.clone();
    assert_eq!(accounted, format!("litellm:{CLAUDE}"));
    let mut cost = rkat_tui::ui::SessionCost::default();
    cost.record(&accounted, &usage);
    let (usd, _) = cost.cost_usd(&prices);
    assert!(
        (usd - (1_000.0 * 3e-6 + 100.0 * 15e-6)).abs() < 1e-9,
        "{usd}"
    );

    let id = rig.current_session().await;
    rig.quit().await;
    let (config, text) = document(&ws).await;
    assert!(!config.models.custom.contains_key(CLAUDE), "{text}");
    let alias = &config.self_hosted.models[&format!("litellm:{CLAUDE}")];
    assert_eq!(alias.remote_model, CLAUDE);
    assert_eq!(alias.context_window, Some(50_000));
    assert_eq!(alias.max_output_tokens, Some(4_096));
    assert!(alias.supports_reasoning);
    // Every model the endpoint lists has its alias.
    assert!(
        config
            .self_hosted
            .models
            .contains_key(&format!("litellm:{LOCAL}"))
    );
    assert_eq!(
        config.self_hosted.servers["litellm"].base_url,
        fake.base_url
    );
    assert!(text.contains(KEY_ENV), "{text}");
    assert!(!text.contains(&key()), "the document never holds the key");
    let meta = stored_session(&ws.root, &id)
        .await
        .session_metadata()
        .unwrap();
    assert_eq!(meta.model, format!("litellm:{CLAUDE}"));
    let binding = meta.auth_binding.expect("the endpoint's binding");
    assert_eq!(binding.realm.as_str(), ENDPOINT_REALM);
    assert_eq!(binding.binding.as_str(), "litellm");
}

/// The negative case: the same id on the built-in `anthropic` endpoint
/// keeps the catalog's row (its window, the Anthropic provider, no
/// binding, no alias).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_built_in_endpoint_keeps_the_catalog_row() {
    let ws = Workspace::new();
    let catalog = rkat_tui::endpoints::registry_context_window(
        &meerkat_core::Config::default(),
        Provider::Anthropic,
        CLAUDE,
    )
    .unwrap();
    let llm = ScriptedLlmClient::new(vec![Step::Text("ok")]);
    let setup = Setup::args(&["--model", &format!("anthropic:{CLAUDE}")]);
    let mut rig = Attached::start_with(&ws.root, &llm, setup).await;
    rig.saw(|m| is_model(m, "anthropic", CLAUDE)).await;
    rig.saw(|m| matches!(m, Msg::Status(StatusUpdate::ContextWindow(Some(w))) if *w == catalog))
        .await;
    rig.send(Effect::StartTurn("hi".into()));
    let _ = rig.turn_finished().await;
    assert_eq!(llm.recorded()[0].model, CLAUDE);
    let id = rig.current_session().await;
    rig.quit().await;
    let meta = stored_session(&ws.root, &id)
        .await
        .session_metadata()
        .unwrap();
    assert_eq!(meta.model, CLAUDE);
    assert_eq!(meta.provider, Provider::Anthropic);
    assert!(meta.auth_binding.is_none());
    let (config, _) = document(&ws).await;
    assert!(config.self_hosted.models.is_empty());
    assert!(!config.models.custom.contains_key(CLAUDE));
}

/// The live member switches from an alias to a built-in
/// provider's model and back (the built-in `openai` endpoint's realm
/// binding points at the same fake), and a restarted daemon resumes the
/// alias and runs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_live_member_switches_between_an_alias_and_a_built_in_model() {
    let fake = FakeEndpoint::start(models(), Vec::new()).await;
    let ws = Workspace::new();
    let scope = bootstrap::resolve_scope(&common::args_with(&ws.root, &[])).unwrap();
    std::fs::create_dir_all(scope.realm_root()).unwrap();
    // A binding for the built-in `openai` endpoint at the root of every
    // realm chain (the hot swap resolves a built-in provider's default
    // there; no provider key is in the environment).
    let realm = "global";
    std::fs::write(
        scope.realm_root().join("config.toml"),
        format!(
            r#"[realm.{realm}.backend.fake-openai]
provider = "openai"
backend_kind = "openai_api"
base_url = "{base}"

[realm.{realm}.auth.fake-openai]
provider = "openai"
auth_method = "api_key"
source = {{ kind = "env", env = "{KEY_ENV}" }}

[realm.{realm}.binding.fake-openai]
backend_profile = "fake-openai"
auth_profile = "fake-openai"
provider_default = true
"#,
            base = fake.base_url
        ),
    )
    .unwrap();
    let llm = ScriptedLlmClient::new(Vec::new());
    let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, LOCAL, &[])).await;
    rig.saw(|m| is_model(m, "litellm", LOCAL)).await;
    rig.send(Effect::StartTurn("one".into()));
    rig.turn_finished().await.unwrap();

    rig.send(Effect::SetModel("openai:gpt-5.5".into()));
    rig.wait_for(|m| is_model(m, "openai", "gpt-5.5")).await;
    rig.send(Effect::StartTurn("two".into()));
    rig.turn_finished().await.unwrap();

    rig.send(Effect::SetModel(format!("litellm:{CLAUDE}")));
    rig.wait_for(|m| is_model(m, "litellm", CLAUDE)).await;
    rig.send(Effect::StartTurn("three".into()));
    rig.turn_finished().await.unwrap();

    let models: Vec<String> = fake
        .turns()
        .iter()
        .map(|t| t.body["model"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(models, [LOCAL, "gpt-5.5", CLAUDE]);
    let id = rig.current_session().await;
    let meta = stored_session(&ws.root, &id)
        .await
        .session_metadata()
        .unwrap();
    assert_eq!(meta.model, format!("litellm:{CLAUDE}"));
    assert_eq!(meta.provider, Provider::SelfHosted);
    rig.quit().await;

    // A restarted daemon resumes the conversation on the alias.
    let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, LOCAL, &[])).await;
    assert_eq!(rig.current_session().await, id);
    rig.saw(|m| is_model(m, "litellm", CLAUDE)).await;
    rig.send(Effect::StartTurn("four".into()));
    rig.turn_finished().await.unwrap();
    let last = fake.turns().pop().unwrap();
    assert_eq!(last.body["model"], CLAUDE);
    rig.quit().await;
}

/// The text of the first user message of a model call's `body` (chat
/// completions' `messages` or the responses API's `input`): a helper's is
/// its task.
fn first_user_text(body: &serde_json::Value) -> String {
    ["messages", "input"]
        .iter()
        .filter_map(|key| body[*key].as_array())
        .flatten()
        .find(|item| item["role"] == "user")
        .map(|item| item["content"].to_string())
        .unwrap_or_default()
}

/// How many tool results a model call's `body` carries.
fn tool_results(body: &serde_json::Value) -> usize {
    ["messages", "input"]
        .iter()
        .filter_map(|key| body[*key].as_array())
        .flatten()
        .filter(|item| item["role"] == "tool" || item["type"] == "function_call_output")
        .count()
}

/// Whether the last item of a model call's `body` is a tool result.
fn after_a_tool(body: &serde_json::Value) -> bool {
    ["messages", "input"]
        .iter()
        .filter_map(|key| body[*key].as_array())
        .filter_map(|items| items.last())
        .any(|item| item["role"] == "tool" || item["type"] == "function_call_output")
}

/// The endpoint's answers when the agent starts a helper with `call` (a
/// tool call) and the helper's task is `task`: the helper answers
/// `helper`; the agent answers "done" to the note that its helper
/// finished or went idle and to a call that failed, and "waiting" after a
/// call that started one.
fn starting(call: Reply, task: &'static str, helper: &'static str) -> Vec<Reply> {
    ordered(vec![call], task, helper, None)
}

/// Which of the two model calls racing after the agent's call that
/// started the helper is answered first ([`ordered`]).
enum First {
    /// The agent's call after the tool result: the helper's answer waits
    /// for the gate.
    Agent(Arc<tokio::sync::Notify>),
    /// The helper's: the agent's call after the tool result waits for the
    /// gate.
    Helper(Arc<tokio::sync::Notify>),
}

/// [`starting`] with the agent's tool `calls` in order (the last one
/// starts the helper; each further one answers the previous one's
/// result), the race after the last ordered by `first` (`None`: as it
/// happens).
fn ordered(
    calls: Vec<Reply>,
    task: &'static str,
    helper: &'static str,
    first: Option<First>,
) -> Vec<Reply> {
    let gated = move |gate: &Arc<tokio::sync::Notify>, reply: Reply| {
        Reply::Gated(Arc::clone(gate), Box::new(reply))
    };
    vec![Reply::Dynamic(Arc::new(move |body: &serde_json::Value| {
        if first_user_text(body).contains(task) {
            return match &first {
                Some(First::Agent(gate)) => gated(gate, Reply::Text(helper)),
                _ => Reply::Text(helper),
            };
        }
        let text = body.to_string();
        if text.contains("finished its task") || text.contains("went idle") {
            return Reply::Text("done");
        }
        let results = tool_results(body);
        if after_a_tool(body) && results < calls.len() {
            return calls[results].clone();
        }
        if after_a_tool(body) {
            return if text.contains("was not started") || text.contains("\"error\"") {
                Reply::Text("done")
            } else if let Some(First::Helper(gate)) = &first {
                gated(gate, Reply::Text("waiting"))
            } else {
                Reply::Text("waiting")
            };
        }
        calls[results.min(calls.len() - 1)].clone()
    }))]
}

/// Wait until the agent read the note `note` (its model call carried it)
/// and is idle again.
async fn until_told(rig: &Attached, fake: &FakeEndpoint, note: &str) {
    common::until(|| {
        fake.turns()
            .iter()
            .any(|turn| turn.body.to_string().contains(note))
    })
    .await;
    rig.daemon.idle(&rig.daemon.agent).await;
}

/// An `assign` helper of an agent on an alias inherits it,
/// through the owner's endpoint: its request names the endpoint's model and
/// carries the endpoint's key, as every request of its agent does. The
/// agent's model call after its `assign` call and the helper's race; in
/// either order the helper's note reaches the agent once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_inherits_the_alias_through_the_owner_s_endpoint() {
    for helper_first in [false, true] {
        a_helper_inherits_the_alias_with(helper_first).await;
    }
}

/// [`a_helper_inherits_the_alias_through_the_owner_s_endpoint`] with the
/// helper's model call answered first or last.
async fn a_helper_inherits_the_alias_with(helper_first: bool) {
    const NOTE: &str = "hi from the helper";
    let assign = Reply::Tool {
        name: "assign",
        args: json!({"name": "scout", "task": "say hi"}),
    };
    let gate = Arc::new(tokio::sync::Notify::new());
    let first = if helper_first {
        First::Helper(Arc::clone(&gate))
    } else {
        First::Agent(Arc::clone(&gate))
    };
    let fake =
        FakeEndpoint::start(models(), ordered(vec![assign], "say hi", NOTE, Some(first))).await;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(Vec::new());
    let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, CLAUDE, &[])).await;
    rig.send(Effect::StartTurn("start one".into()));
    if helper_first {
        // The agent's call after the tool result waits until the helper
        // answered and its note is in the agent's runtime (the run's
        // input and the note), or the call already carries the note.
        let session = rig.current_session().await;
        let local = rig.daemon.local();
        common::until_async(async || {
            fake.turns().iter().any(|turn| {
                !first_user_text(&turn.body).contains("say hi")
                    && turn.body.to_string().contains(NOTE)
            }) || local.core().conversations.gate().held(&session).await >= 2
        })
        .await;
        gate.notify_one();
        // The turn ends with the agent's answer to the note.
        assert_eq!(rig.turn_finished().await.unwrap().text, "done");
    } else {
        assert_eq!(rig.turn_finished().await.unwrap().text, "waiting");
        gate.notify_one();
    }
    until_told(&rig, &fake, NOTE).await;
    let turns = fake.turns();
    // The agent's call, the helper's, the agent's after the call, and the
    // one that read the note (the note folded into the call after the tool
    // result: one fewer).
    assert!(
        turns.len() == 4 || helper_first && turns.len() == 3,
        "{turns:#?}"
    );
    // The note reached the agent once: one user-side item of its history
    // carries it.
    let last = turns
        .iter()
        .rev()
        .find(|turn| !first_user_text(&turn.body).contains("say hi"))
        .unwrap();
    let carried = ["messages", "input"]
        .iter()
        .filter_map(|key| last.body[*key].as_array())
        .flatten()
        .filter(|item| item.to_string().contains(NOTE) && item["role"] != "assistant")
        .count();
    assert_eq!(carried, 1, "{:#}", last.body);
    assert!(
        turns
            .iter()
            .any(|turn| first_user_text(&turn.body).contains("say hi")),
        "{turns:#?}"
    );
    for turn in &turns {
        assert_eq!(turn.body["model"], CLAUDE);
        assert_eq!(
            turn.header("authorization"),
            Some(format!("Bearer {}", key()).as_str())
        );
    }
    rig.quit().await;
}

/// The bug from real use: a helper of an agent on a self-hosted endpoint
/// that names its model through an inline profile (not an override) runs
/// on the endpoint's alias of it. Before the fix the profile kept the
/// plain catalog name, the engine took it for the model's public provider,
/// and the build was refused against the self-hosted binding
/// (`LlmIdentityUnresolvable … expected provider …`). The helper is a
/// `mob_spawn_member`'s into a mob the agent made (the inline profile is
/// its `tooling`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_naming_its_model_in_an_inline_profile_runs_on_the_alias() {
    let reply = Reply::Dynamic(Arc::new(|body: &serde_json::Value| {
        if first_user_text(body).contains("say hi") {
            return Reply::Text("hi from the helper");
        }
        if body.to_string().contains("went idle") {
            return Reply::Text("done");
        }
        match tool_results(body) {
            0 => Reply::Tool {
                name: "mob_create",
                args: json!({"definition": {"id": "team", "profiles": {"worker": {
                    "model": "claude-sonnet-4-6",
                    "provider": "anthropic",
                    "tools": {"builtins": true, "comms": true},
                }}}}),
            },
            1 => Reply::Tool {
                name: "mob_spawn_member",
                args: json!({
                    "mob_id": "team",
                    "profile": "worker",
                    "member_id": "scout",
                    "initial_message": "say hi",
                    "tooling": {"mode": "profile", "source": {"type": "inline", "model": CLAUDE, "tools": {"builtins": true, "comms": true}}},
                }),
            },
            _ => Reply::Text("waiting"),
        }
    }));
    let fake = FakeEndpoint::start(models(), vec![reply]).await;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(Vec::new());
    let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, LOCAL, &[])).await;
    rig.daemon
        .reveal(&rig.daemon.session, &["mob_create", "mob_spawn_member"])
        .await;
    rig.send(Effect::StartTurn("start one".into()));
    rig.turn_finished().await.unwrap();
    until_told(&rig, &fake, "went idle").await;
    let seen: Vec<(String, String)> = fake
        .turns()
        .iter()
        .map(|turn| {
            (
                turn.body["model"].to_string(),
                first_user_text(&turn.body).chars().take(200).collect(),
            )
        })
        .collect();
    for (model, user) in &seen {
        let helper = user.contains("say hi");
        assert_eq!(
            model,
            &format!("\"{}\"", if helper { CLAUDE } else { LOCAL }),
            "{seen:#?}"
        );
    }
    rig.quit().await;
}

/// A helper an agent on a self-hosted endpoint starts with `assign`
/// naming another model the endpoint lists runs on that model there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_assigned_helper_naming_its_model_runs_on_the_alias() {
    let assign = Reply::Tool {
        name: "assign",
        args: json!({"name": "scout", "task": "say hi", "model": CLAUDE}),
    };
    let fake =
        FakeEndpoint::start(models(), starting(assign, "say hi", "hi from the helper")).await;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(Vec::new());
    let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, LOCAL, &[])).await;
    rig.send(Effect::StartTurn("start one".into()));
    rig.turn_finished().await.unwrap();
    until_told(&rig, &fake, "hi from the helper").await;
    let turns = fake.turns();
    assert!(
        turns
            .iter()
            .any(|turn| first_user_text(&turn.body).contains("say hi")),
        "{turns:#?}"
    );
    for turn in &turns {
        let helper = first_user_text(&turn.body).contains("say hi");
        assert_eq!(
            turn.body["model"],
            if helper { CLAUDE } else { LOCAL },
            "{turns:#?}"
        );
    }
    rig.quit().await;
}

/// A member of a mob the agent created, seated by its profile's name with
/// no model, runs on the agent's alias through the endpoint, although the
/// profile names another model and the provider of its public API: the
/// customizer gives it the profile with the model, provider and server
/// replaced by the owner's. The agent's model call after its spawn and
/// the member's first race, and the member going idle is a note to the
/// agent (a model call of its own, or folded into the call after the
/// spawn); both orders are run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_of_a_profile_naming_another_provider_runs_on_the_alias() {
    for member_first in [false, true] {
        a_member_of_a_profile_runs_on_the_alias_with(member_first).await;
    }
}

/// [`a_member_of_a_profile_naming_another_provider_runs_on_the_alias`]
/// with the member's model call answered first or last.
async fn a_member_of_a_profile_runs_on_the_alias_with(member_first: bool) {
    const NOTE: &str = "hi from w1";
    let calls = vec![
        Reply::Tool {
            name: "mob_create",
            args: json!({"definition": {"id": "team", "profiles": {"worker": {
                "model": "claude-sonnet-4-6",
                "provider": "anthropic",
                "tools": {"builtins": true, "comms": true},
            }}}}),
        },
        Reply::Tool {
            name: "mob_spawn_member",
            args: json!({"mob_id": "team", "profile": "worker", "member_id": "w1", "initial_message": "say hi"}),
        },
    ];
    let gate = Arc::new(tokio::sync::Notify::new());
    let first = if member_first {
        First::Helper(Arc::clone(&gate))
    } else {
        First::Agent(Arc::clone(&gate))
    };
    let fake = FakeEndpoint::start(models(), ordered(calls, "say hi", NOTE, Some(first))).await;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(Vec::new());
    let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, LOCAL, &[])).await;
    rig.daemon
        .reveal(&rig.daemon.session, &["mob_create", "mob_spawn_member"])
        .await;
    rig.send(Effect::StartTurn("seat one".into()));
    if member_first {
        // The agent's call after the spawn waits until the member went
        // idle and the note is in the agent's runtime (the run's input and
        // the note), or the call already carries the note.
        let session = rig.current_session().await;
        let local = rig.daemon.local();
        common::until_async(async || {
            fake.turns().iter().any(|turn| {
                !first_user_text(&turn.body).contains("say hi")
                    && turn.body.to_string().contains(NOTE)
            }) || local.core().conversations.gate().held(&session).await >= 2
        })
        .await;
        gate.notify_one();
        // The turn ends with the agent's answer to the note.
        assert_eq!(rig.turn_finished().await.unwrap().text, "done");
    } else {
        assert_eq!(rig.turn_finished().await.unwrap().text, "waiting");
        gate.notify_one();
    }
    until_told(&rig, &fake, NOTE).await;
    let turns = fake.turns();
    // The agent's three calls (create, spawn, after the spawn), the
    // member's, and the agent's that read the note (folded into the call
    // after the spawn: one fewer).
    assert!(
        turns.len() == 5 || member_first && turns.len() == 4,
        "{turns:#?}"
    );
    // The agent's call after the spawn holds its result.
    let spawned = turns
        .iter()
        .find(|turn| tool_results(&turn.body) == 2)
        .map(|turn| turn.body.to_string())
        .unwrap_or_default();
    assert!(
        spawned.contains("\"agent_identity\\\":\\\"w1\\\"")
            && !spawned.contains("Tool execution failed"),
        "{spawned}"
    );
    assert!(
        turns
            .iter()
            .any(|turn| first_user_text(&turn.body).contains("say hi")),
        "{turns:#?}"
    );
    for turn in &turns {
        assert_eq!(turn.body["model"], LOCAL, "{turns:#?}");
        assert_eq!(
            turn.header("authorization"),
            Some(format!("Bearer {}", key()).as_str())
        );
    }
    rig.quit().await;
}

/// A helper on a model the self-hosted endpoint was not started with (it
/// does not list it, so it has no alias): the spawn is refused with what
/// the agent can do, naming the models the endpoint has, not only an
/// engine-internal error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_on_a_model_the_endpoint_does_not_list_is_refused_with_its_models() {
    let fake = FakeEndpoint::start(
        models(),
        vec![
            Reply::Tool {
                name: "assign",
                args: json!({"name": "scout", "task": "say hi", "model": "unlisted-model"}),
            },
            Reply::Text("done"),
        ],
    )
    .await;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(Vec::new());
    let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, LOCAL, &[])).await;
    rig.send(Effect::StartTurn("start one".into()));
    let outcome = rig.turn_finished().await;
    assert_eq!(outcome.unwrap().text, "done");
    let turns = fake.turns();
    assert_eq!(turns.len(), 2, "no helper call: {turns:#?}");
    let result = turns[1].body.to_string();
    assert!(
        result.contains("unlisted-model")
            && result.contains(CLAUDE)
            && result.contains(LOCAL)
            && result.contains("/model"),
        "{result}"
    );
    rig.quit().await;
}

/// What one streamed model call of `client` yields: the text, the
/// reasoning, the tool calls (name, arguments).
async fn stream_once(
    client: &Arc<dyn meerkat::LlmClient>,
    model: &str,
) -> (String, String, Vec<(String, serde_json::Value)>) {
    use futures::StreamExt;
    let mut request = meerkat::LlmRequest::new(
        model,
        vec![meerkat_core::Message::User(
            meerkat_core::UserMessage::text("hi"),
        )],
    );
    request.tools = vec![Arc::new(meerkat_core::ToolDef::new(
        "read_file",
        "Read a file",
        json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
    ))];
    let mut stream = client.stream(&request);
    let (mut text, mut reasoning, mut tools) = (String::new(), String::new(), Vec::new());
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            meerkat::LlmEvent::TextDelta { delta, .. } => text.push_str(&delta),
            meerkat::LlmEvent::ReasoningDelta { delta } => reasoning.push_str(&delta),
            meerkat::LlmEvent::ToolCallComplete { name, args, .. } => {
                tools.push((name, serde_json::to_value(&args).unwrap()));
            }
            _ => {}
        }
    }
    (text, reasoning, tools)
}

/// At the engine's client: the realm document rkat-tui
/// projects for a self-hosted endpoint builds the OpenAI-compatible client
/// with the key from the auth binding's environment variable (which the
/// confined shell's environment never carries), in either of the engine's
/// API styles, chosen by the endpoint's `api_style` setting on the same
/// configured base URL (the server's root, without `/v1`); the Responses
/// API (the default, what its OpenAI dialect always spoke) and Chat
/// Completions both stream text, reasoning and tool calls, and name the
/// endpoint's model on the wire.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_api_styles_stream_text_reasoning_and_tool_calls() {
    use rkat_tui::endpoints::{
        ApiStyle, EndpointProjection, SecretString, WireDialect, alias_entry,
    };
    assert!(
        !rkat_tui::bootstrap::confinement::confined_environment(std::env::vars_os())
            .contains_key(KEY_ENV),
        "the confined shell never gets the key's variable"
    );
    for (style, path) in [
        (ApiStyle::Responses, "/v1/responses"),
        (ApiStyle::ChatCompletions, "/v1/chat/completions"),
    ] {
        let fake = FakeEndpoint::start(
            models(),
            vec![
                Reply::Reasoning("thinking it over", "the answer"),
                Reply::Tool {
                    name: "read_file",
                    args: json!({"path": "src/lib.rs"}),
                },
            ],
        )
        .await;
        let endpoint = Endpoint::configured(
            "litellm",
            WireDialect::OpenAi,
            Some(fake.base_url.clone()),
            SecretString::new(key()),
            KEY_ENV,
            0,
            style,
        );
        let projection = EndpointProjection::of(std::slice::from_ref(&endpoint)).unwrap();
        let mut config = meerkat_core::Config::default();
        config
            .realm
            .insert(ENDPOINT_REALM.to_string(), projection.section);
        config.self_hosted.servers = projection.servers;
        assert_eq!(
            config.self_hosted.servers["litellm"].api_style,
            style.engine()
        );
        let alias = endpoint.engine_model(CLAUDE);
        let mut entry = alias_entry(&endpoint, CLAUDE, None);
        entry.supports_reasoning = true;
        config.self_hosted.models.insert(alias.clone(), entry);
        let identity = meerkat_core::SessionLlmIdentity {
            model: alias.clone(),
            provider: Provider::SelfHosted,
            self_hosted_server_id: endpoint.self_hosted_server(),
            provider_params: None,
            auth_binding: endpoint.binding(),
        };
        let tmp = tempfile::tempdir().unwrap();
        let factory = meerkat::AgentFactory::new(tmp.path().to_path_buf());
        let client = factory
            .build_llm_client_for_identity(&config, &identity)
            .await
            .unwrap_or_else(|err| panic!("{style:?}: {err}"));
        let (text, reasoning, tools) = stream_once(&client, &alias).await;
        assert_eq!(text, "the answer", "{style:?}");
        assert_eq!(reasoning, "thinking it over", "{style:?}");
        assert!(tools.is_empty(), "{style:?}");
        let (_, _, tools) = stream_once(&client, &alias).await;
        assert_eq!(
            tools,
            [("read_file".to_string(), json!({"path": "src/lib.rs"}))],
            "{style:?}"
        );
        let turns = fake.turns();
        assert_eq!(turns.len(), 2, "{style:?}");
        for turn in &turns {
            assert_eq!(turn.path, path, "{style:?}");
            assert_eq!(turn.body["model"], CLAUDE, "{style:?}");
            assert_eq!(
                turn.header("authorization"),
                Some(format!("Bearer {}", key()).as_str()),
                "{style:?}"
            );
            assert!(!has_key(&turn.body, "thinking"), "{style:?}");
        }
    }
}

/// The `api_style` setting end to end through the daemon. On the same
/// base URL (the proxy's root, as the manual asks) the default speaks the
/// Responses API and `api_style = "chat_completions"` Chat Completions; in
/// both a turn streams reasoning, calls a tool through the gate, gets its
/// result back on the wire, and answers. The projected server names the
/// style, with `/v1` added for Chat Completions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_api_style_setting_picks_the_wire_end_to_end() {
    for (style, extra, path) in [
        ("responses", &[][..], "/v1/responses"),
        (
            "chat_completions",
            &["--set", "endpoints.litellm.api_style=chat_completions"][..],
            "/v1/chat/completions",
        ),
    ] {
        let fake = FakeEndpoint::start(
            models(),
            vec![
                Reply::Tool {
                    name: "read_file",
                    args: json!({"path": "notes.txt"}),
                },
                Reply::Reasoning("looked at the notes", "the notes say hi"),
            ],
        )
        .await;
        let ws = Workspace::new();
        std::fs::write(ws.root.join("notes.txt"), "marker-7f3a\n").unwrap();
        let llm = ScriptedLlmClient::new(Vec::new());
        let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, CLAUDE, extra)).await;
        rig.saw(|m| is_model(m, "litellm", CLAUDE)).await;
        rig.send(Effect::StartTurn("read the notes".into()));
        let outcome = rig.turn_finished().await;
        assert_eq!(outcome.unwrap().text, "the notes say hi", "{style}");
        assert!(
            llm.recorded().is_empty(),
            "{style}: the engine's own client ran"
        );
        assert!(
            rig.seen.iter().any(|m| matches!(m, Msg::Agent(env) if matches!(
                &env.payload,
                meerkat_core::AgentEvent::ReasoningDelta { delta, .. } if delta.contains("looked")
            ))),
            "{style}: the reasoning streamed"
        );
        let turns = fake.turns();
        assert_eq!(turns.len(), 2, "{style}: {turns:#?}");
        for turn in &turns {
            assert_eq!(turn.path, path, "{style}");
            assert_eq!(turn.body["model"], CLAUDE, "{style}");
        }
        assert!(
            turns[1].body.to_string().contains("marker-7f3a"),
            "{style}: the tool's result went back: {}",
            turns[1].body
        );
        rig.quit().await;
        let (config, text) = document(&ws).await;
        let server = &config.self_hosted.servers["litellm"];
        assert!(text.contains(&format!("api_style = \"{style}\"")), "{text}");
        let expected = match style {
            "responses" => fake.base_url.clone(),
            _ => format!("{}/v1", fake.base_url),
        };
        assert_eq!(server.base_url, expected, "{style}");
    }
}

/// Where a model call's `body` carries text that is empty or only
/// whitespace (paths), on either API style: a message's `content` string
/// or a content part's `text`, a tool result's `output`, and an assistant
/// message with no content and no tool call. A proxy such as LiteLLM
/// replaces such content with a placeholder sentence for a provider that
/// refuses it, which the model then reads as its own words.
fn blank_texts(body: &serde_json::Value) -> Vec<String> {
    use serde_json::Value;
    let blank = |v: &Value| v.as_str().is_some_and(|s| s.trim().is_empty());
    let mut out = Vec::new();
    for key in ["messages", "input"] {
        for (n, item) in body[key].as_array().into_iter().flatten().enumerate() {
            let at = format!("{key}[{n}]");
            for field in ["content", "output"] {
                match &item[field] {
                    text @ Value::String(_) if blank(text) => out.push(format!("{at}.{field}")),
                    Value::Array(parts) => {
                        for (p, part) in parts.iter().enumerate() {
                            if blank(&part["text"]) {
                                out.push(format!("{at}.{field}[{p}].text"));
                            }
                        }
                        if parts.is_empty() {
                            out.push(format!("{at}.{field}: []"));
                        }
                    }
                    _ => {}
                }
            }
            if item["role"] == "assistant"
                && item["content"].is_null()
                && item["tool_calls"].as_array().is_none_or(Vec::is_empty)
                && item.get("type").is_none()
            {
                out.push(format!("{at}: an empty assistant message"));
            }
        }
    }
    out
}

/// The bug from real use behind a LiteLLM proxy: a model sends a line
/// break (or an empty text part) before each tool call, the engine stores
/// it as the step's text, and every later request sent it back as an
/// assistant message whose content is only whitespace, which the proxy
/// "sanitised" into `[System: Empty message content sanitised to satisfy
/// protocol]`. On both API styles, after answers with an empty, a
/// whitespace-only and no text before a tool call, no request carries
/// blank text anywhere; a step with real text goes back as it was; the
/// stored session keeps what the model sent (only the wire changes); and
/// the transcript draws no bare bullet for the blank parts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blank_text_before_a_tool_call_is_never_sent_back() {
    use rkat_tui::ui::{App, StatusInfo};
    const SPOKEN: &str = "Let me look at the notes.";
    let read = || json!({"path": "notes.txt"});
    for (style, extra) in [
        ("responses", &[][..]),
        (
            "chat_completions",
            &["--set", "endpoints.litellm.api_style=chat_completions"][..],
        ),
    ] {
        let mut replies = Vec::new();
        for text in ["\n", "", " \n\t "] {
            replies.push(Reply::TextAndTool {
                text,
                name: "read_file",
                args: read(),
            });
            replies.push(Reply::Text("noted"));
        }
        replies.push(Reply::Tool {
            name: "read_file",
            args: read(),
        });
        replies.push(Reply::Text("noted"));
        replies.push(Reply::TextAndTool {
            text: SPOKEN,
            name: "read_file",
            args: read(),
        });
        replies.push(Reply::Text("noted"));
        replies.push(Reply::Text("the end"));
        let fake = FakeEndpoint::start(models(), replies).await;
        let ws = Workspace::new();
        std::fs::write(ws.root.join("notes.txt"), "marker-7f3a\n").unwrap();
        let llm = ScriptedLlmClient::new(Vec::new());
        let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, LOCAL, extra)).await;
        rig.saw(|m| is_model(m, "litellm", LOCAL)).await;
        for turn in ["one", "two", "three", "four", "five", "six"] {
            rig.send(Effect::StartTurn(turn.into()));
            rig.turn_finished().await.unwrap();
        }
        let turns = fake.turns();
        assert_eq!(turns.len(), 11, "{style}: {turns:#?}");
        for (n, turn) in turns.iter().enumerate() {
            let blank = blank_texts(&turn.body);
            assert!(
                blank.is_empty(),
                "{style}: request {n} sends blank text at {blank:?}: {:#}",
                turn.body
            );
        }
        // The step with real text goes back as the engine sends it.
        let last = &turns.last().unwrap().body;
        let spoken = ["messages", "input"]
            .iter()
            .filter_map(|key| last[*key].as_array())
            .flatten()
            .find(|item| item.to_string().contains(SPOKEN))
            .unwrap_or_else(|| panic!("{style}: {last}"));
        let expected = match style {
            "responses" => json!({
                "type": "message", "role": "assistant", "id": "msg_9", "status": "completed",
                "content": [{"type": "output_text", "text": SPOKEN, "annotations": []}],
            }),
            _ => json!({
                "role": "assistant", "content": SPOKEN,
                "tool_calls": [{"id": "call_9", "type": "function",
                    "function": {"name": "read_file", "arguments": read().to_string()}}],
            }),
        };
        assert_eq!(spoken, &expected, "{style}");
        // What is stored is the engine's: the model's blank text stays.
        let id = rig.current_session().await;
        let stored = stored_session(&ws.root, &id).await;
        let blanks = stored
            .messages()
            .iter()
            .filter_map(|m| match m {
                meerkat_core::Message::BlockAssistant(a) => Some(a.blocks.iter()),
                _ => None,
            })
            .flatten()
            .filter(|b| {
                matches!(b, meerkat_core::AssistantBlock::Text { text, .. } if text.trim().is_empty())
            })
            .count();
        assert!(blanks >= 2, "{style}: {blanks} blank text blocks stored");
        // The transcript draws no bare bullet for them.
        let mut app = App::new(StatusInfo::default());
        for msg in &rig.seen {
            if matches!(msg, Msg::Agent(_)) {
                app.update(msg.clone());
            }
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 200)).unwrap();
        terminal
            .draw(|f| rkat_tui::ui::render::draw_at(f, &mut app, std::time::Instant::now()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim()
                    .to_string()
            })
            .collect();
        assert!(!rows.iter().any(|row| row == "•"), "{style}: {rows:#?}");
        assert!(
            rows.iter().any(|row| row.contains(SPOKEN)),
            "{style}: {rows:#?}"
        );
        rig.quit().await;
    }
}

/// One answer in Markdown (prose, a table, a quote with nested bullets and
/// a table inside it), cut in the middle of a word inside the quote.
const SPLIT_ANSWER: &str = "Here is the plan.\n\n| step | state |\n|---|---|\n| parse | done |\n\n\
> The old reader was removed; the new one\n> - keeps the format\n>   - and the errors\n>\n\
> | file | change |\n> |---|---|\n> | a.rs | moved |\n\nThat is all.";

/// [`SPLIT_ANSWER`] cut after "remov".
fn split_answer() -> (&'static str, &'static str) {
    let at = SPLIT_ANSWER.find("removed").unwrap() + "remov".len();
    SPLIT_ANSWER.split_at(at)
}

/// The streamed events of a model call as one compact line: `t'…'` a
/// text delta, `r'…'` a reasoning delta, `rc'…'` a reasoning completion,
/// `tc` the text's completion (with its content's length).
fn event_order(msgs: &[Msg]) -> String {
    use meerkat_core::AgentEvent;
    let short = |s: &str| {
        if s.len() > 8 {
            format!(
                "{}…",
                &s[..s.char_indices().nth(6).map_or(s.len(), |(i, _)| i)]
            )
        } else {
            s.to_string()
        }
    };
    msgs.iter()
        .filter_map(|msg| match msg {
            Msg::Agent(env) => match &env.payload {
                AgentEvent::TextDelta { delta, .. } => Some(format!("t{:?}", short(delta))),
                AgentEvent::ReasoningDelta { delta, .. } => Some(format!("r{:?}", short(delta))),
                AgentEvent::ReasoningComplete { content, .. } => {
                    Some(format!("rc{:?}", short(content)))
                }
                AgentEvent::TextComplete { content, .. } => Some(format!("tc{}", content.len())),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The rows `app` draws from the one holding "Here is the plan." to the
/// one holding "That is all.".
fn answer_rows(app: &mut rkat_tui::ui::App) -> Vec<String> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 120)).unwrap();
    terminal
        .draw(|f| rkat_tui::ui::render::draw_at(f, app, std::time::Instant::now()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    let first = rows.iter().position(|r| r.contains("Here is the plan."));
    let last = rows.iter().position(|r| r.contains("That is all."));
    match (first, last) {
        (Some(first), Some(last)) => rows[first..=last].to_vec(),
        _ => panic!("the answer is not drawn: {rows:#?}"),
    }
}

/// The owner's report behind a proxy: one long answer drawn as several
/// blocks, the text cut in the middle of a word and each continuation a
/// new bullet. On both API styles, the answer streams through the real
/// engine client in each shape a provider or proxy may cut it: (a) two
/// text parts of one message (Responses) or two content chunks (Chat
/// Completions), (b) two message items, (c) an empty or whitespace-only
/// reasoning summary between two text deltas, (d) an empty text delta.
/// The events the client gets are pinned (`event_order`), the answer is
/// one assistant block holding the whole text, and it draws row for row
/// as the same text in one piece. A non-blank reasoning between still
/// parts the prose.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_cut_across_parts_and_blank_reasoning_is_one_block() {
    use rkat_tui::ui::{App, Block, StatusInfo};
    let (a, b) = split_answer();
    let item = |id: &str, parts: &[&str]| {
        json!({"type": "message", "id": id, "role": "assistant", "status": "completed",
            "content": parts.iter().map(|text| json!({"type": "output_text", "text": text, "annotations": []})).collect::<Vec<_>>()})
    };
    let delta = |id: &str, index: u64, part: u64, text: &str| json!({"type": "response.output_text.delta", "item_id": id, "output_index": index, "content_index": part, "delta": text});
    let added = |id: &str, index: u64| {
        json!({"type": "response.output_item.added", "output_index": index,
            "item": {"type": "message", "id": id, "role": "assistant", "status": "in_progress", "content": []}})
    };
    let part_event = |kind: &str, id: &str, index: u64, part: u64, text: &str| {
        json!({"type": kind, "item_id": id, "output_index": index, "content_index": part,
            "part": {"type": "output_text", "text": text, "annotations": []}})
    };
    let bare = |text: &str| json!({"type": "response.output_text.delta", "delta": text});
    let summary =
        |text: &str| json!({"type": "response.reasoning_summary_text.delta", "delta": text});
    let responses: Vec<(&str, Vec<serde_json::Value>, &str)> = vec![
        (
            "(a) two text parts of one message",
            vec![
                added("msg_a", 0),
                part_event("response.content_part.added", "msg_a", 0, 0, ""),
                delta("msg_a", 0, 0, a),
                part_event("response.content_part.done", "msg_a", 0, 0, a),
                part_event("response.content_part.added", "msg_a", 0, 1, ""),
                delta("msg_a", 0, 1, b),
                part_event("response.content_part.done", "msg_a", 0, 1, b),
                json!({"type": "response.output_item.done", "output_index": 0, "item": item("msg_a", &[a, b])}),
            ],
            r#"t"Here i…" t"ed; th…" tc214"#,
        ),
        (
            "(b) two message items",
            vec![
                added("msg_b1", 0),
                delta("msg_b1", 0, 0, a),
                json!({"type": "response.output_item.done", "output_index": 0, "item": item("msg_b1", &[a])}),
                added("msg_b2", 1),
                delta("msg_b2", 1, 0, b),
                json!({"type": "response.output_item.done", "output_index": 1, "item": item("msg_b2", &[b])}),
            ],
            r#"t"Here i…" t"ed; th…" tc214"#,
        ),
        (
            "(c) an empty reasoning summary",
            vec![bare(a), summary(""), bare(b)],
            r#"t"Here i…" r"" t"ed; th…" rc"" tc214"#,
        ),
        (
            "(c) a blank reasoning summary",
            vec![bare(a), summary(" "), summary("\n\n"), bare(b)],
            r#"t"Here i…" r" " r"\n\n" t"ed; th…" rc" \n\n" tc214"#,
        ),
        (
            "(d) an empty text delta",
            vec![bare(""), bare(a), bare(""), bare(b)],
            r#"t"" t"Here i…" t"" t"ed; th…" tc214"#,
        ),
    ];
    // The engine drops an empty reasoning or content chunk here.
    let chat: Vec<(&str, Vec<serde_json::Value>, &str)> = vec![
        (
            "(a) two content chunks",
            vec![
                json!({"role": "assistant", "content": a}),
                json!({"content": b}),
            ],
            r#"t"Here i…" t"ed; th…" tc214"#,
        ),
        (
            "(c) an empty reasoning chunk",
            vec![
                json!({"role": "assistant", "content": a}),
                json!({"reasoning_content": ""}),
                json!({"content": b}),
            ],
            r#"t"Here i…" t"ed; th…" tc214"#,
        ),
        (
            "(c) a blank reasoning chunk",
            vec![
                json!({"role": "assistant", "content": a}),
                json!({"reasoning_content": " "}),
                json!({"reasoning_content": "\n"}),
                json!({"content": b}),
            ],
            r#"t"Here i…" r" " r"\n" t"ed; th…" rc" \n" tc214"#,
        ),
        (
            "(d) an empty content chunk",
            vec![
                json!({"role": "assistant", "content": a}),
                json!({"content": ""}),
                json!({"content": b}),
            ],
            r#"t"Here i…" t"ed; th…" tc214"#,
        ),
    ];
    let mut whole = App::new(StatusInfo::default());
    whole.transcript.push(Block::Assistant {
        md: SPLIT_ANSWER.to_string(),
    });
    let whole_rows = answer_rows(&mut whole);
    let mut failures = Vec::new();
    for (style, extra, cases) in [
        ("responses", &[][..], responses),
        (
            "chat_completions",
            &["--set", "endpoints.litellm.api_style=chat_completions"][..],
            chat,
        ),
    ] {
        let mut replies: Vec<Reply> = cases
            .iter()
            .map(|(_, events, _)| Reply::Events(events.clone()))
            .collect();
        // A reasoning with words between still parts the prose.
        replies.push(match style {
            "responses" => Reply::Events(vec![
                bare("First."),
                summary("weighing it"),
                bare("Second."),
            ]),
            _ => Reply::Events(vec![
                json!({"role": "assistant", "content": "First."}),
                json!({"reasoning_content": "weighing it"}),
                json!({"content": "Second."}),
            ]),
        });
        let fake = FakeEndpoint::start(models(), replies).await;
        let ws = Workspace::new();
        let llm = ScriptedLlmClient::new(Vec::new());
        let mut rig = Attached::start_with(&ws.root, &llm, setup(&fake, CLAUDE, extra)).await;
        rig.saw(|m| is_model(m, "litellm", CLAUDE)).await;
        for (case, _, expected_order) in &cases {
            let from = rig.seen.len();
            rig.send(Effect::StartTurn("answer".into()));
            let outcome = rig.turn_finished().await.unwrap();
            assert_eq!(
                outcome.text, SPLIT_ANSWER,
                "{style} {case}: the engine's text"
            );
            let seen = &rig.seen[from..];
            let order = event_order(seen);
            assert_eq!(&order, expected_order, "{style} {case}: the events");
            let mut app = App::new(StatusInfo::default());
            for msg in seen {
                if matches!(msg, Msg::Agent(_)) {
                    app.update(msg.clone());
                }
            }
            let blocks = app.transcript.blocks();
            let prose: Vec<&str> = blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Assistant { md } => Some(md.as_str()),
                    _ => None,
                })
                .collect();
            if prose != [SPLIT_ANSWER]
                || blocks.iter().any(|b| matches!(b, Block::Reasoning { .. }))
                || answer_rows(&mut app) != whole_rows
            {
                failures.push(format!("{style} {case}: {order}: {blocks:#?}"));
            }
        }
        let from = rig.seen.len();
        rig.send(Effect::StartTurn("answer".into()));
        rig.turn_finished().await.unwrap();
        let mut app = App::new(StatusInfo::default());
        for msg in &rig.seen[from..] {
            if matches!(msg, Msg::Agent(_)) {
                app.update(msg.clone());
            }
        }
        let shown: Vec<String> = app
            .transcript
            .blocks()
            .iter()
            .filter_map(|b| match b {
                Block::Assistant { md } => Some(md.clone()),
                Block::Reasoning { text, .. } => Some(format!("reasoning: {text}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            ["First.", "reasoning: weighing it", "Second."],
            "{style}: {}",
            event_order(&rig.seen[from..])
        );
        rig.quit().await;
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// An unknown `api_style` in a `tui.toml` is refused, naming the key
/// and the values it takes; on another dialect the endpoint is skipped
/// with a notice saying why.
#[test]
fn an_unknown_api_style_is_refused_naming_the_key() {
    let ws = Workspace::new();
    std::fs::create_dir_all(ws.root.join(".rkat")).unwrap();
    std::fs::write(
        ws.root.join(".rkat/tui.toml"),
        "[endpoints.litellm]\ndialect = \"openai\"\nbase_url = \"http://h\"\napi_style = \"completions\"\n",
    )
    .unwrap();
    let args = common::args_with(&ws.root, &[]);
    // The project file layer is parsed at start: its error names the key.
    let err = bootstrap::read_layers(&args).expect_err("an unknown api_style");
    let text = format!("{err:#}");
    assert!(
        text.contains(
            "`api_style` must be \"responses\" or \"chat_completions\", not \"completions\""
        ),
        "{text}"
    );
}
