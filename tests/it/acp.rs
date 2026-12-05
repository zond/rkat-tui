//! `rkat-tui --acp` driven as an editor drives it: the real binary as a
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
}

impl Editor {
    /// `rkat-tui --acp` for the workspace `root` (its config directory the
    /// rig's), with `extra` arguments.
    fn spawn(root: &Path, extra: &[&str]) -> Self {
        let cfg = common::config_dir_for(root);
        let base = root.parent().unwrap();
        std::fs::create_dir_all(base.join("home")).unwrap();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_rkat-tui"));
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
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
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
        }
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
    assert_eq!(result["agentCapabilities"]["loadSession"], false, "{init}");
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
    let load = editor
        .call(
            "session/load",
            json!({"sessionId": session, "cwd": ws.root, "mcpServers": []}),
        )
        .await;
    assert_eq!(load["error"]["code"], -32601, "{load}");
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
    let row = status
        .agents
        .iter()
        .find(|row| row.name == session)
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
            name: session.clone(),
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
    daemon.idle(&session).await;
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
    assert!(session.starts_with("main-"), "{session}");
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
    for session in [&alpha, &beta] {
        assert!(
            status.agents.iter().any(|row| &row.name == session),
            "{status:?}"
        );
    }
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
    let row = status
        .agents
        .iter()
        .find(|row| row.name == session)
        .unwrap();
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
    daemon.idle(&session).await;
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
    let mut tui = tui_on(&ws.root, &session).await;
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
    daemon.idle(&session).await;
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
    let mut tui = tui_on(&ws.root, &session).await;
    tui.send(Effect::StartTurn("write a.txt".into()));
    let (_, dialog) = tui.escalation().await;
    tui.send(Effect::RespondEscalation(
        dialog,
        EscalationAnswer::AllowOnce,
    ));
    tui.turn_finished().await.unwrap();
    daemon.idle(&session).await;
    barrier(&mut editor).await;
    assert!(
        !editor
            .held
            .iter()
            .any(|f| f["method"] == "session/request_permission" || f["method"] == "session/update"),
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
    assert!(daemon.local().degrade_for_test(&session).await);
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
