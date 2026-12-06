//! The `rkat-tui-mob` daemon, started inside the test process in a
//! temporary workspace
//! with a scripted LLM, driven over loopback TCP the way any client would:
//! read the endpoint file, attach with its token, then speak the engine's
//! own JSON-RPC methods.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;
use crate::rig;

use std::path::Path;
use std::sync::Arc;

use common::{
    ScriptedLlmClient, Step, TIMEOUT, Workspace, args_for, args_with, endpoint_file_for, no_lists,
    within,
};
use meerkat::LlmClient;
use rig::Running;
use rkat_tui::bootstrap::{BootstrapOptions, HostPaths};
use rkat_tui::daemon::endpoint::Endpoint;
use rkat_tui::daemon::{Daemon, DaemonError, DaemonOptions, MOB_ID};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

/// A raw JSON-RPC client on `daemon`.
async fn connect(daemon: &Running) -> Client {
    Client::attach(&daemon.endpoint()).await
}

/// A JSON-RPC client over one connection.
struct Client {
    /// The agent the daemon bound the connection to.
    agent: String,
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    next: u64,
    notifications: Vec<Value>,
}

impl Client {
    async fn raw(endpoint: &Endpoint) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
        let stream = within(TcpStream::connect(endpoint.address)).await.unwrap();
        let (read, write) = stream.into_split();
        (BufReader::new(read), write)
    }

    async fn attach(endpoint: &Endpoint) -> Self {
        Self::attach_to(endpoint, None).await
    }

    /// Attach working with `agent` (an [`AgentChoice`] as JSON; `None`:
    /// the most recently active agent, asked for explicitly).
    ///
    /// [`AgentChoice`]: rkat_tui::daemon::protocol::AgentChoice
    async fn attach_to(endpoint: &Endpoint, agent: Option<Value>) -> Self {
        let (reader, writer) = Self::raw(endpoint).await;
        let mut client = Self {
            agent: String::new(),
            reader,
            writer,
            next: 100,
            notifications: Vec::new(),
        };
        // The mutual handshake: the daemon proves it holds the token,
        // then this client does; the token never travels.
        let nonce = "0123456789abcdef0123456789abcdef";
        let mut params = json!({
            "nonce": nonce,
            "agent": agent.unwrap_or_else(|| json!({"choice": "recent"})),
        });
        params["probe"] = json!(false);
        let challenge = client.call("rkat/attach", params).await;
        let daemon_nonce = challenge["result"]["challenge"]["nonce"]
            .as_str()
            .unwrap_or_else(|| panic!("{challenge}"))
            .to_string();
        assert_eq!(
            challenge["result"]["challenge"]["proof"],
            rkat_tui::daemon::handshake::daemon_proof(&endpoint.token, nonce, &daemon_nonce)
                .unwrap()
        );
        let proof =
            rkat_tui::daemon::handshake::client_proof(&endpoint.token, nonce, &daemon_nonce)
                .unwrap();
        let attached = client.call("rkat/attach", json!({"proof": proof})).await;
        // An attach that asks for the most recent agent is bound to it,
        // which the answer names.
        assert_eq!(attached["result"]["attached"], json!(true), "{attached}");
        assert!(
            attached["result"]["agent"]
                .as_str()
                .is_some_and(rkat_tui::daemon::agents::is_agent),
            "{attached}"
        );
        client.agent = attached["result"]["agent"].as_str().unwrap().to_string();
        let init = client.call("initialize", json!({})).await;
        assert!(init.get("result").is_some(), "{init}");
        client
    }

    async fn send(&mut self, value: &Value) {
        let mut line = value.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
    }

    async fn line(&mut self) -> Option<Value> {
        let mut line = String::new();
        let read = within(self.reader.read_line(&mut line)).await.unwrap();
        (read > 0).then(|| serde_json::from_str(&line).unwrap())
    }

    /// Send a request and wait for its response (notifications on the way
    /// are kept).
    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let message = self.line().await.expect("connection open");
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
            self.notifications.push(message);
        }
    }

    /// The result of `method`, failing on an error response.
    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let response = self.call(method, params).await;
        match response.get("result") {
            Some(result) => result.clone(),
            None => panic!("{method} failed: {response}"),
        }
    }

    /// Wait for a notification satisfying `pred`.
    async fn notification(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        if let Some(found) = self.notifications.iter().find(|n| pred(n)) {
            return found.clone();
        }
        loop {
            let message = self.line().await.expect("connection open");
            self.notifications.push(message.clone());
            if pred(&message) {
                return message;
            }
        }
    }

    /// Open a stream on the agent.
    async fn open_stream(&mut self) -> Value {
        let opened = self
            .ok(
                "mob/stream_open",
                json!({"mob_id": MOB_ID, "agent_identity": self.agent}),
            )
            .await;
        opened["stream_id"].clone()
    }

    /// A prompt for the connection's agent, as the client sends one
    /// (`mob/member_send`, answered at admission: a test waits for the
    /// run's end on a stream it opened before, [`Self::run_completed`]).
    fn prompt(&self, text: &str) -> Value {
        json!({"mob_id": MOB_ID, "agent_identity": self.agent, "content": text})
    }

    /// The connection's agent as a member.
    fn member(&self) -> Value {
        json!({"mob_id": MOB_ID, "agent_identity": self.agent})
    }

    /// Wait until the stream `stream` reports its run completed; returns the
    /// stream's events so far.
    async fn run_completed(&mut self, stream: &Value) -> Vec<Value> {
        let stream = stream.clone();
        let is_done = move |n: &Value| {
            n["method"] == "mob/stream_event"
                && n["params"]["stream_id"] == stream
                && n["params"]["event"]
                    .to_string()
                    .contains("\"type\":\"run_completed\"")
        };
        self.notification(is_done).await;
        self.notifications
            .iter()
            .filter(|n| n["method"] == "mob/stream_event")
            .cloned()
            .collect()
    }
}

fn members_include_agent(result: &Value, agent: &str) -> bool {
    result.to_string().contains(&format!("\"{agent}\""))
}

/// The text of the last request's messages (tool results included).
fn last_request(llm: &ScriptedLlmClient) -> String {
    format!("{:?}", llm.requests().last().unwrap())
}

/// Every handle the start-up binds once the parts it reaches exist
/// (`bind_late`, `bind_agents`, the agents' own) is bound in a daemon
/// started as production starts it: a binding added and forgotten there
/// is named here, never a silent no-op (the crate's `late` module).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_started_daemon_binds_every_late_handle() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    assert_eq!(daemon.local().unbound_for_test(), Vec::<&str>::new());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_attaches_and_finds_its_agent() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    assert!(daemon.created);
    let endpoint = daemon.endpoint();
    assert!(endpoint.address.ip().is_loopback());
    assert_eq!(endpoint.pid, std::process::id());
    assert_eq!(daemon.endpoint_file, endpoint_file_for(&ws.root));
    // The file names the workspace (canonical) and the start time.
    assert_eq!(
        endpoint.workspace.as_deref(),
        Some(std::fs::canonicalize(&ws.root).unwrap().as_path())
    );
    let started = endpoint.started().expect("an RFC 3339 start time");
    assert!(started <= chrono::Utc::now(), "{started}");
    // Nothing in the workspace holds the token (the agent's confined shell
    // can read the whole workspace).
    let holders = files_containing(&ws.root, endpoint.token.as_bytes());
    assert!(holders.is_empty(), "the token is in {holders:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&daemon.endpoint_file)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let mut client = connect(&daemon).await;
    let members = client.ok("mob/members", json!({"mob_id": MOB_ID})).await;
    assert!(members_include_agent(&members, &daemon.agent), "{members}");
    let status = client.ok("mob/member_status", client.member()).await;
    assert_eq!(
        status["current_session_id"],
        json!(daemon.session),
        "{status}"
    );
    let file = daemon.endpoint_file.clone();
    daemon.stop().await;
    assert!(!file.exists(), "the endpoint file is removed on shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_without_the_token_never_reaches_the_router() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    let endpoint = daemon.endpoint();
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "rkat/attach", "params": {"token": "wrong"}}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "rkat/attach", "params": {}}),
        // A setting change is the user's: never from a connection without
        // the token.
        json!({"jsonrpc": "2.0", "id": 1, "method": "rkat/set_setting", "params": {"key": "auto.mode", "value": "auto"}}),
    ];
    for request in requests {
        let (mut reader, mut writer) = Client::raw(&endpoint).await;
        // The refused request, then one the router would answer.
        let lines = format!(
            "{request}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {}})
        );
        writer.write_all(lines.as_bytes()).await.unwrap();
        let mut line = String::new();
        within(reader.read_line(&mut line)).await.unwrap();
        let refusal: Value = serde_json::from_str(&line).unwrap();
        assert!(refusal["error"]["code"].is_i64(), "{request}: {refusal}");
        assert_eq!(refusal["id"], 1, "{refusal}");
        // Then the connection is closed: `initialize` is never answered.
        let mut rest = String::new();
        let read = within(reader.read_line(&mut rest)).await.unwrap_or(0);
        assert_eq!(read, 0, "{request}: answered after the refusal: {rest}");
    }
    assert!(
        !crate::common::realm_of(&ws.root).join("tui.toml").exists(),
        "a refused connection wrote a setting"
    );
    // The daemon still serves a client that holds the token.
    let mut client = connect(&daemon).await;
    let members = client.ok("mob/members", json!({"mob_id": MOB_ID})).await;
    assert!(members_include_agent(&members, &daemon.agent), "{members}");
    daemon.stop().await;
}

/// The proxy forwards only what it parsed. The engine's frame parser trims
/// Unicode whitespace (`str::trim`) that `serde_json` does not, so a
/// `session/create` behind a leading form feed fails the proxy's parse yet
/// reads as a request to the engine, where it would run as a session
/// outside the mob. A line the proxy cannot read as a JSON-RPC request
/// is answered by the proxy and never forwarded: the form-feed variants of
/// a refused and of a served method both get a parse error, the
/// well-formed refusal stays `NOT_SERVED` (`mob/turn_start` among
/// them, on the caller's own agent), envelopes without a method or
/// with a bad `jsonrpc` are invalid requests, and nothing the refused lines
/// asked for runs. A well-formed served method still works afterwards on
/// the same connection, as the proxy's own serialization.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proxy_forwards_only_requests_it_parsed() {
    use rkat_tui::daemon::protocol::{INVALID_REQUEST, NOT_SERVED, PARSE_ERROR};
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("sentinel answered")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = connect(&daemon).await;
    let create = json!({"jsonrpc": "2.0", "id": 7, "method": "session/create",
        "params": {"prompt": "run it", "model": common::MODEL}});
    let members = json!({"jsonrpc": "2.0", "id": 8, "method": "mob/members",
        "params": {"mob_id": MOB_ID}});

    // The well-formed refusal: the control.
    let refused = client
        .call("session/create", create["params"].clone())
        .await;
    assert_eq!(refused["error"]["code"], NOT_SERVED, "{refused}");
    // A request-scoped turn on the connection's own agent is refused the
    // same way: its run would carry the engine's cleanup that can destroy
    // the agent's own mobs (an engine known issue). Prompts are
    // `mob/member_send`.
    let mut turn = client.member();
    turn["prompt"] = json!("run it");
    let refused = client.call("mob/turn_start", turn).await;
    assert_eq!(refused["error"]["code"], NOT_SERVED, "{refused}");

    // The form-feed variants, refused and served: parse errors, answered
    // by the proxy (a parse error names no id).
    for request in [&create, &members] {
        let line = format!("\u{c}{request}\n");
        client.writer.write_all(line.as_bytes()).await.unwrap();
        let answer = client.line().await.expect("connection open");
        assert_eq!(answer["error"]["code"], PARSE_ERROR, "{request}: {answer}");
        assert_eq!(answer["id"], Value::Null, "{answer}");
    }
    // Envelopes the proxy refuses: answered under their id, not forwarded.
    for bad in [
        json!({"jsonrpc": "2.0", "id": 9, "params": {"prompt": "run it"}}),
        json!({"jsonrpc": "1.0", "id": 10, "method": "mob/members", "params": {"mob_id": MOB_ID}}),
        json!({"id": 11, "method": "mob/members", "params": {"mob_id": MOB_ID}}),
        json!({"jsonrpc": "2.0", "id": [12], "method": "mob/members", "params": {"mob_id": MOB_ID}}),
    ] {
        client.send(&bad).await;
        let answer = client.line().await.expect("connection open");
        assert_eq!(answer["error"]["code"], INVALID_REQUEST, "{bad}: {answer}");
        if bad["id"].is_i64() {
            assert_eq!(answer["id"], bad["id"], "{answer}");
        }
    }

    // A served method still works, after the malformed lines.
    let listed = client.ok("mob/members", json!({"mob_id": MOB_ID})).await;
    assert!(members_include_agent(&listed, &daemon.agent), "{listed}");
    // Nothing the refused lines asked for ran: a sentinel turn on the
    // agent is the model's first request (a forwarded session/create runs
    // its turn before it answers, and would have taken the one step).
    let stream = client.open_stream().await;
    client
        .ok("mob/member_send", client.prompt("sentinel"))
        .await;
    client.run_completed(&stream).await;
    let seen = llm.recorded();
    assert_eq!(seen.len(), 1, "only the sentinel ran");
    assert!(seen[0].user().contains("sentinel"), "{:?}", seen[0].user());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_streams_to_every_attached_client() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("hello from the agent")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut first = connect(&daemon).await;
    let mut second = connect(&daemon).await;
    let first_stream = first.open_stream().await;
    let second_stream = second.open_stream().await;
    first.ok("mob/member_send", first.prompt("say hello")).await;
    for (client, stream) in [(&mut first, &first_stream), (&mut second, &second_stream)] {
        let events = client.run_completed(stream).await;
        let text = Value::Array(events).to_string();
        assert!(text.contains("hello from the agent"), "{text}");
    }
    assert!(llm.recorded()[0].user().contains("say hello"));
    daemon.stop().await;
}

/// The error code of `response`, failing on a result.
fn error_code(response: &Value) -> i64 {
    response["error"]["code"]
        .as_i64()
        .unwrap_or_else(|| panic!("not refused: {response}"))
}

/// The agent binding holds for the engine's member methods too, not only
/// for `rkat/*`: a client cannot drive another agent by naming it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_cannot_drive_another_agent_through_the_engine() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("own turn done"), Step::Text("compacted")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut a = connect(&daemon).await;
    let mut b = Client::attach_to(&daemon.endpoint(), Some(json!({"choice": "new"}))).await;
    assert_ne!(a.agent, b.agent, "two agents");
    let not_yours = i64::from(rkat_tui::daemon::protocol::NOT_YOURS);
    let on_a = |extra: Value| {
        let mut params = a.member();
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        params
    };
    for (method, params) in [
        (
            "mob/member_send",
            on_a(json!({"content": "sent by client b"})),
        ),
        (
            "mob/stop_member_run",
            on_a(json!({"run_id": "r", "reason": "b"})),
        ),
        ("mob/force_cancel", a.member()),
        (
            "mob/append_system_context",
            on_a(json!({"text": "b says", "source": "b", "idempotency_key": "k"})),
        ),
        ("mob/compact_member", a.member()),
        ("session/compact", json!({"session_id": daemon.session})),
    ] {
        let refused = b.call(method, params).await;
        assert_eq!(error_code(&refused), not_yours, "{method}: {refused}");
    }
    // B's own agent is not A's session either.
    let refused = b
        .call("session/compact", json!({"session_id": "not-a-session"}))
        .await;
    assert_eq!(error_code(&refused), not_yours, "{refused}");
    // Reads pass: every client follows every agent.
    b.ok("mob/member_status", a.member()).await;
    // Nothing of B's reached A: its first turn is A's own.
    let stream = a.open_stream().await;
    a.ok("mob/member_send", a.prompt("from a")).await;
    a.run_completed(&stream).await;
    assert_eq!(llm.recorded().len(), 1, "B started nothing");
    assert!(llm.recorded()[0].user().contains("from a"));
    assert!(!last_request(&llm).contains("sent by client b"));
    assert!(!last_request(&llm).contains("b says"));
    // A still acts on its own agent.
    a.ok("mob/force_cancel", a.member()).await;
    a.ok("mob/compact_member", a.member()).await;
    daemon.stop().await;
}

/// The daemon's notes (`agents::notes::append_note`: the roster, plan
/// mode, grants, a compaction) are appended with the engine's
/// `mob_append_system_context`, which writes a durable system message and
/// admits no input. The engine records as a known limitation
/// (lukacf/meerkat#2346) that an external event admitted without a wake
/// while a turn runs, or in the instant after its call answered, is taken
/// as a new turn when the turn ends; a note shares none of that: appended
/// while the turn's model call is in flight and again right after it
/// answered, it starts no run, and the next turn the user starts carries
/// both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_note_appended_while_a_turn_runs_starts_no_run_after_it() {
    let ws = Workspace::new();
    let gate = Arc::new(tokio::sync::Notify::new());
    let llm = ScriptedLlmClient::new(vec![
        Step::Gated(Arc::clone(&gate), Box::new(Step::Text("first done"))),
        Step::Text("second done"),
        Step::Text("an unstarted run"),
    ]);
    let daemon = Running::start(&ws.root, &llm).await;
    let state = daemon.state();
    let note = async |text: &str, key: &str| {
        let mut request = meerkat_core::AppendSystemContextRequest::from_text(text.to_string());
        request.source = Some("test".into());
        request.idempotency_key = Some(key.into());
        state
            .mob_append_system_context(
                &meerkat_mob::MobId::from(MOB_ID),
                &meerkat_mob::AgentIdentity::from(daemon.agent.as_str()),
                request,
            )
            .await
            .unwrap();
    };
    let mut a = connect(&daemon).await;
    let stream = a.open_stream().await;
    a.ok("mob/member_send", a.prompt("USER-FIRST")).await;
    llm.wait_call(0).await;
    // The append to a member whose turn runs returns only when the turn
    // ends (recorded in `docs/evidence.md`), so the call is answered
    // while the note waits; the pause lets the note reach the engine
    // first (were it later, it lands after the answer, the second case).
    let released = std::sync::atomic::AtomicBool::new(false);
    tokio::join!(
        async {
            note("NOTE-MID-CALL", "mid").await;
            assert!(
                released.load(std::sync::atomic::Ordering::SeqCst),
                "the note returned before the turn ended"
            );
        },
        async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            released.store(true, std::sync::atomic::Ordering::SeqCst);
            gate.notify_one();
        }
    );
    note("NOTE-AFTER-ANSWER", "after").await;
    a.run_completed(&stream).await;
    daemon.idle(&daemon.agent).await;
    // The next run is the one this prompt starts: no run came between.
    let stream = a.open_stream().await;
    a.ok("mob/member_send", a.prompt("USER-SECOND")).await;
    a.run_completed(&stream).await;
    let recorded = llm.recorded();
    assert_eq!(recorded.len(), 2, "no run after the first turn");
    let second = format!("{:?}", recorded[1].messages);
    assert!(recorded[1].user().contains("USER-SECOND"), "{second}");
    assert!(
        second.contains("NOTE-MID-CALL") && second.contains("NOTE-AFTER-ANSWER"),
        "{second}"
    );
    daemon.stop().await;
}

/// A helper is driven by the client of the agent it works for only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_cannot_cancel_another_agents_helper() {
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[meerkat_core::Message]| {
        if common::is_helper(messages, "wait forever") {
            return Step::Hang;
        }
        // Once it started its helper, never again (the helper's ending
        // after the cancel wakes it with a note).
        if format!("{messages:?}").contains("\"a1\"") {
            return Step::Text("after");
        }
        common::assign("a1", "slow", "wait forever")
    }));
    let llm = ScriptedLlmClient::new(vec![step; 12]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut a = connect(&daemon).await;
    let mut b = Client::attach_to(&daemon.endpoint(), Some(json!({"choice": "new"}))).await;
    a.ok(
        "mob/member_send",
        json!({"mob_id": MOB_ID, "agent_identity": a.agent, "content": "start one"}),
    )
    .await;
    common::until(|| {
        llm.recorded()
            .iter()
            .any(|r| common::is_helper(&r.messages, "wait forever"))
    })
    .await;
    let helper = json!({"mob_id": MOB_ID, "agent_identity": "slow"});
    let refused = b.call("mob/force_cancel", helper.clone()).await;
    assert_eq!(
        error_code(&refused),
        i64::from(rkat_tui::daemon::protocol::NOT_YOURS),
        "{refused}"
    );
    // B still follows it.
    b.ok("mob/member_status", helper.clone()).await;
    // A cancels its own helper.
    a.ok("mob/force_cancel", helper).await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_leaving_mid_turn_leaves_the_turn_running() {
    let ws = Workspace::new();
    let gate = Arc::new(tokio::sync::Notify::new());
    let llm = ScriptedLlmClient::new(vec![Step::Gated(
        Arc::clone(&gate),
        Box::new(Step::Text("finished without you")),
    )]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = connect(&daemon).await;
    let _ = client.open_stream().await;
    // `mob/member_send` hands the input to the member and answers at
    // once: the run is the member's and outlives the client (the
    // request-scoped `mob/turn_start`, whose run its connection's close
    // cancelled, is not served).
    let sent = client
        .ok(
            "mob/member_send",
            json!({"mob_id": MOB_ID, "agent_identity": client.agent, "content": "long work"}),
        )
        .await;
    assert_eq!(sent["agent_identity"], json!(client.agent), "{sent}");
    llm.wait_call(0).await;
    drop(client);
    gate.notify_one();
    // A new client catches up from the member's durable session events
    // (`mob/stream_open` has no cursor): the turn ran to its end.
    let mut client = connect(&daemon).await;
    let status = client.ok("mob/member_status", client.member()).await;
    assert_eq!(
        status["current_session_id"],
        json!(daemon.session),
        "{status}"
    );
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let since = client
            .ok(
                "events/list_since",
                json!({"scope": {"type": "session", "session_id": daemon.session}, "limit": 500}),
            )
            .await;
        let text = since.to_string();
        if text.contains("\"type\":\"run_completed\"") {
            assert!(text.contains("finished without you"), "{text}");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the turn never completed: {text}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_has_the_tui_file_tools() {
    let ws = Workspace::new();
    std::fs::write(ws.root.join("notes.txt"), "the file content 4711\n").unwrap();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "r1",
            name: "read_file",
            args: json!({"path": "notes.txt"}),
        },
        Step::Text("read it"),
    ]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = connect(&daemon).await;
    let stream = client.open_stream().await;
    client
        .ok("mob/member_send", client.prompt("read notes.txt"))
        .await;
    client.run_completed(&stream).await;
    assert!(llm.recorded()[0].tools.iter().any(|t| t == "read_file"));
    let request = last_request(&llm);
    assert!(request.contains("the file content 4711"), "{request}");
    daemon.stop().await;
}

/// Why this host cannot run a confined launch over `workspace`.
async fn sandbox_unavailable(workspace: &Path) -> Option<String> {
    common::sandbox_unavailable(workspace, rkat_tui::cli::ConfinementArg::Workspace).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_shell_runs_confined() {
    let ws = Workspace::new();
    if let Some(reason) = sandbox_unavailable(&ws.root).await {
        common::sandbox_skipped(&format!(
            "--confinement=workspace is unavailable on this host: {reason}"
        ));
        return;
    }
    // The temp dir is granted to the shell here, so the endpoint file goes
    // to its default place under a state directory of the test's own in
    // Cargo's target dir, which no grant covers (never the user's).
    let state = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let default = rkat_tui::daemon::endpoint::file_in(state.path(), &ws.root);
    // The config directory, and the realm under it, out of the temp dir
    // too: a realm the shell could reach refuses the start.
    let cfg = state.path().join("cfg");
    let args = args_with(
        &ws.root,
        &[
            "--confinement=workspace",
            "--config-dir",
            cfg.to_str().unwrap(),
        ],
    );
    let realm = rkat_tui::bootstrap::resolve_scope(&args)
        .unwrap()
        .realm_root();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "sh",
            name: "shell",
            args: json!({"command": format!(
                "echo confined-$((40+2)); cat '{}' 2>&1; ls -a '{}' 2>&1",
                default.display(),
                realm.display(),
            )}),
        },
        Step::Text("ran it"),
    ]);
    let daemon = Running::start_with(
        &args,
        DaemonOptions::default()
            .with_bootstrap(BootstrapOptions {
                host_paths: Some(HostPaths::detect()),
                ..Running::bootstrap(&llm)
            })
            .with_state_home(state.path().to_path_buf()),
    )
    .await;
    assert_eq!(daemon.endpoint_file, default);
    let token = daemon.endpoint().token;
    let mut client = connect(&daemon).await;
    let stream = client.open_stream().await;
    client.ok("mob/member_send", client.prompt("echo")).await;
    client.run_completed(&stream).await;
    let request = last_request(&llm);
    assert!(request.contains("confined-42"), "{request}");
    // The agent's shell cannot read the attach token, nor list the realm.
    assert!(!request.contains(&token), "{request}");
    assert!(
        !request.contains(rkat_tui::bootstrap::realm_home::MANIFEST_FILE),
        "{request}"
    );
    daemon.stop().await;
    // The stop removed the file and its directory; the audit log is in the
    // realm.
    let dir = default.parent().unwrap();
    assert!(!dir.exists(), "left behind: {}", dir.display());
    assert!(realm.join(rkat_tui::daemon::audit::AUDIT_FILE).is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_endpoint_file_the_confined_shell_could_read_is_refused() {
    let ws = Workspace::new();
    if let Some(reason) = sandbox_unavailable(&ws.root).await {
        common::sandbox_skipped(&format!(
            "--confinement=workspace is unavailable on this host: {reason}"
        ));
        return;
    }
    let llm = ScriptedLlmClient::new(vec![]);
    let inside = ws.root.join(".rkat").join("tui").join("mob.endpoint");
    let options = DaemonOptions::default()
        .with_bootstrap(BootstrapOptions {
            llm_override: Some(Arc::clone(&llm) as Arc<dyn LlmClient>),
            lister: Some(no_lists()),
            host_paths: Some(HostPaths::default()),
            ..BootstrapOptions::default()
        })
        .with_endpoint_file(inside.clone());
    let args = args_with(&ws.root, &["--confinement=workspace"]);
    let refused = within(Daemon::start(&args, options)).await;
    assert!(
        matches!(&refused, Err(DaemonError::EndpointExposed { file, grant })
            if *file == inside && *grant == ws.root),
        "{refused:?}"
    );
    assert!(!inside.exists());
}

/// The files under `dir` whose content contains `needle`.
fn files_containing(dir: &Path, needle: &[u8]) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if std::fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
            {
                found.push(path);
            }
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_restores_the_agent_with_its_tools() {
    let ws = Workspace::new();
    std::fs::write(ws.root.join("after.txt"), "after the restart 1234\n").unwrap();
    let llm = ScriptedLlmClient::new(vec![Step::Text("first life")]);
    let daemon = Running::start(&ws.root, &llm).await;
    let first_session = daemon.session.clone();
    let mut client = connect(&daemon).await;
    let stream = client.open_stream().await;
    client.ok("mob/member_send", client.prompt("one")).await;
    client.run_completed(&stream).await;
    drop(client);
    daemon.stop().await;

    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "r1",
            name: "read_file",
            args: json!({"path": "after.txt"}),
        },
        Step::Text("second life"),
    ]);
    let daemon = Running::start(&ws.root, &llm).await;
    assert!(!daemon.created, "the agent is restored, not spawned again");
    assert_eq!(daemon.session, first_session);
    let mut client = connect(&daemon).await;
    let members = client.ok("mob/members", json!({"mob_id": MOB_ID})).await;
    assert!(members_include_agent(&members, &daemon.agent), "{members}");
    let stream = client.open_stream().await;
    client.ok("mob/member_send", client.prompt("two")).await;
    let events = client.run_completed(&stream).await;
    assert!(Value::Array(events).to_string().contains("second life"));
    let request = last_request(&llm);
    assert!(request.contains("after the restart 1234"), "{request}");
    // The restored session carries the first turn.
    assert!(request.contains("first life"), "{request}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_daemon_on_a_live_workspace_is_refused() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    let options = DaemonOptions::default()
        .with_bootstrap(BootstrapOptions {
            llm_override: Some(Arc::clone(&llm) as Arc<dyn LlmClient>),
            lister: Some(no_lists()),
            host_paths: Some(HostPaths::default()),
            ..BootstrapOptions::default()
        })
        .with_endpoint_file(endpoint_file_for(&ws.root));
    let refused = within(Daemon::start(&args_for(&ws.root), options)).await;
    assert!(
        matches!(refused, Err(DaemonError::AlreadyRunning { .. })),
        "{refused:?}"
    );
    daemon.stop().await;
}

/// `rkat/set_model` switches the agent's session in place, and is
/// refused with `SWITCH_BUSY` while its run is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_model_switches_in_place_and_waits_for_the_run() {
    let ws = Workspace::new();
    let gate = Arc::new(tokio::sync::Notify::new());
    let llm = ScriptedLlmClient::new(vec![
        Step::Gated(Arc::clone(&gate), Box::new(Step::Text("first"))),
        Step::Text("second"),
    ]);
    let daemon = Running::start(&ws.root, &llm).await;
    let mut client = connect(&daemon).await;
    let stream = client.open_stream().await;
    client
        .ok(
            "mob/member_send",
            json!({"mob_id": MOB_ID, "agent_identity": client.agent, "content": "work"}),
        )
        .await;
    llm.wait_call(0).await;
    let switch = json!({"model": "claude-opus-4-8", "provider": "anthropic"});
    let busy = client.call("rkat/set_model", switch.clone()).await;
    assert_eq!(
        busy["error"]["code"],
        json!(rkat_tui::daemon::protocol::SWITCH_BUSY),
        "{busy}"
    );
    gate.notify_one();
    client.run_completed(&stream).await;
    let set = client.ok("rkat/set_model", switch).await;
    assert_eq!(set["model"], "claude-opus-4-8", "{set}");
    assert_eq!(set["session_id"], json!(daemon.session), "{set}");
    // Only the next run's end counts below.
    client.notifications.clear();
    client
        .ok(
            "mob/member_send",
            json!({"mob_id": MOB_ID, "agent_identity": client.agent, "content": "more"}),
        )
        .await;
    client.run_completed(&stream).await;
    let models: Vec<String> = llm.recorded().into_iter().map(|r| r.model).collect();
    assert_eq!(models, vec!["claude-sonnet-4-6", "claude-opus-4-8"]);
    daemon.stop().await;
}

/// The CPU time this process has used so far, in clock ticks (user and
/// system; `/proc/self/stat`, fields 14 and 15).
#[cfg(target_os = "linux")]
fn cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    // The command name (field 2) may hold spaces: count from its closing
    // parenthesis.
    let rest = &stat[stat.rfind(')').unwrap() + 2..];
    let fields: Vec<&str> = rest.split(' ').collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

/// A daemon nobody talks to uses next to no CPU. Meerkat 0.9.19's
/// WorkGraph Flow reconciler never sleeps once the mob's machine state has
/// changed (a whole core in an idle daemon), so the daemon does not start
/// it (`daemon::engine`); nextest gives each test its own process, so the
/// process's CPU time is the daemon's.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_daemon_uses_next_to_no_cpu() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    // Let the start-up work end.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let before = cpu_ticks();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let used = cpu_ticks() - before;
    // A tick is 10 ms: 3 s of one busy core are about 300. An idle daemon
    // stays far below a quarter of that.
    assert!(used < 75, "the idle daemon used {used} ticks of CPU in 3 s");
    daemon.stop().await;
}

/// The realm's last use (what `--list` and the re-home offers show) is
/// recorded by the daemon once it serves, and again on every client's
/// attach, in the manifest's own format.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_records_the_realms_last_use_once_it_serves() {
    let ws = Workspace::new();
    let manifest = common::realm_of(&ws.root).join("workspace.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let stale: String = text
        .lines()
        .map(|line| {
            if line.starts_with("last_used = ") {
                "last_used = \"2020-01-01T00:00:00Z\"".to_string()
            } else {
                line.to_string()
            }
        })
        .map(|line| line + "\n")
        .collect();
    std::fs::write(&manifest, &stale).unwrap();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = Running::start(&ws.root, &llm).await;
    let read = || std::fs::read_to_string(&manifest).unwrap();
    common::until(|| !read().contains("2020-01-01")).await;
    let recorded = read();
    let line = |text: &str, key: &str| {
        text.lines()
            .find(|line| line.starts_with(key))
            .map(str::to_string)
    };
    for key in ["path = ", "name = ", "created = "] {
        assert_eq!(line(&recorded, key), line(&stale, key), "{recorded}");
    }
    assert!(line(&recorded, "last_used = \"20").is_some(), "{recorded}");
    // A client attaching to the daemon that serves is a use again.
    std::fs::write(&manifest, &stale).unwrap();
    let connection = daemon.connect_bound().await;
    common::until(|| !read().contains("2020-01-01")).await;
    let attached = read();
    for key in ["path = ", "name = ", "created = "] {
        assert_eq!(line(&attached, key), line(&stale, key), "{attached}");
    }
    assert!(line(&attached, "last_used = \"20").is_some(), "{attached}");
    drop(connection);
    daemon.stop().await;
}
