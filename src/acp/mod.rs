//! `rkat-tui --acp`: the Agent Client Protocol (v1) on standard input and
//! output, for an editor (Zed and others) that runs the agent as its
//! subprocess. This process is one more client of the workspace's
//! `rkat-tui-mob` daemon, beside the TUI: each ACP session is a new agent
//! of the daemon, attached as a fresh TUI start gets one; the agent's tools
//! run in the daemon, behind its confinement and its approval gate.
//!
//! - [`wire`]: the line transport over standard input and output (and
//!   nothing else on standard output).
//! - [`rpc`]: JSON-RPC 2.0 over it: the editor's requests and
//!   notifications, this side's requests and their answers.
//! - [`schema`]: the protocol's messages this agent answers or sends,
//!   written here (the official SDK's schema crate turns on `serde_json`'s
//!   `preserve_order` for the whole build).
//! - [`daemon`]: finding or starting the daemon, attaching a session, and
//!   leaving at the end (the process model).
//! - [`session`]: one session's task: the prompt's turn, the agent's
//!   events streamed, the approval questions asked, the cancel.
//! - [`translate`], [`turn`], [`permission`], [`prompt`]: the pure parts:
//!   events to `session/update`s, when a turn is over and its stop reason,
//!   the dialog's options and answers, a prompt's content to text.
//!
//! Answered: `initialize`, `authenticate` (there is no method: the model
//! keys are the daemon's), `session/new`, `session/prompt` and the
//! `session/cancel` notification. Every other request is answered
//! method-not-found, and other notifications are ignored. The editor's file
//! system and terminal are never used, MCP servers it passes are ignored
//! (they would run unreviewed), and one process serves one workspace, in
//! as many sessions as the editor opens (each its own agent).

pub mod daemon;
pub mod permission;
pub mod prompt;
pub mod rpc;
pub mod schema;
pub mod session;
pub mod translate;
pub mod turn;
pub mod wire;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use tokio::sync::mpsc;

use crate::cli::Args;
use crate::client::launch::{self, Launch};
use crate::client::{SpawnPlan, remote};
use crate::error::TuiError;
use crate::paths::ProjectRoot;
use rpc::{Incoming, Peer, RpcError, code};
use schema::{
    AgentCapabilities, CancelNotification, Implementation, InitializeRequest, InitializeResponse,
    NewSessionRequest, NewSessionResponse, PromptCapabilities, PromptRequest, method,
};
use session::{Command, Session, Setup};

/// Why `rkat-tui --acp` ended other than at the editor's end of input.
#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    /// Reading the editor's input failed.
    #[error("the connection to the editor failed: {0}")]
    Connection(String),
    /// A second signal cut the leave short.
    #[error("{0} received twice: stopped without leaving the daemon in order")]
    Interrupted(&'static str),
}

/// A session the process serves.
struct Handle {
    commands: mpsc::UnboundedSender<Command>,
    leaving: daemon::Leaving,
    task: tokio::task::AbortHandle,
}

/// The workspace this process serves (the first session's).
struct Workspace {
    root: PathBuf,
    project_root: ProjectRoot,
    place: daemon::Place,
}

/// What the first sessions set up, once.
#[derive(Default)]
struct Setting {
    workspace: Option<Workspace>,
    daemon: Option<daemon::Daemon>,
    /// The process is leaving (set under this lock by [`leave`]): no
    /// session is set up any more, so none starts a daemon nobody leaves.
    closing: bool,
}

/// The process's state, shared by the protocol's handlers.
struct Shared {
    args: Args,
    detach: bool,
    initialized: AtomicBool,
    /// Held while a session is set up (sessions are set up one at a time).
    setting: tokio::sync::Mutex<Setting>,
    /// The sessions, by their ACP id (the agent's name).
    sessions: parking_lot::Mutex<HashMap<String, Handle>>,
    /// The pid of a daemon this process started as its child (0: none),
    /// told to stop when a second signal cuts the leave short.
    child: std::sync::atomic::AtomicU32,
}

/// An error answer with `code` and `message`.
fn refusal(code: i64, message: impl Into<String>) -> RpcError {
    RpcError::new(code, message)
}

/// What this agent offers, honestly: protocol version 1 (whatever the
/// client asked for: it is the only one), no `session/load`, prompts of
/// text, resource links and embedded text resources (no image, no audio),
/// no authentication method, no MCP transports (the editor's servers are
/// not used).
fn initialize_response() -> InitializeResponse {
    InitializeResponse {
        protocol_version: schema::PROTOCOL_VERSION,
        agent_capabilities: AgentCapabilities {
            load_session: false,
            prompt_capabilities: PromptCapabilities {
                image: false,
                audio: false,
                embedded_context: true,
            },
            mcp_capabilities: None,
        },
        agent_info: Some(Implementation {
            name: "rkat-tui".to_string(),
            title: Some("rkat-tui".to_string()),
            version: crate::BUILD.to_string(),
        }),
        auth_methods: Vec::new(),
    }
}

/// Log to standard error only (standard output is the protocol's).
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}

impl Shared {
    /// The workspace `cwd` resolves to, set up for the first session; a
    /// later session of another workspace is refused.
    fn workspace<'a>(
        &self,
        setting: &'a mut Setting,
        cwd: &std::path::Path,
    ) -> Result<&'a Workspace, RpcError> {
        if !cwd.is_absolute() {
            return Err(refusal(
                code::INVALID_PARAMS,
                format!("cwd must be an absolute path, not {}", cwd.display()),
            ));
        }
        let mut args = self.args.clone();
        args.context_root = Some(cwd.to_path_buf());
        let layers = crate::bootstrap::read_layers(&args).map_err(|err| {
            refusal(
                code::INVALID_PARAMS,
                format!("the workspace of {} cannot be used: {err}", cwd.display()),
            )
        })?;
        let scope = layers.scope;
        if let Some(served) = &setting.workspace {
            if served.root != scope.context_root {
                return Err(refusal(
                    code::INVALID_PARAMS,
                    format!(
                        "this rkat-tui --acp serves the workspace {}; {} is another workspace (one process serves one workspace: start another agent for it)",
                        served.root.display(),
                        scope.context_root.display()
                    ),
                ));
            }
        } else {
            let files = {
                let files = crate::daemon::endpoint::candidates(&scope.context_root);
                if files.is_empty() {
                    vec![
                        crate::daemon::endpoint_file(&scope.context_root)
                            .map_err(|err| refusal(code::INTERNAL_ERROR, err.to_string()))?,
                    ]
                } else {
                    files
                }
            };
            let place = daemon::Place {
                files,
                spawn: SpawnPlan {
                    program: launch::daemon_program(),
                    argv: launch::daemon_argv(&args, &scope.context_root),
                    log: launch::daemon_log(&scope.realm_root()),
                },
                launch: if self.detach {
                    Launch::Detached
                } else {
                    Launch::Child
                },
                start_timeout: launch::START_TIMEOUT,
            };
            setting.workspace = Some(Workspace {
                root: scope.context_root.clone(),
                project_root: scope.project_root,
                place,
            });
        }
        setting
            .workspace
            .as_ref()
            .ok_or_else(|| refusal(code::INTERNAL_ERROR, "the workspace was not set up"))
    }

    /// `session/new`: a new agent of the workspace's daemon (reached, or
    /// started, for the first session), its stream open.
    async fn new_session(
        self: &Arc<Self>,
        request: NewSessionRequest,
        peer: Peer,
    ) -> Result<NewSessionResponse, RpcError> {
        if !self.initialized.load(Ordering::SeqCst) {
            return Err(refusal(
                code::INVALID_REQUEST,
                "call initialize before session/new",
            ));
        }
        if !request.mcp_servers.is_empty() {
            let names: Vec<String> = request
                .mcp_servers
                .iter()
                .map(|server| {
                    server
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("unnamed")
                        .to_string()
                })
                .collect();
            eprintln!(
                "rkat-tui: ignoring the {} MCP server(s) the editor passed ({}): they would run unreviewed; configure MCP servers in tui.toml or .mcp.json instead",
                names.len(),
                names.join(", ")
            );
        }
        if request.system_prompt.is_some() {
            eprintln!("rkat-tui: ignoring the editor's system prompt (not offered)");
        }
        if !request.additional_directories.is_empty() {
            eprintln!(
                "rkat-tui: ignoring the editor's additional directories (not offered): the agent works in its workspace"
            );
        }
        let mut setting = self.setting.lock().await;
        // The process is leaving: a daemon started now would be left by
        // nobody.
        if setting.closing {
            return Err(refusal(
                code::INTERNAL_ERROR,
                "this agent is shutting down (the editor's connection ended)",
            ));
        }
        let (place, root, project_root) = {
            let workspace = self.workspace(&mut setting, &request.cwd)?;
            (
                workspace.place.clone(),
                workspace.root.clone(),
                workspace.project_root.clone(),
            )
        };
        if setting.daemon.is_none() {
            let reached = daemon::Daemon::reach(place).await.map_err(|err| {
                refusal(
                    code::INTERNAL_ERROR,
                    format!("the workspace daemon could not be reached or started: {err}"),
                )
            })?;
            if let Some(pid) = reached.child() {
                self.child.store(pid, Ordering::SeqCst);
            }
            setting.daemon = Some(reached);
        }
        let Some(daemon) = setting.daemon.as_mut() else {
            return Err(refusal(code::INTERNAL_ERROR, "no daemon"));
        };
        let attached = daemon.attach().await.map_err(|err| {
            refusal(
                code::INTERNAL_ERROR,
                format!("the workspace daemon refused a new agent: {err}"),
            )
        })?;
        let daemon::Attached {
            connection,
            notes,
            owner,
        } = attached;
        let connection = Arc::new(connection);
        let opened = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            connection
                .call(
                    crate::daemon::protocol::engine::INITIALIZE,
                    serde_json::json!({}),
                )
                .await?;
            let session = connection
                .session()
                .cloned()
                .ok_or(crate::client::ClientError::NoSession)?;
            let stream = remote::open_stream(&connection, None).await?;
            Ok::<_, crate::client::ClientError>((session, stream))
        })
        .await
        .unwrap_or(Err(crate::client::ClientError::Timeout(
            "opening the agent's stream",
        )));
        let leaving = daemon::Leaving {
            connection: Arc::clone(&connection),
            owner,
        };
        let (session, stream) = match opened {
            Ok(opened) => opened,
            Err(err) => {
                // The agent seated for it is left as a quit leaves it.
                drop(setting);
                let said = daemon::depart_one(&leaving, self.detach).await;
                eprintln!("rkat-tui: {said}");
                return Err(refusal(
                    code::INTERNAL_ERROR,
                    format!("the new agent's conversation could not be followed: {err}"),
                ));
            }
        };
        let agent = connection.agent().to_string();
        let (session, commands, open) = Session::new(Setup {
            id: agent.clone(),
            peer: peer.clone(),
            daemon: Arc::clone(&connection),
            notes,
            stream,
            session,
            workspace: root,
            root: project_root,
        });
        let run = tokio::spawn(session.run());
        let task = run.abort_handle();
        // A task that panics or ends early answers what it left open.
        tokio::spawn(session::watch(run, open, peer, agent.clone()));
        self.sessions.lock().insert(
            agent.clone(),
            Handle {
                commands,
                leaving,
                task,
            },
        );
        eprintln!("rkat-tui: session {agent}: a new agent of the workspace daemon");
        Ok(NewSessionResponse { session_id: agent })
    }

    /// Hand `command` to session `id`; whether there is one.
    fn to_session(&self, id: &str, command: Command) -> bool {
        self.sessions
            .lock()
            .get(id)
            .is_some_and(|handle| handle.commands.send(command).is_ok())
    }
}

/// How the editor's connection ended.
enum End {
    /// Standard input ended.
    Eof,
    /// A signal asked this process to end.
    Signal(&'static str),
    /// The connection failed.
    Failed(String),
}

/// The first of SIGTERM, SIGINT and SIGHUP (an editor that quits may send
/// any of them), as its name; never, where they cannot be listened for.
async fn ended_by_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let listen = |kind| signal(kind).ok();
        let (mut term, mut int, mut hup) = (
            listen(SignalKind::terminate()),
            listen(SignalKind::interrupt()),
            listen(SignalKind::hangup()),
        );
        async fn wait(signal: &mut Option<tokio::signal::unix::Signal>) {
            match signal {
                Some(signal) => {
                    signal.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        }
        tokio::select! {
            () = wait(&mut term) => "SIGTERM",
            () = wait(&mut int) => "SIGINT",
            () = wait(&mut hup) => "SIGHUP",
        }
    }
    #[cfg(not(unix))]
    {
        std::future::pending::<&'static str>().await
    }
}

/// Serve the editor on standard input and output until it closes the
/// connection (or a signal ends this process), then leave the daemon as
/// the process model says ([`daemon::depart`]).
///
/// # Errors
///
/// [`TuiError::Acp`] when the connection to the editor failed.
pub async fn run(args: Args) -> Result<(), TuiError> {
    init_logging();
    let shared = Arc::new(Shared {
        detach: args.detach,
        args,
        initialized: AtomicBool::new(false),
        setting: tokio::sync::Mutex::new(Setting::default()),
        sessions: parking_lot::Mutex::new(HashMap::new()),
        child: std::sync::atomic::AtomicU32::new(0),
    });
    let (out, lines) = mpsc::unbounded_channel();
    let mut rpc = rpc::Rpc::new(wire::incoming(std::io::stdin()), out);
    let peer = rpc.peer();
    let writer = tokio::spawn(wire::writer(lines, tokio::io::stdout(), peer.backlog()));
    let served = async {
        loop {
            match rpc.next().await {
                Ok(Some(incoming)) => shared.dispatch(incoming, &peer),
                Ok(None) => return End::Eof,
                Err(err) => return End::Failed(err.to_string()),
            }
        }
    };
    let end = tokio::select! {
        end = served => end,
        signal = ended_by_signal() => End::Signal(signal),
    };
    match &end {
        End::Eof => eprintln!("rkat-tui: the editor closed the connection"),
        End::Signal(signal) => eprintln!("rkat-tui: {signal} received"),
        End::Failed(why) => eprintln!("rkat-tui: the connection to the editor failed: {why}"),
    }
    // A second signal while leaving ends the process at once: a daemon this
    // process started is told to stop (SIGTERM: it keeps its agents for the
    // next start) and not waited for.
    let cut = tokio::select! {
        () = leave(&shared) => None,
        signal = ended_by_signal() => Some(signal),
    };
    if let Some(signal) = cut {
        let child = shared.child.load(Ordering::SeqCst);
        if child != 0 {
            daemon::signal(child, false);
            eprintln!(
                "rkat-tui: {signal} again while leaving: stopping now; the daemon this process started (pid {child}) was told to stop (SIGTERM) and is not waited for"
            );
        } else {
            eprintln!("rkat-tui: {signal} again while leaving: stopping now");
        }
        return Err(AcpError::Interrupted(signal).into());
    }
    // What is still queued for the editor goes out (if it still reads).
    drop((rpc, peer));
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), writer).await;
    match end {
        End::Eof | End::Signal(_) => Ok(()),
        End::Failed(why) => Err(AcpError::Connection(why).into()),
    }
}

/// The params of `method` as `T`, or the `-32602` that says why not.
fn params<T: serde::de::DeserializeOwned>(method: &str, params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|err| RpcError::invalid_params(format!("{method}: invalid params: {err}")))
}

impl Shared {
    /// Handle one of the editor's requests or notifications. Nothing here
    /// waits: `session/new` runs in a task of its own, a prompt and a
    /// cancel go to their session's task.
    fn dispatch(self: &Arc<Self>, incoming: Incoming, peer: &Peer) {
        match incoming {
            Incoming::Request {
                id,
                method,
                params: raw,
            } => match method.as_str() {
                method::INITIALIZE => {
                    let answer = params::<InitializeRequest>(&method, raw).map(|request| {
                        self.initialized.store(true, Ordering::SeqCst);
                        tracing::info!(client = ?request.client_info, version = request.protocol_version, "initialize");
                        initialize_response()
                    });
                    peer.respond_with(&id, answer);
                }
                method::AUTHENTICATE => {
                    let refused = params::<schema::AuthenticateRequest>(&method, raw).and_then(
                        |request| {
                            Err::<Value, _>(RpcError::invalid_params(format!(
                                "this agent offers no authentication method ({} is none of its): its model keys are the workspace daemon's (its environment and tui.toml)",
                                request.method_id
                            )))
                        },
                    );
                    peer.respond(&id, refused);
                }
                method::SESSION_NEW => match params::<NewSessionRequest>(&method, raw) {
                    Ok(request) => {
                        // Reaching or starting the daemon takes a while.
                        let shared = Arc::clone(self);
                        let peer = peer.clone();
                        tokio::spawn(async move {
                            let answer = shared.new_session(request, peer.clone()).await;
                            peer.respond_with(&id, answer);
                        });
                    }
                    Err(err) => peer.respond(&id, Err(err)),
                },
                method::SESSION_PROMPT => match params::<PromptRequest>(&method, raw) {
                    Ok(request) => {
                        let command = Command::Prompt {
                            blocks: request.prompt,
                            id: id.clone(),
                        };
                        if !self.to_session(&request.session_id, command) {
                            peer.respond(
                                &id,
                                Err(RpcError::session_not_found(&request.session_id)),
                            );
                        }
                    }
                    Err(err) => peer.respond(&id, Err(err)),
                },
                _ => peer.respond(
                    &id,
                    Err(RpcError::new(code::METHOD_NOT_FOUND, "Method not found")),
                ),
            },
            Incoming::Notification {
                method,
                params: raw,
            } => {
                if method == method::SESSION_CANCEL {
                    match params::<CancelNotification>(&method, raw) {
                        Ok(cancel) => {
                            if !self.to_session(&cancel.session_id, Command::Cancel) {
                                tracing::info!(session = %cancel.session_id, "session/cancel for no session of this process");
                            }
                        }
                        Err(err) => tracing::info!(%err, "an unreadable session/cancel"),
                    }
                }
                // Every other notification (`$/cancel_request` included:
                // nothing here runs a request long enough) is ignored.
            }
        }
    }
}

/// Leave the daemon as the process model says, and stop the sessions.
async fn leave(shared: &Arc<Shared>) {
    // A session being set up finishes first (its agent is then left too).
    let mut setting = shared.setting.lock().await;
    // From now on no session is set up (it would start a daemon nobody
    // leaves).
    setting.closing = true;
    let handles: Vec<Handle> = shared.sessions.lock().drain().map(|(_, h)| h).collect();
    let leavings = handles.iter().map(|h| h.leaving.clone()).collect();
    for line in daemon::depart(setting.daemon.take(), leavings, shared.detach).await {
        eprintln!("rkat-tui: {line}");
    }
    for handle in handles {
        handle.task.abort();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use clap::Parser as _;

    /// A `session/new` that gets the setup lock after the leave began is
    /// refused before it resolves a workspace or reaches a daemon: no
    /// daemon is started that nobody would leave.
    #[tokio::test]
    async fn a_session_new_racing_end_of_input_starts_no_daemon() {
        let shared = Arc::new(Shared {
            detach: false,
            args: Args::try_parse_from(["rkat-tui", "--acp"]).unwrap(),
            initialized: AtomicBool::new(true),
            setting: tokio::sync::Mutex::new(Setting::default()),
            sessions: parking_lot::Mutex::new(HashMap::new()),
            child: std::sync::atomic::AtomicU32::new(0),
        });
        leave(&shared).await;
        let (out, _written) = mpsc::unbounded_channel();
        let peer = rpc::Rpc::new(futures::stream::empty(), out).peer();
        let request: NewSessionRequest = serde_json::from_value(serde_json::json!({
            "cwd": "/nonexistent/workspace", "mcpServers": []
        }))
        .unwrap();
        let refused = shared.new_session(request, peer).await.unwrap_err();
        assert!(refused.message.contains("shutting down"), "{refused}");
        let setting = shared.setting.lock().await;
        assert!(setting.daemon.is_none() && setting.workspace.is_none());
    }
}
