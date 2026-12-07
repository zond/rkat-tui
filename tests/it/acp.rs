//! `rk --acp` driven as an editor drives it: the real binary as a
//! subprocess with pipes, JSON-RPC lines on its standard input, every line
//! of its standard output read as a protocol frame (a line that is not one
//! fails the test). The workspace's daemon is the rig's (the real daemon
//! with a scripted LLM) for the protocol tests, its endpoint file in a
//! state directory of the test's own that the subprocess is pointed at
//! (`XDG_STATE_HOME`); the process-model tests let the subprocess start
//! the real `rkat-tui-mob` itself, on an endpoint it never calls.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Notify, mpsc};

use crate::common::{self, MODEL, ScriptedLlmClient, Step, Workspace, within};
use crate::rig::{Client, Running};
use rkat_tui::approval::desk::EscalationAnswer;
use rkat_tui::ui::{Effect, Msg};

/// The test's own state directory for `root` (beside the workspace).
fn state_home(root: &Path) -> PathBuf {
    root.parent().unwrap().join("xdg-state")
}

/// The endpoint file a daemon of `root` writes in [`state_home`]: where
/// the subprocess looks.
fn endpoint_file(root: &Path) -> PathBuf {
    rkat_tui::daemon::endpoint::file_in(&state_home(root), root)
}

/// The rig's daemon for `root` with `extra` arguments, its endpoint file
/// where the subprocess looks.
async fn daemon(root: &Path, llm: &Arc<ScriptedLlmClient>, extra: &[&str]) -> Running {
    let options = Running::options(root, llm).with_endpoint_file(endpoint_file(root));
    Running::start_with(&common::args_with(root, extra), options).await
}

/// One frame the subprocess wrote.
type Frame = Value;

/// The subprocess as an editor holds it.
struct Editor {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: mpsc::UnboundedReceiver<Frame>,
    /// Frames read but not taken yet.
    held: Vec<Frame>,
    /// Lines of standard output that were not protocol frames.
    bad: Arc<Mutex<Vec<String>>>,
    /// Its standard error.
    stderr: Arc<Mutex<String>>,
    next: u64,
    /// The task reading standard output.
    reader: tokio::task::JoinHandle<()>,
    /// Whether the reader reads ([`Self::pause_reading`]).
    reading: tokio::sync::watch::Sender<bool>,
}

impl Editor {
    /// `rk --acp` for the workspace `root` (its config directory the
    /// rig's), with `extra` arguments.
    fn spawn(root: &Path, extra: &[&str]) -> Self {
        Self::spawn_with(root, extra, &[])
    }

    /// [`Self::spawn`] with `env` set for the subprocess.
    fn spawn_with(root: &Path, extra: &[&str], env: &[(&str, &str)]) -> Self {
        let cfg = common::config_dir_for(root);
        let base = root.parent().unwrap();
        std::fs::create_dir_all(base.join("home")).unwrap();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_rk"));
        command
            .arg("--acp")
            .args(["--config-dir", cfg.to_str().unwrap()])
            .args(["--user-config-root", root.to_str().unwrap()])
            .args(["--model", MODEL, "--no-pricing-fetch", "--no-confinement"])
            .args(extra)
            .env("XDG_STATE_HOME", state_home(root))
            .env("XDG_CONFIG_HOME", base.join("xdg-config"))
            .env("XDG_CACHE_HOME", base.join("xdg-cache"))
            .env("XDG_DATA_HOME", base.join("xdg-data"))
            // A home of the test's own, for the subprocess and a daemon it
            // starts: nothing reaches the user's.
            .env("HOME", base.join("home"))
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("RUST_LOG")
            .envs(env.iter().copied())
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr_pipe = child.stderr.take().unwrap();
        let (tx, frames) = mpsc::unbounded_channel();
        let bad = Arc::new(Mutex::new(Vec::new()));
        let bad_lines = Arc::clone(&bad);
        let (reading, mut read) = tokio::sync::watch::channel(true);
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                // Paused ([`Editor::pause_reading`]): nothing more is read.
                if read.wait_for(|on| *on).await.is_err() {
                    break;
                }
                let Ok(Some(line)) = lines.next_line().await else {
                    break;
                };
                match serde_json::from_str::<Value>(&line) {
                    Ok(frame) if frame["jsonrpc"] == "2.0" && frame.is_object() => {
                        let _ = tx.send(frame);
                    }
                    _ => bad_lines.lock().push(line),
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let said = Arc::clone(&stderr);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr_pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut said = said.lock();
                said.push_str(&line);
                said.push('\n');
            }
        });
        Self {
            child,
            stdin,
            frames,
            held: Vec::new(),
            bad,
            stderr,
            next: 0,
            reader,
            reading,
        }
    }

    /// Read no more of the subprocess's standard output until
    /// [`Self::resume_reading`] (an editor busy elsewhere): its writes
    /// fill the pipe, then wait.
    fn pause_reading(&self) {
        self.reading.send_replace(false);
    }

    fn resume_reading(&self) {
        self.reading.send_replace(true);
    }

    /// What the subprocess wrote on standard error so far.
    fn said(&self) -> String {
        self.stderr.lock().clone()
    }

    /// Stop reading the subprocess's standard output and close it (an
    /// editor whose reading end died): its next write fails.
    async fn stop_reading(&mut self) {
        self.reader.abort();
        let _ = (&mut self.reader).await;
    }

    async fn write_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).await.unwrap();
        stdin.write_all(b"\n").await.unwrap();
        stdin.flush().await.unwrap();
    }

    /// Send the request `method`; its id.
    async fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.write_line(&line.to_string()).await;
        id
    }

    async fn notify(&mut self, method: &str, params: Value) {
        let line = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.write_line(&line.to_string()).await;
    }

    /// Answer the subprocess's request `id` with `result`.
    async fn respond(&mut self, id: &Value, result: Value) {
        let line = json!({"jsonrpc": "2.0", "id": id, "result": result});
        self.write_line(&line.to_string()).await;
    }

    /// The first frame (held or arriving) `pred` accepts, taken.
    #[track_caller]
    fn take<P: Fn(&Frame) -> bool + 'static>(
        &mut self,
        pred: P,
    ) -> impl Future<Output = Frame> + '_ {
        let at = std::panic::Location::caller();
        async move {
            if let Some(i) = self.held.iter().position(&pred) {
                return self.held.remove(i);
            }
            let stderr = Arc::clone(&self.stderr);
            let found = tokio::time::timeout(common::TIMEOUT, async {
                loop {
                    let frame = self.frames.recv().await?;
                    if pred(&frame) {
                        return Some(frame);
                    }
                    self.held.push(frame);
                }
            })
            .await;
            match found {
                Ok(Some(frame)) => frame,
                Ok(None) => panic!(
                    "the subprocess's output ended (the wait at {at})\nstderr:\n{}",
                    stderr.lock()
                ),
                Err(tokio::time::error::Elapsed { .. }) => panic!(
                    "timed out: the wait at {at}\nframes held: {:#?}\nstderr:\n{}",
                    self.held,
                    stderr.lock()
                ),
            }
        }
    }

    /// The answer to request `id`.
    #[track_caller]
    fn answer(&mut self, id: u64) -> impl Future<Output = Frame> + '_ {
        self.take(move |frame| frame["id"] == id && frame.get("method").is_none())
    }

    /// A call of `method` and its answer.
    async fn call(&mut self, method: &str, params: Value) -> Frame {
        let id = self.request(method, params).await;
        self.answer(id).await
    }

    /// Every `session/update` taken so far and held, in order.
    fn updates(&self) -> Vec<&Value> {
        self.held
            .iter()
            .filter(|frame| frame["method"] == "session/update")
            .map(|frame| &frame["params"]["update"])
            .collect()
    }

    async fn initialize(&mut self) -> Frame {
        self.call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "test-editor", "version": "1"}}),
        )
        .await
    }

    /// A new session in `cwd`; its id.
    async fn new_session(&mut self, cwd: &Path) -> String {
        let answer = self
            .call("session/new", json!({"cwd": cwd, "mcpServers": []}))
            .await;
        answer["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{answer}\nstderr:\n{}", self.stderr.lock()))
            .to_string()
    }

    /// Send a text prompt to `session`; the request's id.
    async fn prompt(&mut self, session: &str, text: &str) -> u64 {
        self.request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
        )
        .await
    }

    /// Close standard input and wait for the exit: its status and what it
    /// said on standard error. Standard output held only frames.
    async fn close(mut self) -> (std::process::ExitStatus, String) {
        drop(self.stdin.take());
        self.exit().await
    }

    /// Send SIGTERM (standard input left open, as an editor that quits
    /// might) and wait for the exit, as [`Self::close`].
    #[cfg(unix)]
    async fn terminate(self) -> (std::process::ExitStatus, String) {
        let pid = self.child.id().unwrap();
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
            nix::sys::signal::Signal::SIGTERM,
        )
        .unwrap();
        self.exit().await
    }

    async fn exit(mut self) -> (std::process::ExitStatus, String) {
        let status = within(self.child.wait()).await.unwrap();
        drop(self.stdin.take());
        // The readers end with the pipes.
        within(async { while self.frames.recv().await.is_some() {} }).await;
        let bad = self.bad.lock().clone();
        assert!(bad.is_empty(), "standard output held non-frames: {bad:?}");
        let stderr = self.stderr.lock().clone();
        (status, stderr)
    }
}

/// The agent that runs ACP session `session` (a conversation's id) in
/// `status`.
#[track_caller]
fn agent_of(status: &rkat_tui::daemon::protocol::Status, session: &str) -> String {
    status
        .agents
        .iter()
        .find(|row| {
            row.session_id
                .as_ref()
                .is_some_and(|id| id.to_string() == session)
        })
        .map(|row| row.name.clone())
        .unwrap_or_else(|| panic!("no agent runs {session}: {status:?}"))
}

/// The agent the rig's daemon runs ACP session `session` with.
async fn agent(daemon: &Running, session: &str) -> String {
    agent_of(&daemon.status().await, session)
}

/// Field `n` after the command of `/proc/<pid>/stat` (1: the parent, 2:
/// the process group, 3: the session).
#[cfg(target_os = "linux")]
fn stat_field(pid: u32, n: usize) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(n)?
        .parse()
        .ok()
}

/// The pid's parent, from `/proc`.
#[cfg(target_os = "linux")]
fn parent_of(pid: u32) -> Option<u32> {
    stat_field(pid, 1)
}

/// `initialize` says what is offered, honestly; `authenticate` has no
/// method; a prompt streams its answer and ends `end_turn`; what is not
/// offered is method-not-found, a malformed line a parse error, an unknown
/// session `session_not_found`, another workspace refused; the editor's
/// end leaves the daemon that ran before it running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_editor_prompts_and_the_answer_streams_to_end_turn() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("hi from the agent")]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    let init = editor.initialize().await;
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], 1, "{init}");
    assert_eq!(result["agentCapabilities"]["loadSession"], true, "{init}");
    assert_eq!(
        result["agentCapabilities"]["sessionCapabilities"],
        json!({"list": {}, "resume": {}}),
        "{init}"
    );
    let prompts = &result["agentCapabilities"]["promptCapabilities"];
    assert_eq!(prompts["image"], false, "{init}");
    assert_eq!(prompts["audio"], false, "{init}");
    assert_eq!(prompts["embeddedContext"], true, "{init}");
    assert_eq!(result["authMethods"], json!([]), "{init}");
    let auth = editor
        .call("authenticate", json!({"methodId": "anything"}))
        .await;
    assert_eq!(auth["error"]["code"], -32602, "{auth}");
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "hello").await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    let text: String = editor
        .updates()
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|u| u["content"]["text"].as_str())
        .collect();
    assert_eq!(text, "hi from the agent");
    // What is not offered, and what is malformed.
    let close = editor
        .call("session/close", json!({"sessionId": session}))
        .await;
    assert_eq!(close["error"]["code"], -32601, "{close}");
    editor.write_line("{not json").await;
    let parse = editor
        .take(|f| f["error"]["code"] == -32700 && f["id"].is_null())
        .await;
    assert!(parse.get("result").is_none(), "{parse}");
    let unknown = editor.prompt("no-such-session", "x").await;
    let unknown = editor.answer(unknown).await;
    assert_eq!(unknown["error"]["code"], -32002, "{unknown}");
    let other = ws.sibling("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let refused = editor
        .call("session/new", json!({"cwd": other, "mcpServers": []}))
        .await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("one process serves one workspace")),
        "{refused}"
    );
    // Still serving after all that.
    let again = editor.prompt(&session, "again").await;
    assert!(editor.answer(again).await.get("result").is_some());
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{status}\n{stderr}");
    assert!(
        stderr.contains("the editor closed the connection"),
        "{stderr}"
    );
    // The daemon that ran before keeps running, the agent detached for it.
    let status = daemon.status().await;
    let name = agent_of(&status, &session);
    let row = status
        .agents
        .iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("{status:?}"));
    assert!(row.detached, "{status:?}");
    daemon.stop().await;
}

/// A call the gate asks about becomes `session/request_permission` tied to
/// its tool call; allow once runs it, and the call completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_gate_asks_about_runs_after_the_editor_allows_it() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "w1",
            name: "write_file",
            args: json!({"path": "a.txt", "content": "ALLOWED"}),
        },
        Step::Text("written"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "write a.txt").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    let params = &ask["params"];
    assert_eq!(params["sessionId"], session.as_str());
    assert_eq!(params["toolCall"]["toolCallId"], "w1", "{ask}");
    assert_eq!(params["toolCall"]["kind"], "edit", "{ask}");
    let options: Vec<&str> = params["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["optionId"].as_str().unwrap())
        .collect();
    assert!(
        options.contains(&"allow-once") && options.contains(&"reject-once"),
        "{ask}"
    );
    // The call was shown pending (the status's default, left out) before
    // the question, and nothing ran.
    assert!(
        editor
            .updates()
            .iter()
            .any(|u| u["sessionUpdate"] == "tool_call"
                && u["toolCallId"] == "w1"
                && (u.get("status").is_none() || u["status"] == "pending")),
        "{:#?}",
        editor.updates()
    );
    assert!(!ws.root.join("a.txt").exists());
    editor
        .respond(
            &ask["id"],
            json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}),
        )
        .await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert_eq!(
        std::fs::read_to_string(ws.root.join("a.txt")).unwrap(),
        "ALLOWED"
    );
    assert!(
        editor
            .updates()
            .iter()
            .any(|u| u["toolCallId"] == "w1" && u["status"] == "completed"),
        "{:#?}",
        editor.updates()
    );
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// Reject denies the call: it fails, the model reads the denial, the turn
/// ends `end_turn`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_editor_rejects_is_denied() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "w1",
            name: "write_file",
            args: json!({"path": "a.txt", "content": "NO"}),
        },
        Step::Text("not written"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "write a.txt").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    editor
        .respond(
            &ask["id"],
            json!({"outcome": {"outcome": "selected", "optionId": "reject-once"}}),
        )
        .await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert!(!ws.root.join("a.txt").exists());
    assert!(
        editor
            .updates()
            .iter()
            .any(|u| u["toolCallId"] == "w1" && u["status"] == "failed"),
        "{:#?}",
        editor.updates()
    );
    let read = common::tool_text(&llm.requests()[1], "w1");
    assert!(read.contains("the user denied this action"), "{read}");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// `session/cancel` while a question is open: the editor answers it
/// `cancelled`, the prompt answers `cancelled`, the call never runs, and
/// the session takes the next prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_mid_turn_answers_cancelled() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "w1",
            name: "write_file",
            args: json!({"path": "a.txt", "content": "NEVER"}),
        },
        Step::Text("after the stop"),
        Step::Text("next answer"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "write a.txt").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    editor
        .notify("session/cancel", json!({"sessionId": session}))
        .await;
    editor
        .respond(&ask["id"], json!({"outcome": {"outcome": "cancelled"}}))
        .await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "cancelled", "{answer}");
    assert!(!ws.root.join("a.txt").exists());
    // The call was not left open.
    let last = editor
        .updates()
        .into_iter()
        .rev()
        .find(|u| u["toolCallId"] == "w1" && u.get("status").is_some())
        .cloned();
    assert_eq!(
        last.as_ref().map(|u| u["status"].clone()),
        Some(json!("failed")),
        "{last:?}"
    );
    let next = editor.prompt(&session, "go on").await;
    let next = editor.answer(next).await;
    assert_eq!(next["result"]["stopReason"], "end_turn", "{next}");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// Another client (a TUI on the same agent) answers the question first:
/// the editor's request is withdrawn (`$/cancel_request` naming it) and
/// the turn goes on as that client decided.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_client_answering_first_withdraws_the_editors_question() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "w1",
            name: "write_file",
            args: json!({"path": "a.txt", "content": "FROM-TUI"}),
        },
        Step::Text("written"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "write a.txt").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    let mut tui = Client::attach_config(
        &common::args_for(&ws.root),
        None,
        common::no_lists(),
        &endpoint_file(&ws.root),
        Some(rkat_tui::daemon::protocol::AgentChoice::Agent {
            name: agent(&daemon, &session).await,
        }),
    )
    .await;
    let (_, dialog) = tui.escalation().await;
    tui.send(Effect::RespondEscalation(
        dialog,
        EscalationAnswer::AllowOnce,
    ));
    let withdrawn = editor.take(|f| f["method"] == "$/cancel_request").await;
    assert_eq!(withdrawn["params"]["requestId"], ask["id"], "{withdrawn}");
    editor
        .respond(&ask["id"], json!({"outcome": {"outcome": "cancelled"}}))
        .await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert_eq!(
        std::fs::read_to_string(ws.root.join("a.txt")).unwrap(),
        "FROM-TUI"
    );
    tui.wait_for(|msg| matches!(msg, Msg::TurnFinished(_)))
        .await;
    tui.quit().await;
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The editor closes its end during a turn: the process leaves the daemon
/// (one it did not start keeps running) and exits 0, saying why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_editor_closing_mid_turn_ends_the_process_cleanly() {
    let ws = Workspace::new();
    let gate = Arc::new(Notify::new());
    let llm = ScriptedLlmClient::new(vec![Step::Streaming(
        "begun",
        Arc::clone(&gate),
        Box::new(Step::Text(" and done")),
    )]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let name = agent(&daemon, &session).await;
    editor.prompt(&session, "take your time").await;
    // The turn runs: its first words reached the editor.
    editor
        .take(|f| f["params"]["update"]["content"]["text"] == "begun")
        .await;
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{status}\n{stderr}");
    assert!(
        stderr.contains("the editor closed the connection"),
        "{stderr}"
    );
    gate.notify_one();
    // Still serving: it answers, and the agent's run ends there.
    daemon.idle(&name).await;
    daemon.stop().await;
}

/// Oversized and malformed input get protocol errors, never a crash: a
/// prompt over the limit is refused naming it, a line over the frame limit
/// is one invalid-request error, an image is refused (not offered).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_and_unsupported_input_is_refused_with_protocol_errors() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("still here")]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let big = "x".repeat(rkat_tui::acp::prompt::MAX_PROMPT_BYTES + 1);
    let id = editor.prompt(&session, &big).await;
    let refused = editor.answer(id).await;
    assert_eq!(
        refused["error"]["code"],
        -32602,
        "{}",
        &refused.to_string()[..200]
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("over the limit")),
        "{}",
        refused["error"]
    );
    let line = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":999,\"method\":\"session/prompt\",\"params\":{{\"sessionId\":\"{session}\",\"prompt\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}}}",
        "y".repeat(rkat_tui::acp::wire::MAX_FRAME_BYTES)
    );
    editor.write_line(&line).await;
    let oversized = editor
        .take(|f| f["error"]["code"] == -32600 && f["id"].is_null())
        .await;
    assert!(oversized.to_string().len() < 1000, "{oversized}");
    let image = editor
        .call(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "image", "data": "AAAA", "mimeType": "image/png"}]}),
        )
        .await;
    assert_eq!(image["error"]["code"], -32602, "{image}");
    let id = editor.prompt(&session, "small").await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The workspace daemon stops while a session is open: the next prompt is
/// answered with an error saying so, and the process still ends cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_gone_fails_the_prompt_with_a_protocol_error() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    daemon.stop().await;
    let answer = common::poll(async || {
        let id = editor.prompt(&session, "anyone?").await;
        let answer = editor.answer(id).await;
        answer["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("connection to the workspace daemon is gone"))
            .then_some(answer)
    })
    .await;
    assert_eq!(answer["error"]["code"], -32603, "{answer}");
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{status}\n{stderr}");
}

/// The real daemon's command line for a process-model test: an endpoint
/// it never calls (any variable that is set holds its key).
fn fake_endpoint(root: &Path) {
    let cfg = common::config_dir_for(root);
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("tui.toml"),
        "[endpoints.fake]\ndialect = \"anthropic\"\nbase_url = \"http://127.0.0.1:9\"\napi_key_env = \"HOME\"\n",
    )
    .unwrap();
}

/// Without `--detach`, no daemon running: the process starts
/// `rkat-tui-mob` as its own child (the process tree shows it under the
/// editor's process) and stops it at the end of input.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_it_started_is_its_child_and_stops_at_the_end_of_input() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    // A session is its conversation, by the conversation's id.
    assert!(
        meerkat_core::SessionId::parse(&session).is_ok(),
        "{session}"
    );
    let endpoint = rkat_tui::daemon::endpoint::Endpoint::read(&endpoint_file(&ws.root)).unwrap();
    let acp = editor.child.id().unwrap();
    assert_eq!(
        parent_of(endpoint.pid),
        Some(acp),
        "the daemon is this process's child"
    );
    assert_eq!(
        stat_field(endpoint.pid, 2),
        stat_field(acp, 2),
        "in its process group"
    );
    // Both run with the test's own home and data directories, never the
    // user's (read from their environments).
    let home = ws.root.parent().unwrap().join("home");
    for pid in [acp, endpoint.pid] {
        let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
        let vars: Vec<&[u8]> = environ.split(|b| *b == 0).collect();
        let home_var = format!("HOME={}", home.display());
        assert!(
            vars.contains(&home_var.as_bytes()),
            "pid {pid}: HOME is not the test's"
        );
        assert!(
            vars.iter()
                .any(|v| v.starts_with(b"XDG_DATA_HOME=") && v.ends_with(b"xdg-data")),
            "pid {pid}: XDG_DATA_HOME is not the test's"
        );
    }
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{status}\n{stderr}");
    // Its own words that it stopped and the child exited (the reaper's
    // wait returned), and the endpoint file the stop removes is gone.
    assert!(stderr.contains("stopped the workspace daemon"), "{stderr}");
    assert!(
        stderr.contains(&format!("the daemon (pid {}) exited", endpoint.pid)),
        "{stderr}"
    );
    assert!(!endpoint_file(&ws.root).exists(), "{stderr}");
}

/// SIGTERM (standard input still open) leaves as the end of input does:
/// the daemon this process started is stopped and waited for.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_leaves_as_the_end_of_input_does() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    editor.new_session(&ws.root).await;
    let endpoint = rkat_tui::daemon::endpoint::Endpoint::read(&endpoint_file(&ws.root)).unwrap();
    let (status, stderr) = editor.terminate().await;
    assert!(status.success(), "{status}\n{stderr}");
    assert!(stderr.contains("SIGTERM received"), "{stderr}");
    assert!(stderr.contains("stopped the workspace daemon"), "{stderr}");
    assert!(
        stderr.contains(&format!("the daemon (pid {}) exited", endpoint.pid)),
        "{stderr}"
    );
    assert!(!endpoint_file(&ws.root).exists(), "{stderr}");
}

/// Two sessions at once in one workspace: each is an agent of its own,
/// prompted at the same time, and each one's updates and answer carry its
/// own session id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_sessions_in_one_workspace_are_two_agents() {
    let ws = Workspace::new();
    let answer_by_prompt = || {
        Step::Dynamic(Arc::new(|messages: &[meerkat_core::Message]| {
            if common::run_inputs(messages).contains("ALPHA") {
                Step::Text("answer for alpha")
            } else {
                Step::Text("answer for beta")
            }
        }))
    };
    let llm = ScriptedLlmClient::new(vec![answer_by_prompt(), answer_by_prompt()]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let alpha = editor.new_session(&ws.root).await;
    let beta = editor.new_session(&ws.root).await;
    assert_ne!(alpha, beta);
    let a = editor.prompt(&alpha, "ALPHA please").await;
    let b = editor.prompt(&beta, "BETA please").await;
    let a = editor.answer(a).await;
    let b = editor.answer(b).await;
    assert_eq!(a["result"]["stopReason"], "end_turn", "{a}");
    assert_eq!(b["result"]["stopReason"], "end_turn", "{b}");
    let text_of = |session: &str| -> String {
        editor
            .held
            .iter()
            .filter(|f| f["method"] == "session/update" && f["params"]["sessionId"] == session)
            .filter_map(|f| f["params"]["update"]["content"]["text"].as_str())
            .collect()
    };
    assert_eq!(text_of(&alpha), "answer for alpha");
    assert_eq!(text_of(&beta), "answer for beta");
    let status = daemon.status().await;
    assert_ne!(agent_of(&status, &alpha), agent_of(&status, &beta));
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// Sends SIGTERM to a daemon process when dropped (a failing assertion
/// leaves no detached daemon behind); a pid already gone is no harm.
#[cfg(target_os = "linux")]
struct StopOnDrop(u32);

#[cfg(target_os = "linux")]
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if parent_of(self.0).is_some() {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(self.0).unwrap()),
                nix::sys::signal::Signal::SIGTERM,
            );
        }
    }
}

/// With `--detach` the daemon is started detached (a session of its own)
/// and it and the agent keep running after the end of input.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_detach_the_daemon_and_its_agent_keep_running() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let mut editor = Editor::spawn(&ws.root, &["--detach"]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let endpoint = rkat_tui::daemon::endpoint::Endpoint::read(&endpoint_file(&ws.root)).unwrap();
    // Whatever fails below, the detached daemon does not outlive the test.
    let _guard = StopOnDrop(endpoint.pid);
    let acp = editor.child.id().unwrap();
    // Detached: its own process group (and with `setsid(1)` its own
    // session), not the editor's process's.
    assert_ne!(stat_field(endpoint.pid, 2), stat_field(acp, 2), "detached");
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{status}\n{stderr}");
    assert!(stderr.contains("detached: agent"), "{stderr}");
    // It answers, with the agent detached.
    let (probe, _notes) = rkat_tui::client::transport::Connection::attach_as(
        &endpoint,
        Duration::from_secs(5),
        None,
        true,
    )
    .await
    .unwrap();
    let status: rkat_tui::daemon::protocol::Status =
        serde_json::from_value(probe.call("rkat/status", json!({})).await.unwrap()).unwrap();
    let name = agent_of(&status, &session);
    let row = status.agents.iter().find(|row| row.name == name).unwrap();
    assert!(row.detached, "{status:?}");
    // Stopped here, and waited for: its endpoint file goes with it.
    let _ = probe.call("rkat/shutdown", json!({"retire": true})).await;
    let file = endpoint_file(&ws.root);
    common::until(|| !file.exists()).await;
    common::until(|| parent_of(endpoint.pid).is_none()).await;
}

/// A TUI on the editor's agent.
async fn tui_on(root: &Path, agent: &str) -> Client {
    Client::attach_config(
        &common::args_for(root),
        None,
        common::no_lists(),
        &endpoint_file(root),
        Some(rkat_tui::daemon::protocol::AgentChoice::Agent {
            name: agent.to_string(),
        }),
    )
    .await
}

/// The editor's request barrier: every frame it wrote before its answer
/// to this was read.
async fn barrier(editor: &mut Editor) {
    let answer = editor.call("rkat-test/barrier", json!({})).await;
    assert_eq!(answer["error"]["code"], -32601, "{answer}");
}

fn write_step(id: &'static str, path: &str, content: &str) -> Step {
    Step::Tool {
        id,
        name: "write_file",
        args: json!({"path": path, "content": content}),
    }
}

/// An "allow" that comes after `session/cancel` decides nothing: the
/// question was withdrawn and dropped at the cancel, the call never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_allow_after_session_cancel_is_not_applied() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        write_step("w1", "a.txt", "LATE-ALLOW"),
        Step::Text("after"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "write a.txt").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    editor
        .notify("session/cancel", json!({"sessionId": session}))
        .await;
    // Withdrawn at the cancel.
    let withdrawn = editor.take(|f| f["method"] == "$/cancel_request").await;
    assert_eq!(withdrawn["params"]["requestId"], ask["id"], "{withdrawn}");
    editor
        .respond(
            &ask["id"],
            json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}),
        )
        .await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "cancelled", "{answer}");
    daemon.idle(&agent(&daemon, &session).await).await;
    assert!(
        !ws.root.join("a.txt").exists(),
        "the late allow ran the call"
    );
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// An answer to a question whose turn is over (another client answered
/// it, the turn went on and ended) decides nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_after_the_turn_ended_is_ignored() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        write_step("w1", "a.txt", "NEVER"),
        Step::Text("denied, done"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "write a.txt").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    let mut tui = tui_on(&ws.root, &agent(&daemon, &session).await).await;
    let (_, dialog) = tui.escalation().await;
    tui.send(Effect::RespondEscalation(
        dialog,
        EscalationAnswer::Deny { comment: None },
    ));
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    editor
        .respond(
            &ask["id"],
            json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}),
        )
        .await;
    barrier(&mut editor).await;
    daemon.idle(&agent(&daemon, &session).await).await;
    assert!(!ws.root.join("a.txt").exists());
    assert_eq!(llm.requests().len(), 2, "no run came of the late answer");
    tui.quit().await;
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// A run the editor did not prompt (a TUI's turn on the same agent): its
/// question is not asked in the editor, and its events are not streamed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_of_a_run_the_editor_did_not_prompt_is_not_asked() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        write_step("w1", "a.txt", "FROM-TUI"),
        Step::Text("the tui's answer"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let mut tui = tui_on(&ws.root, &agent(&daemon, &session).await).await;
    tui.send(Effect::StartTurn("write a.txt".into()));
    let (_, dialog) = tui.escalation().await;
    tui.send(Effect::RespondEscalation(
        dialog,
        EscalationAnswer::AllowOnce,
    ));
    tui.turn_finished().await.unwrap();
    daemon.idle(&agent(&daemon, &session).await).await;
    barrier(&mut editor).await;
    assert!(
        !editor
            .held
            .iter()
            .any(|f| f["method"] == "session/request_permission"
                || (f["method"] == "session/update"
                    && matches!(
                        f["params"]["update"]["sessionUpdate"].as_str(),
                        Some(
                            "agent_message_chunk"
                                | "agent_thought_chunk"
                                | "tool_call"
                                | "tool_call_update"
                        )
                    ))),
        "{:#?}",
        editor.held
    );
    tui.quit().await;
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// "Allow for this session" grants exactly the scope its name says: the
/// daemon's permissions read after the answer hold that grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allow_session_grants_exactly_the_named_scope() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        write_step("w1", "a.txt", "GRANTED"),
        Step::Text("written"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "write a.txt").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    let options = ask["params"]["options"].as_array().unwrap();
    let session_option = options
        .iter()
        .find(|o| o["kind"] == "allow_always")
        .unwrap_or_else(|| panic!("no session grant offered: {ask}"));
    let id_text = session_option["optionId"].as_str().unwrap();
    assert!(id_text.starts_with("allow-session-"), "{id_text}");
    let scope = session_option["name"]
        .as_str()
        .unwrap()
        .strip_prefix("Allow for this session: ")
        .unwrap()
        .to_string();
    editor
        .respond(
            &ask["id"],
            json!({"outcome": {"outcome": "selected", "optionId": id_text}}),
        )
        .await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert_eq!(
        std::fs::read_to_string(ws.root.join("a.txt")).unwrap(),
        "GRANTED"
    );
    let rows = daemon
        .connect()
        .await
        .call("rkat/rule_rows", json!({}))
        .await
        .unwrap();
    // The grant the option named, and no other, is in force: one session
    // grant of exactly that call.
    assert_eq!(scope, "`write_file a.txt`");
    assert_eq!(
        rows["grants"],
        json!([{"id": 1, "origin": "session", "target": {"kind": "rule", "tool": "write_file", "subject": "a.txt"}}]),
        "{rows}"
    );
    assert_eq!(rows["rules"], json!([]), "{rows}");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The daemon reloads the agent under a prompt (its stream ends and is
/// opened again, the prompt is sent again): the turn still ends, with the
/// answer streamed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_reopen_mid_turn_still_ends_the_turn() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("answer after the reload")]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    assert!(
        daemon
            .local()
            .degrade_for_test(&agent(&daemon, &session).await)
            .await
    );
    let id = editor.prompt(&session, "one after the failure").await;
    let answer = editor.answer(id).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    let text: String = editor
        .updates()
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|u| u["content"]["text"].as_str())
        .collect();
    assert_eq!(text, "answer after the reload");
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{stderr}");
    assert!(stderr.contains("the agent was reloaded"), "{stderr}");
    daemon.stop().await;
}

impl Editor {
    /// `session/load` (`resume`: `session/resume`) of `session` in `cwd`:
    /// its answer.
    async fn open_stored(&mut self, method: &str, session: &str, cwd: &Path) -> Frame {
        self.call(
            method,
            json!({"sessionId": session, "cwd": cwd, "mcpServers": []}),
        )
        .await
    }

    /// The `session/update`s of `session` taken so far, of kind `kind`.
    fn updates_of(&self, session: &str, kind: &str) -> Vec<Value> {
        self.held
            .iter()
            .filter(|f| {
                f["method"] == "session/update"
                    && f["params"]["sessionId"] == session
                    && f["params"]["update"]["sessionUpdate"] == kind
            })
            .map(|f| f["params"]["update"].clone())
            .collect()
    }
}

/// The text of every `kind` chunk among `updates`, joined.
fn chunks(updates: &[Value]) -> String {
    updates
        .iter()
        .filter_map(|u| u["content"]["text"].as_str())
        .collect()
}

/// A conversation of an earlier `rk --acp` is listed by a new one
/// and loads under its id: its history replays (the user's words, then
/// the agent's) before the answer, which carries the modes and options;
/// a prompt goes on in the same conversation, on the agent that owns it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conversation_loads_with_its_history_in_another_process() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Text("the first answer"),
        Step::Text("the second answer"),
    ]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut first = Editor::spawn(&ws.root, &[]);
    first.initialize().await;
    let session = first.new_session(&ws.root).await;
    let owner = agent(&daemon, &session).await;
    let id = first.prompt(&session, "the first question").await;
    assert_eq!(first.answer(id).await["result"]["stopReason"], "end_turn");
    let (status, _) = first.close().await;
    assert!(status.success());

    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let listed = editor.call("session/list", json!({"cwd": ws.root})).await;
    let row = listed["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == session.as_str())
        .unwrap_or_else(|| panic!("{listed}"))
        .clone();
    assert!(
        row["title"]
            .as_str()
            .unwrap()
            .contains("the first question"),
        "{row}"
    );
    assert!(row["updatedAt"].as_str().unwrap().ends_with('Z'), "{row}");
    let loaded = editor.open_stored("session/load", &session, &ws.root).await;
    let result = &loaded["result"];
    assert_eq!(
        result["modes"]["availableModes"].as_array().unwrap().len(),
        4,
        "{loaded}"
    );
    assert_eq!(result["configOptions"][0]["id"], "mode", "{loaded}");
    // Replayed before the answer: held when the answer was taken.
    let user = editor.updates_of(&session, "user_message_chunk");
    let agent_text = editor.updates_of(&session, "agent_message_chunk");
    assert_eq!(chunks(&user), "the first question", "{:#?}", editor.held);
    assert_eq!(chunks(&agent_text), "the first answer");
    let id = editor.prompt(&session, "and then?").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    assert!(
        llm.recorded()[1].user().contains("the first question"),
        "the conversation went on"
    );
    assert_eq!(agent(&daemon, &session).await, owner, "the owner's agent");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// An id that names no conversation of the workspace (or no id at all) is
/// `-32002` at once, for a load and a resume, and nothing is attached for
/// it: the daemon's clients and agents are as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_session_is_not_found_and_attaches_nothing() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let before = daemon.status().await;
    let unknown = meerkat_core::SessionId::new().to_string();
    for (method, id) in [
        ("session/load", unknown.as_str()),
        ("session/resume", unknown.as_str()),
        ("session/load", "not-a-session"),
    ] {
        let answer = editor.open_stored(method, id, &ws.root).await;
        assert_eq!(answer["error"]["code"], -32002, "{method} {id}: {answer}");
    }
    let after = daemon.status().await;
    assert_eq!(after.clients, before.clients, "{after:?}");
    assert_eq!(after.agents.len(), before.agents.len(), "{after:?}");
    let prompt = editor.prompt(&unknown, "x").await;
    assert_eq!(editor.answer(prompt).await["error"]["code"], -32002);
    // The open session still serves.
    assert!(!agent(&daemon, &session).await.is_empty());
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// A conversation a TUI works on, loaded in the editor: the editor's
/// session is one more client of the TUI's agent (as `rk --resume`
/// joins it), its history replays, and a prompt from the editor runs on
/// that agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn loading_a_conversation_a_tui_works_on_joins_its_agent() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Text("the tui's answer"),
        Step::Text("the editor's answer"),
    ]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut tui = Client::attach_config(
        &common::args_for(&ws.root),
        None,
        common::no_lists(),
        &endpoint_file(&ws.root),
        Some(rkat_tui::daemon::protocol::AgentChoice::New),
    )
    .await;
    let name = tui.agent().await;
    tui.send(Effect::StartTurn("asked in the tui".into()));
    tui.turn_finished().await.unwrap();
    let session = daemon.session_of(&name).await.to_string();
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let loaded = editor.open_stored("session/load", &session, &ws.root).await;
    assert!(loaded.get("result").is_some(), "{loaded}");
    assert_eq!(
        chunks(&editor.updates_of(&session, "user_message_chunk")),
        "asked in the tui"
    );
    let status = daemon.status().await;
    let row = status.agents.iter().find(|row| row.name == name).unwrap();
    assert_eq!(row.clients, 2, "the TUI's agent, joined: {status:?}");
    assert_eq!(status.agents.len(), 1, "no agent seated for it: {status:?}");
    let id = editor.prompt(&session, "asked in the editor").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    // The TUI's answer replayed, then the editor's own.
    assert_eq!(
        chunks(&editor.updates_of(&session, "agent_message_chunk")),
        "the tui's answerthe editor's answer"
    );
    tui.quit().await;
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// `session/resume` reopens a conversation without replaying it: no
/// message of it reaches the editor (a barrier after the answer proves
/// none was on its way), and a prompt goes on in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_session_replays_nothing_and_goes_on() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("one"), Step::Text("two")]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut first = Editor::spawn(&ws.root, &[]);
    first.initialize().await;
    let session = first.new_session(&ws.root).await;
    let id = first.prompt(&session, "remember this").await;
    first.answer(id).await;
    first.close().await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let resumed = editor
        .open_stored("session/resume", &session, &ws.root)
        .await;
    assert!(resumed["result"]["configOptions"].is_array(), "{resumed}");
    barrier(&mut editor).await;
    for kind in ["user_message_chunk", "agent_message_chunk", "tool_call"] {
        assert!(editor.updates_of(&session, kind).is_empty(), "{kind}");
    }
    let id = editor.prompt(&session, "go on").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    assert!(llm.recorded()[1].user().contains("remember this"));
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// An edit's question carries its change as a `diff` (absolute path, old
/// and new text) and its file as the location; after it ran, the tool's
/// own diff replaces it with the line. A write's question gets the file's
/// current content as the diff's old side, read by the daemon's preview.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edits_and_writes_show_their_diffs() {
    let ws = Workspace::new();
    std::fs::write(ws.root.join("a.txt"), "keep\nold line\n").unwrap();
    std::fs::write(ws.root.join("c.txt"), "before\n").unwrap();
    let llm = ScriptedLlmClient::new(vec![
        // The file tools change only what was read.
        Step::Tools(vec![
            ("r1", "read_file", json!({"path": "a.txt"})),
            ("r2", "read_file", json!({"path": "c.txt"})),
        ]),
        Step::Tool {
            id: "e1",
            name: "edit_file",
            args: json!({"path": "a.txt", "old_string": "old line", "new_string": "new line"}),
        },
        write_step("w1", "c.txt", "after\n"),
        Step::Text("done"),
    ]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "change them").await;
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    let call = &ask["params"]["toolCall"];
    let a = ws.root.join("a.txt");
    assert_eq!(
        call["content"][0],
        json!({"type": "diff", "path": a, "oldText": "old line", "newText": "new line"}),
        "{ask}"
    );
    assert_eq!(call["locations"][0]["path"], json!(a), "{ask}");
    editor
        .respond(
            &ask["id"],
            json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}),
        )
        .await;
    // The tool's own diff, with the line it starts at.
    let made = editor
        .take(|f| {
            let u = &f["params"]["update"];
            u["toolCallId"] == "e1" && u["locations"][0]["line"].is_number()
        })
        .await;
    let made = &made["params"]["update"];
    assert_eq!(made["content"][0]["type"], "diff", "{made}");
    assert!(
        made["content"][0]["newText"]
            .as_str()
            .unwrap()
            .contains("new line"),
        "{made}"
    );
    let ask = editor
        .take(|f| f["method"] == "session/request_permission")
        .await;
    assert_eq!(ask["params"]["toolCall"]["toolCallId"], "w1", "{ask}");
    let before = editor
        .take(|f| {
            let u = &f["params"]["update"];
            u["toolCallId"] == "w1" && u["content"][0]["type"] == "diff"
        })
        .await;
    assert_eq!(
        before["params"]["update"]["content"][0],
        json!({"type": "diff", "path": ws.root.join("c.txt"), "oldText": "before\n", "newText": "after\n"}),
        "{before}"
    );
    editor
        .respond(
            &ask["id"],
            json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}),
        )
        .await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "keep\nnew line\n");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The conversation's tasks are the plan: whole at the session's start
/// (none yet), and again after the agent's task tool changed them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tasks_are_the_plan_at_start_and_on_every_change() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "t1",
            name: "task_create",
            args: json!({"subject": "read the parser", "description": ""}),
        },
        Step::Text("planned"),
    ]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let empty = editor
        .take(|f| f["params"]["update"]["sessionUpdate"] == "plan")
        .await;
    assert_eq!(empty["params"]["update"]["entries"], json!([]), "{empty}");
    let id = editor.prompt(&session, "plan it").await;
    let planned = editor
        .take(|f| {
            f["params"]["update"]["sessionUpdate"] == "plan"
                && f["params"]["update"]["entries"]
                    .as_array()
                    .is_some_and(|e| !e.is_empty())
        })
        .await;
    assert_eq!(
        planned["params"]["update"]["entries"],
        json!([{"content": "read the parser", "priority": "medium", "status": "pending"}]),
        "{planned}"
    );
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The permission modes are the session's modes and its `mode` option:
/// one session's `session/set_mode` changes the daemon's mode, and the
/// other session (another agent of the same daemon) is told
/// (`current_mode_update`); the option answers every option; an unknown
/// mode is `-32602`. The model option takes only its own values.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mode_set_in_one_session_reaches_the_other_and_the_model_option_is_checked() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let opened = editor
        .call("session/new", json!({"cwd": ws.root, "mcpServers": []}))
        .await;
    let alpha = opened["result"]["sessionId"].as_str().unwrap().to_string();
    let modes: Vec<&str> = opened["result"]["modes"]["availableModes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        modes,
        ["default", "accept-edits", "plan", "auto"],
        "{opened}"
    );
    let model = opened["result"]["configOptions"][1].clone();
    assert_eq!(model["id"], "model", "{opened}");
    let beta = editor.new_session(&ws.root).await;
    let set = editor
        .call(
            "session/set_mode",
            json!({"sessionId": alpha, "modeId": "plan"}),
        )
        .await;
    assert_eq!(set["result"], json!({}), "{set}");
    let told = editor
        .take(move |f| {
            f["params"]["sessionId"] == beta.as_str()
                && f["params"]["update"]["sessionUpdate"] == "current_mode_update"
        })
        .await;
    assert_eq!(told["params"]["update"]["currentModeId"], "plan");
    let option = editor
        .call(
            "session/set_config_option",
            json!({"sessionId": alpha, "configId": "mode", "value": "default"}),
        )
        .await;
    assert_eq!(
        option["result"]["configOptions"][0]["currentValue"], "default",
        "{option}"
    );
    // Each of the editor's own changes is told in the other slot too,
    // once: the mode set by `session/set_mode` as an option, the one set
    // as an option as the current mode.
    barrier(&mut editor).await;
    let options_told = editor.updates_of(&alpha, "config_option_update");
    assert_eq!(options_told.len(), 1, "{options_told:#?}");
    assert_eq!(options_told[0]["configOptions"][0]["currentValue"], "plan");
    let modes_told = editor.updates_of(&alpha, "current_mode_update");
    assert_eq!(modes_told.len(), 1, "{modes_told:#?}");
    assert_eq!(modes_told[0]["currentModeId"], "default");
    let bad = editor
        .call(
            "session/set_mode",
            json!({"sessionId": alpha, "modeId": "yolo"}),
        )
        .await;
    assert_eq!(bad["error"]["code"], -32602, "{bad}");
    let same = editor
        .call(
            "session/set_config_option",
            json!({"sessionId": alpha, "configId": "model", "value": model["currentValue"]}),
        )
        .await;
    assert_eq!(
        same["result"]["configOptions"][1]["currentValue"], model["currentValue"],
        "{same}"
    );
    let other = editor
        .call(
            "session/set_config_option",
            json!({"sessionId": alpha, "configId": "model", "value": "nowhere:nothing"}),
        )
        .await;
    assert_eq!(other["error"]["code"], -32602, "{other}");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The commands offered after a session starts are the table's editor
/// commands (and the callable skills); `/btw` is the daemon's side
/// question, its answer the prompt's text and nothing sent to the agent;
/// a `/name` that is no command and no skill goes to the model as text;
/// a marked command with bad arguments is `-32602` with its usage. The
/// context's usage follows the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slash_commands_and_usage_reach_the_editor() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Text("the side answer"),
        Step::TextUsage("plain answer", 1234),
    ]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let offered = editor
        .take(|f| f["params"]["update"]["sessionUpdate"] == "available_commands_update")
        .await;
    let names: Vec<&str> = offered["params"]["update"]["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    // The marked built-in first, then the skills a user may call (the
    // engine's own, here), none of them a built-in's name.
    assert_eq!(names.first(), Some(&"btw"), "{offered}");
    assert!(names.len() > 1, "{offered}");
    assert!(
        names[1..]
            .iter()
            .all(|name| rkat_tui::ui::commands::spec(name).is_none()),
        "{offered}"
    );
    let id = editor.prompt(&session, "/btw what is this?").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    assert_eq!(
        chunks(&editor.updates_of(&session, "agent_message_chunk")),
        "the side answer"
    );
    let usage = editor.prompt(&session, "/btw").await;
    let usage = editor.answer(usage).await;
    assert_eq!(usage["error"]["code"], -32602, "{usage}");
    let id = editor.prompt(&session, "/zz-none hello").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    let recorded = llm.recorded();
    assert_eq!(recorded.len(), 2, "the btw and the plain prompt");
    assert!(recorded[1].user().contains("/zz-none hello"));
    assert!(
        !recorded[1].user().contains("what is this"),
        "the side question is not the agent's"
    );
    // A new session starts at zero; the prompt's call reports its own.
    let used = editor
        .take(|f| {
            f["params"]["update"]["sessionUpdate"] == "usage_update"
                && f["params"]["update"]["used"].as_u64() > Some(0)
        })
        .await;
    let update = &used["params"]["update"];
    assert!(update["used"].as_u64().unwrap() > 0, "{used}");
    assert!(
        update["size"].as_u64().unwrap() > update["used"].as_u64().unwrap(),
        "{used}"
    );
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The editor stops reading the agent's output (its reading end closed)
/// and asks for a load: the writer dies on its first write, nothing waits
/// for it, and at the end of input the process still leaves and stops the
/// daemon it started.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_editor_output_during_a_load_still_leaves_and_stops_the_daemon() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let endpoint = rkat_tui::daemon::endpoint::Endpoint::read(&endpoint_file(&ws.root)).unwrap();
    editor.stop_reading().await;
    editor
        .request(
            "session/load",
            json!({"sessionId": session, "cwd": ws.root, "mcpServers": []}),
        )
        .await;
    editor.request("session/list", json!({})).await;
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{status}\n{stderr}");
    assert!(stderr.contains("stopped the workspace daemon"), "{stderr}");
    assert!(
        stderr.contains(&format!("the daemon (pid {}) exited", endpoint.pid)),
        "{stderr}"
    );
    assert!(!endpoint_file(&ws.root).exists(), "{stderr}");
}

/// `session/list` pins nothing: without a `cwd` before any session it is
/// an empty page (never this process's directory), and a session in the
/// project opens after it; once a session is served, a bare list names
/// its conversation; another workspace's `cwd` lists nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bare_list_pins_nothing_and_lists_the_served_workspace() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("listed answer")]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let bare = editor.call("session/list", json!({})).await;
    assert_eq!(bare["result"], json!({"sessions": []}), "{bare}");
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "list me").await;
    editor.answer(id).await;
    let listed = editor.call("session/list", json!({})).await;
    let sessions = listed["result"]["sessions"].as_array().unwrap();
    assert!(
        sessions.iter().any(|s| s["sessionId"] == session.as_str()),
        "{listed}"
    );
    let other = ws.sibling("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let elsewhere = editor.call("session/list", json!({"cwd": other})).await;
    assert_eq!(elsewhere["result"], json!({"sessions": []}), "{elsewhere}");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// A list with a `cwd` before any session starts the workspace's daemon
/// to read it and keeps it, serving nothing: a later list and the
/// session that follows use the same daemon (started once), and the
/// process's end stops it: no daemon is left behind.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_leaves_no_daemon_behind() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let listed = editor.call("session/list", json!({"cwd": ws.root})).await;
    assert_eq!(listed["result"], json!({"sessions": []}), "{listed}");
    let started = rkat_tui::daemon::endpoint::Endpoint::read(&endpoint_file(&ws.root)).unwrap();
    let again = editor.call("session/list", json!({"cwd": ws.root})).await;
    assert!(again.get("result").is_some(), "{again}");
    let session = editor.new_session(&ws.root).await;
    assert!(meerkat_core::SessionId::parse(&session).is_ok());
    let serving = rkat_tui::daemon::endpoint::Endpoint::read(&endpoint_file(&ws.root)).unwrap();
    assert_eq!(
        serving.pid, started.pid,
        "the list's daemon serves the session"
    );
    let stderr = editor.stderr.lock().clone();
    assert_eq!(
        stderr.matches("started rkat-tui-mob").count(),
        1,
        "{stderr}"
    );
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{stderr}");
    assert!(!endpoint_file(&ws.root).exists(), "{stderr}");
    assert!(parent_of(started.pid).is_none(), "{stderr}");
}

/// A list pins nothing: after a list of one workspace, a session in
/// another workspace opens, and the daemon the list started for the first
/// is stopped then; the session's own daemon stops at the end.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_of_one_workspace_then_a_session_in_another() {
    let ws = Workspace::new();
    fake_endpoint(&ws.root);
    let other = ws.sibling("other-project");
    std::fs::create_dir_all(&other).unwrap();
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let listed = editor.call("session/list", json!({"cwd": ws.root})).await;
    assert!(listed.get("result").is_some(), "{listed}");
    let spare = rkat_tui::daemon::endpoint::Endpoint::read(&endpoint_file(&ws.root)).unwrap();
    let opened = editor
        .call("session/new", json!({"cwd": other, "mcpServers": []}))
        .await;
    assert!(
        opened["result"]["sessionId"].is_string(),
        "{opened}\n{}",
        editor.stderr.lock()
    );
    assert!(
        !endpoint_file(&ws.root).exists(),
        "the list's daemon was stopped\n{}",
        editor.stderr.lock()
    );
    assert!(endpoint_file(&other).exists());
    let (status, stderr) = editor.close().await;
    assert!(status.success(), "{stderr}");
    assert!(!endpoint_file(&other).exists(), "{stderr}");
    assert!(parent_of(spare.pid).is_none(), "{stderr}");
}

/// A session whose daemon died is dropped by a load of its id, which
/// attaches again to the daemon that came back: the conversation loads
/// with its history and goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_whose_daemon_died_loads_again() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("before"), Step::Text("after")]);
    let first = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "said before the restart").await;
    editor.answer(id).await;
    first.stop().await;
    // The session learns its connection is gone (a prompt says so).
    common::poll(async || {
        let id = editor.prompt(&session, "anyone?").await;
        let answer = editor.answer(id).await;
        answer["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("connection to the workspace daemon is gone"))
            .then_some(())
    })
    .await;
    let again = daemon(&ws.root, &llm, &[]).await;
    let loaded = editor.open_stored("session/load", &session, &ws.root).await;
    assert!(loaded.get("result").is_some(), "{loaded}");
    assert!(
        chunks(&editor.updates_of(&session, "user_message_chunk"))
            .contains("said before the restart")
    );
    let id = editor.prompt(&session, "and now?").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    let (status, _) = editor.close().await;
    assert!(status.success());
    again.stop().await;
}

/// The session's agent moved to another conversation (a TUI's `/new`):
/// the session follows it, and a load of the session's own id switches
/// the agent back to that conversation and replays it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_load_of_a_session_moved_elsewhere_switches_its_agent_back() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("first answer")]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "the first question").await;
    editor.answer(id).await;
    let name = agent(&daemon, &session).await;
    let tui = tui_on(&ws.root, &name).await;
    tui.send(Effect::NewSession);
    // The agent's conversation as the daemon's status reports it.
    let runs = async |daemon: &Running| -> Option<String> {
        daemon
            .status()
            .await
            .agents
            .iter()
            .find(|row| row.name == name)
            .and_then(|row| row.session_id.as_ref().map(ToString::to_string))
    };
    common::until_async(async || runs(&daemon).await.is_some_and(|now| now != session)).await;
    let loaded = editor.open_stored("session/load", &session, &ws.root).await;
    assert!(loaded.get("result").is_some(), "{loaded}");
    assert_eq!(runs(&daemon).await.as_deref(), Some(session.as_str()));
    assert_eq!(
        chunks(&editor.updates_of(&session, "user_message_chunk")),
        "the first question"
    );
    tui.quit().await;
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// A load of an id this process has open: while it is idle the history
/// replays on the same agent (nothing is attached anew); while a prompt
/// of it runs it is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_load_of_a_session_open_here_replays_or_is_refused_during_a_prompt() {
    let ws = Workspace::new();
    let gate = Arc::new(Notify::new());
    let llm = ScriptedLlmClient::new(vec![
        Step::Text("first"),
        Step::Streaming("slow", Arc::clone(&gate), Box::new(Step::Text(" done"))),
    ]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "open here").await;
    editor.answer(id).await;
    let before = daemon.status().await;
    let loaded = editor.open_stored("session/load", &session, &ws.root).await;
    assert!(loaded.get("result").is_some(), "{loaded}");
    assert_eq!(
        chunks(&editor.updates_of(&session, "user_message_chunk")),
        "open here"
    );
    let after = daemon.status().await;
    assert_eq!(after.clients, before.clients, "{after:?}");
    let id = editor.prompt(&session, "take time").await;
    editor
        .take(|f| f["params"]["update"]["content"]["text"] == "slow")
        .await;
    let refused = editor.open_stored("session/load", &session, &ws.root).await;
    assert_eq!(refused["error"]["code"], -32600, "{refused}");
    gate.notify_one();
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// Whether the model's `messages` are `/btw`'s side call.
fn is_side(messages: &[meerkat_core::Message]) -> bool {
    messages.iter().any(|m| {
        matches!(m, meerkat_core::Message::System(system)
            if system.content == rkat_tui::daemon::btw::SYSTEM)
    })
}

/// During a `/btw`, a question of a run the editor did not start (a
/// TUI's) is not asked in the editor; cancelling the `/btw` answers it
/// `cancelled`, and the session takes the next prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_btw_asks_no_question_of_another_run_and_cancels() {
    let ws = Workspace::new();
    let step = Step::Dynamic(Arc::new(|messages: &[meerkat_core::Message]| {
        if is_side(messages) {
            Step::Hang
        } else if common::run_inputs(messages).contains("write a.txt") {
            write_step("w1", "a.txt", "FROM-TUI")
        } else {
            Step::Text("plain")
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 6]);
    let daemon = daemon(&ws.root, &llm, &["--no-auto"]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let side = editor.prompt(&session, "/btw what now?").await;
    llm.wait_call(0).await;
    let mut tui = tui_on(&ws.root, &agent(&daemon, &session).await).await;
    tui.send(Effect::StartTurn("write a.txt".into()));
    let (_, dialog) = tui.escalation().await;
    barrier(&mut editor).await;
    assert!(
        !editor
            .held
            .iter()
            .any(|f| f["method"] == "session/request_permission"),
        "{:#?}",
        editor.held
    );
    tui.send(Effect::RespondEscalation(
        dialog,
        EscalationAnswer::AllowOnce,
    ));
    tui.turn_finished().await.unwrap();
    editor
        .notify("session/cancel", json!({"sessionId": session}))
        .await;
    assert_eq!(
        editor.answer(side).await["result"]["stopReason"],
        "cancelled"
    );
    let id = editor.prompt(&session, "next").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    tui.quit().await;
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// `/btw`, cancelled, then another `/btw`: the first's late end (its
/// cancelled side call's "cancelled", held in the daemon until the
/// second's side call is open) answers nothing, and the second is answered
/// with its own answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_btws_late_end_does_not_answer_the_next() {
    let ws = Workspace::new();
    let second_gate = Arc::new(Notify::new());
    let step = Step::Dynamic(Arc::new({
        let gate = Arc::clone(&second_gate);
        move |messages: &[meerkat_core::Message]| {
            if format!("{messages:?}").contains("the first question") {
                Step::Hang
            } else {
                Step::Gated(Arc::clone(&gate), Box::new(Step::Text("the second answer")))
            }
        }
    }));
    let llm = ScriptedLlmClient::new(vec![step; 4]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let local = daemon.local();
    let hold = local.hold_cancelled_btws().await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let first = editor.prompt(&session, "/btw the first question").await;
    llm.wait_call(0).await;
    editor
        .notify("session/cancel", json!({"sessionId": session}))
        .await;
    assert_eq!(
        editor.answer(first).await["result"]["stopReason"],
        "cancelled"
    );
    // The first's side call ended in the daemon; its answer is held.
    let second = editor.prompt(&session, "/btw the second question").await;
    llm.wait_call(1).await;
    assert_eq!(local.cancelled_btws(), 0, "the first's end is held");
    // The second's side call is open: the first's late end goes now, and
    // only then the second's answer.
    drop(hold);
    common::until(|| local.cancelled_btws() == 1).await;
    second_gate.notify_one();
    let second = editor.answer(second).await;
    assert_eq!(second["result"]["stopReason"], "end_turn", "{second}");
    assert_eq!(
        chunks(&editor.updates_of(&session, "agent_message_chunk")),
        "the second answer"
    );
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The model option value `value` of the options in `frame` (a
/// `session/new` answer, a `set_config_option` answer or an update).
fn model_value(options: &Value) -> Value {
    options
        .as_array()
        .and_then(|options| options.iter().find(|o| o["id"] == "model"))
        .map(|o| o["currentValue"].clone())
        .unwrap_or(Value::Null)
}

/// The model option set from the editor to another allowed model: the
/// conversation switches in place (a built-in endpoint's catalogued
/// model: the agent is not seated again), the answer and a
/// `config_option_update` carry the new value, and the next prompt runs
/// on that model, on the same agent, and streams its answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_set_from_the_editor_runs_the_next_prompt_on_it() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Text("on the first"),
        Step::Text("on the second"),
    ]);
    let builtin = format!("endpoints.anthropic.models=[\"{MODEL}\", \"claude-opus-4-8\"]");
    let daemon = daemon(&ws.root, &llm, &["--set", &builtin]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let opened = editor
        .call("session/new", json!({"cwd": ws.root, "mcpServers": []}))
        .await;
    let session = opened["result"]["sessionId"].as_str().unwrap().to_string();
    let options = &opened["result"]["configOptions"];
    assert_eq!(
        model_value(options),
        format!("anthropic:{MODEL}"),
        "{opened}"
    );
    let offered: Vec<&str> = options
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "model")
        .unwrap()["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap())
        .collect();
    assert!(
        offered.contains(&"anthropic:claude-opus-4-8"),
        "{offered:?}"
    );
    let id = editor.prompt(&session, "first").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    let name = agent(&daemon, &session).await;
    for (value, answer) in [("anthropic:claude-opus-4-8", "on the second")] {
        barrier(&mut editor).await;
        editor.held.clear();
        let set = editor
            .call(
                "session/set_config_option",
                json!({"sessionId": session, "configId": "model", "value": value}),
            )
            .await;
        assert_eq!(model_value(&set["result"]["configOptions"]), value, "{set}");
        // The update came before the answer: an editor that acts on the
        // answer never sees the change's own update after it.
        let told_at = editor
            .held
            .iter()
            .position(move |f| {
                f["params"]["update"]["sessionUpdate"] == "config_option_update"
                    && model_value(&f["params"]["update"]["configOptions"]) == value
            })
            .unwrap_or_else(|| panic!("no update before the answer: {:#?}", editor.updates()));
        let told = editor.held.remove(told_at);
        assert_eq!(told["params"]["sessionId"], session.as_str(), "{told}");
        let id = editor.prompt(&session, "next").await;
        assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
        assert_eq!(
            chunks(&editor.updates_of(&session, "agent_message_chunk")),
            answer
        );
        // The same agent, on the same conversation.
        assert_eq!(agent(&daemon, &session).await, name);
    }
    let models: Vec<String> = llm.recorded().into_iter().map(|r| r.model).collect();
    assert_eq!(models, [MODEL, "claude-opus-4-8"]);
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The session's agent moved to another conversation (a TUI's `/new` on
/// it): the editor is told that conversation's plan (none), its model
/// (the option as the daemon reads it now) and its usage at once: zero
/// for the new one, then its own once a call reports one, and the stored
/// figure when the agent goes back to the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_plan_model_and_usage_follow_the_agent_to_another_conversation() {
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![
        Step::Tool {
            id: "t1",
            name: "task_create",
            args: json!({"subject": "read the parser", "description": ""}),
        },
        Step::TextUsage("planned", 1234),
        Step::TextUsage("in the new one", 5678),
    ]);
    let allowed = format!("endpoints.anthropic.models=[\"{MODEL}\", \"claude-opus-4-8\"]");
    let daemon = daemon(&ws.root, &llm, &["--set", &allowed]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "plan it").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    // This conversation on another model, its plan and usage shown.
    let set = editor
        .call(
            "session/set_config_option",
            json!({"sessionId": session, "configId": "model", "value": "anthropic:claude-opus-4-8"}),
        )
        .await;
    assert_eq!(
        model_value(&set["result"]["configOptions"]),
        "anthropic:claude-opus-4-8",
        "{set}"
    );
    let planned = editor
        .take(|f| {
            f["params"]["update"]["sessionUpdate"] == "plan"
                && f["params"]["update"]["entries"]
                    .as_array()
                    .is_some_and(|e| !e.is_empty())
        })
        .await;
    assert_eq!(planned["params"]["sessionId"], session.as_str());
    // The last call's figure (the tool call's own came first).
    let before = editor
        .take(|f| {
            f["params"]["update"]["sessionUpdate"] == "usage_update"
                && f["params"]["update"]["used"].as_u64() >= Some(1234)
        })
        .await["params"]["update"]["used"]
        .as_u64()
        .unwrap();
    barrier(&mut editor).await;
    editor.held.clear();

    let name = agent(&daemon, &session).await;
    let mut tui = tui_on(&ws.root, &name).await;
    let conversation = |status: rkat_tui::daemon::protocol::Status| {
        status
            .agents
            .iter()
            .find(|row| row.name == name)
            .and_then(|row| row.session_id.clone())
            .unwrap()
    };
    let first = conversation(daemon.status().await);
    tui.send(Effect::NewSession);
    let empty = editor
        .take(|f| f["params"]["update"]["sessionUpdate"] == "plan")
        .await;
    assert_eq!(
        empty["params"]["sessionId"],
        session.as_str(),
        "the editor's id stays"
    );
    assert_eq!(empty["params"]["update"]["entries"], json!([]), "{empty}");
    let model = editor
        .take(|f| f["params"]["update"]["sessionUpdate"] == "config_option_update")
        .await;
    // The model as the daemon reads the new conversation's.
    let now = rkat_tui::client::remote::identity(
        &daemon.connect_bound().await,
        &daemon
            .status()
            .await
            .agents
            .iter()
            .find(|row| row.name == name)
            .and_then(|row| row.session_id.clone())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        model_value(&model["params"]["update"]["configOptions"]),
        format!("anthropic:{}", now.0),
        "{model}"
    );
    // Its usage at once: a new conversation is at zero (the editor no
    // longer shows the one it left) ...
    let zero = editor
        .take(|f| {
            f["params"]["update"]["sessionUpdate"] == "usage_update"
                && f["params"]["update"]["used"] == 0
        })
        .await;
    assert_eq!(zero["params"]["sessionId"], session.as_str());
    assert_eq!(zero["params"]["update"]["used"], 0, "{zero}");
    // ... and its own once a model call reports one.
    tui.send(Effect::StartTurn("go on".into()));
    assert_eq!(tui.turn_finished().await.unwrap().text, "in the new one");
    let after = editor
        .take(|f| {
            f["params"]["update"]["sessionUpdate"] == "usage_update"
                && f["params"]["update"]["used"].as_u64() > Some(0)
        })
        .await;
    assert_eq!(after["params"]["sessionId"], session.as_str());
    let after = after["params"]["update"]["used"].as_u64().unwrap();
    assert!(after >= 5678 && after != before, "{before} then {after}");
    // Back on the first conversation: its stored figure, before any call.
    tui.send(Effect::ResumeSession(first.to_string()));
    let back = editor
        .take(move |f| {
            f["params"]["update"]["sessionUpdate"] == "usage_update"
                && f["params"]["update"]["used"].as_u64() != Some(after)
        })
        .await;
    assert_eq!(back["params"]["update"]["used"], before, "{back}");
    tui.quit().await;
    let (status, _) = editor.close().await;
    assert!(status.success());
    daemon.stop().await;
}

/// The daemon's repair of a compaction refused for want of a runtime
/// placement (`daemon::placement`) seats the session's agent again: the
/// editor is told nothing of it, its session keeps its id, and its next
/// prompt streams its answer on the stream opened again after the repair.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_editor_s_agent_repaired_after_a_refused_compaction_streams_on() {
    use rkat_tui::daemon::placement::Stage;
    let ws = Workspace::new();
    let llm = ScriptedLlmClient::new(vec![Step::Text("before"), Step::Text("after")]);
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let id = editor.prompt(&session, "one").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    let name = agent(&daemon, &session).await;
    daemon.idle(&name).await;
    barrier(&mut editor).await;
    editor.held.clear();
    let local = daemon.local();
    let seated = local.core().conversations.seat_of(&name);
    assert!(local.refuse_compaction_for_test(
        &name,
        meerkat_core::memory::CompactionHandoffRefusal::RuntimeBindingAbsent,
        meerkat_core::event::CompactionPreservedHistoryFit::Unclassified,
    ));
    common::until(|| local.placement_for_test(&name) == Some(Stage::Repaired)).await;
    assert_eq!(local.core().conversations.seat_of(&name), seated + 1);
    let id = editor.prompt(&session, "two").await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    assert_eq!(
        chunks(&editor.updates_of(&session, "agent_message_chunk")),
        "after"
    );
    assert_eq!(agent(&daemon, &session).await, name);
    let (status, stderr) = editor.close().await;
    assert!(status.success());
    assert!(!stderr.contains("could not be opened again"), "{stderr}");
    daemon.stop().await;
}

/// A `session/load` of a history larger than the backlog's bound (made
/// small here) while the editor does not read: the replay waits with the
/// queue at most one message past the bound, and completes, every message
/// replayed, once the editor reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_load_larger_than_the_backlog_waits_for_the_editor() {
    const BOUND: usize = 16 * 1024;
    const TURNS: usize = 24;
    let ws = Workspace::new();
    let answer: &'static str = Box::leak(format!("{}.", "a".repeat(4096)).into_boxed_str());
    let llm = ScriptedLlmClient::new((0..TURNS).map(|_| Step::Text(answer)).collect());
    let daemon = daemon(&ws.root, &llm, &[]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let question = format!("{}?", "q".repeat(4096));
    for _ in 0..TURNS {
        let id = editor.prompt(&session, &question).await;
        assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    }
    let (status, _) = editor.close().await;
    assert!(status.success());

    let bound = BOUND.to_string();
    let mut again = Editor::spawn_with(
        &ws.root,
        &[],
        &[(rkat_tui::acp::rpc::TEST_BACKLOG_ENV, bound.as_str())],
    );
    again.initialize().await;
    again.pause_reading();
    let load = again
        .request(
            "session/load",
            json!({"sessionId": session, "cwd": ws.root, "mcpServers": []}),
        )
        .await;
    // About 200 kB to replay: the pipe (64 kB) fills, then the queue up to
    // the bound, and the replay waits.
    let waiting = rkat_tui::acp::rpc::TEST_WAIT_LINE;
    common::until(|| again.said().contains(waiting)).await;
    again.resume_reading();
    let loaded = again.answer(load).await;
    assert!(loaded.get("result").is_some(), "{loaded}");
    let users = again.updates_of(&session, "user_message_chunk").len();
    let agents = again.updates_of(&session, "agent_message_chunk").len();
    assert_eq!((users, agents), (TURNS, TURNS));
    let (status, said) = again.close().await;
    assert!(status.success());
    let queued: Vec<usize> = said
        .lines()
        .filter_map(|line| line.strip_prefix(waiting))
        .map(|n| n.trim().parse().unwrap())
        .collect();
    assert!(!queued.is_empty(), "{said}");
    // At each wait: at the bound, past it by one message's update at most.
    assert!(
        queued
            .iter()
            .all(|&n| (BOUND..BOUND + 8 * 1024).contains(&n)),
        "{queued:?}"
    );
    daemon.stop().await;
}

/// A skill called from the editor with a linked file: the skill's
/// arguments are the typed words (the file named, not its content), the
/// file's content is attached after the skill call's message, and a load
/// replays the call as it was typed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skill_call_from_the_editor_attaches_its_files_after_the_message() {
    let ws = Workspace::new();
    let listed = ws.sibling("claude-skills");
    let dir = listed.join("release-notes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\ndescription: Write the release notes.\nargument-hint: <version>\n---\n\nWrite the notes for $ARGUMENTS.\n",
    )
    .unwrap();
    std::fs::write(ws.root.join("notes.txt"), "ATTACHED-CONTENT\n").unwrap();
    let set = format!("skills.directories=[{:?}]", listed.display().to_string());
    let llm = ScriptedLlmClient::new(vec![Step::Text("noted")]);
    let daemon = daemon(&ws.root, &llm, &["--set", &set]).await;
    let mut editor = Editor::spawn(&ws.root, &[]);
    editor.initialize().await;
    let session = editor.new_session(&ws.root).await;
    let link = format!("file://{}/notes.txt", ws.root.display());
    let id = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [
                {"type": "text", "text": "/release-notes 2.1"},
                {"type": "resource_link", "uri": link, "name": "notes.txt"}
            ]}),
        )
        .await;
    assert_eq!(editor.answer(id).await["result"]["stopReason"], "end_turn");
    let user = llm.recorded()[0].user();
    let ends = user
        .find("---\n2.1 @notes.txt\n---")
        .unwrap_or_else(|| panic!("{user}"));
    let attached = user
        .find("ATTACHED-CONTENT")
        .unwrap_or_else(|| panic!("{user}"));
    assert!(attached > ends, "attached after the message: {user}");
    assert!(
        user.contains("The user called the skill `release-notes`"),
        "{user}"
    );
    let (status, _) = editor.close().await;
    assert!(status.success());
    let mut again = Editor::spawn(&ws.root, &[]);
    again.initialize().await;
    let loaded = again.open_stored("session/load", &session, &ws.root).await;
    assert!(loaded.get("result").is_some(), "{loaded}");
    assert_eq!(
        chunks(&again.updates_of(&session, "user_message_chunk")),
        "/release-notes 2.1 @notes.txt"
    );
    let (status, _) = again.close().await;
    assert!(status.success());
    daemon.stop().await;
}
