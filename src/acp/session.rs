//! One ACP session: one agent of the workspace's daemon, attached for it
//! (as a fresh TUI start gets one), followed on its own connection.
//!
//! A task of its own ([`Session::run`]) holds the connection's
//! notifications and the prompt's turn. The protocol's handlers send it
//! [`Command`]s; it sends the editor `session/update`s and
//! `session/request_permission`s, and answers the prompt when the turn is
//! over ([`super::turn`]). Runs nobody prompted from this session (a peer's
//! message, a schedule) are not streamed: with no prompt open, the agent's
//! events and approval questions are left to the other clients.
//!
//! The agent's events are taken from every stream of this connection (it
//! opens only the agent's own), each once by its `{epoch, seq}`
//! ([`Mark`]): a stream that ends (a reseat, a reload) is opened again from
//! the last event taken, so a turn never loses its end to a reopen; and
//! should it all the same, the daemon's idle notice settles it
//! ([`OnIdle::Grace`]). While the editor does not read what is queued for
//! it ([`super::rpc::MAX_BACKLOG_BYTES`]), the session takes no more of
//! the daemon's notifications, so what is serialized and queued for the
//! editor stays bounded. The notifications themselves are not: the
//! client transport keeps reading them into its unbounded channel, where
//! they wait unserialized (for as long as a live turn runs while the
//! editor stalls) until the session takes them again.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use meerkat_contracts::WireDecisionPhase;
use meerkat_core::lifecycle::InputId;
use meerkat_core::{AgentEvent, EventEnvelope, SessionId};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::rpc::{Backlog, Peer, RequestError, RpcError, code};
use super::schema::{
    AvailableCommand, AvailableCommandsUpdate, ConfigOptionUpdate, ContentBlock, ContentChunk,
    CurrentModeUpdate, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SessionConfigOption, SessionModeState, SessionNotification,
    SessionUpdate, SetSessionConfigOptionResponse, StopReason, ToolCallLocation, ToolCallStatus,
    UsageUpdate, method as acp,
};
use super::translate::Translator;
use super::turn::{Answer, OnIdle, RunEnd, Stale};
use crate::approval::escalation::RecordedPrompt;
use crate::approval::mode::PermissionMode;
use crate::client::approvals::{Approvals, Change, decision_params};
use crate::client::catchup::Mark;
use crate::client::push::Push;
use crate::client::transport::{Connection, Notification};
use crate::client::{ClientError, remote};
use crate::daemon::protocol::{self, method};
use crate::paths::ProjectRoot;

/// How long a daemon call of the session may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a cancelled turn's run may take to stop: then it is cancelled
/// at once; after as long again the prompt is answered `cancelled` (when
/// its input is known taken back or read).
pub const INTERRUPT_DEADLINE: Duration = Duration::from_secs(10);

/// How long after the daemon's idle notice a turn waits for its end event
/// before it is settled without it.
pub const IDLE_GRACE: Duration = Duration::from_secs(2);

/// The daemon id the session's stream cursor is kept under (one daemon per
/// connection: any fixed name does).
const DAEMON: &str = "acp";

/// How a prompt's send went.
#[derive(Debug)]
pub enum Sent {
    /// The daemon admitted it, as this input (`None`: it named none).
    Admitted(Option<InputId>),
    /// The prompt's content was refused before it was sent.
    Refused(RpcError),
    /// The daemon reloaded the agent and turned the prompt back: its text,
    /// to send again once the agent's stream is open again.
    Reloaded(String),
    /// It was not sent.
    Failed(String),
    /// It is `/btw <question>`: the daemon answers it, nothing is sent to
    /// the agent ([`super::commands::Editor::Btw`]).
    Btw(String),
}

/// What the session shows of its agent beside the turns: the daemon's
/// permission mode, the agent's model and the daemon's endpoints
/// ([`describe`]).
#[derive(Debug, Clone, Default)]
pub struct Described {
    pub mode: PermissionMode,
    /// The configured endpoint (else the provider) and the model the
    /// conversation runs on, and the engine's provider.
    pub model: Option<(String, String, String)>,
    pub endpoints: Vec<protocol::EndpointInfo>,
}

impl Described {
    /// The model as a reference (`endpoint:model`).
    #[must_use]
    pub fn reference(&self) -> Option<String> {
        self.model
            .as_ref()
            .map(|(endpoint, model, _)| super::options::model_reference(endpoint, model))
    }

    #[must_use]
    pub fn modes(&self) -> SessionModeState {
        super::options::modes(self.mode)
    }

    #[must_use]
    pub fn options(&self) -> Vec<SessionConfigOption> {
        super::options::config_options(self.mode, self.reference().as_deref(), &self.endpoints)
    }
}

/// What the daemon says of the agent behind `daemon` on `session`: the
/// mode (`rkat/report`), the model (`events/snapshot`, `rkat/endpoint`)
/// and the endpoints (`rkat/endpoints`). What does not answer is left out
/// (the default mode, no model, no endpoints), said on standard error.
pub async fn describe(daemon: &Connection, session: &SessionId) -> Described {
    let bounded = ClientError::Timeout;
    let report = tokio::time::timeout(
        CALL_TIMEOUT,
        remote::call::<method::Report>(daemon, &protocol::Empty {}),
    )
    .await
    .unwrap_or(Err(bounded("reading the permission mode")));
    let identity = tokio::time::timeout(CALL_TIMEOUT, async {
        let (model, provider) = remote::identity(daemon, session).await?;
        let endpoint = remote::session_endpoint(daemon, session).await?;
        Ok::<_, ClientError>((
            endpoint.unwrap_or_else(|| provider.clone()),
            model,
            provider,
        ))
    })
    .await
    .unwrap_or(Err(bounded("reading the model")));
    let endpoints = tokio::time::timeout(
        CALL_TIMEOUT,
        remote::call::<method::Endpoints>(daemon, &protocol::Empty {}),
    )
    .await
    .unwrap_or(Err(bounded("reading the endpoints")));
    let mut described = Described::default();
    match report {
        Ok(report) => described.mode = report.mode.mode,
        Err(err) => eprintln!("rk: the permission mode was not read: {err}"),
    }
    match identity {
        Ok(model) => described.model = Some(model),
        Err(err) => eprintln!("rk: the agent's model was not read: {err}"),
    }
    match endpoints {
        Ok(list) => described.endpoints = list.endpoints,
        Err(err) => eprintln!("rk: the daemon's endpoints were not read: {err}"),
    }
    described
}

/// What the protocol's handlers, and the session's own tasks, tell it.
#[derive(Debug)]
pub enum Command {
    /// `session/prompt`, request `id`.
    Prompt {
        blocks: Vec<ContentBlock>,
        id: Value,
    },
    /// `session/cancel`.
    Cancel,
    /// The prompt's send was answered.
    Sent(Sent),
    /// The interrupt was answered.
    Interrupted(Result<protocol::Interrupted, String>),
    /// The editor answered the permission question of dialog `local`.
    Answered {
        local: u64,
        outcome: Result<RequestPermissionOutcome, String>,
    },
    /// The agent's stream was opened again.
    Reopened(Result<String, String>),
    /// The answer to the session's setup went out: its commands, plan
    /// and usage follow.
    Started,
    /// The conversation's tasks were read.
    Tasks(Result<Vec<meerkat_tools::builtin::types::Task>, String>),
    /// The context of the conversation `session` was read: its tokens,
    /// `None` when it has made no model call yet.
    Context {
        session: SessionId,
        tokens: Option<u64>,
    },
    /// The skills were read: the commands to offer.
    Offered(Vec<AvailableCommand>),
    /// The agent was described again on its conversation `session` (after
    /// a switch or a model change); `answer`: the
    /// `session/set_config_option` of the model to answer once the editor
    /// was told.
    Described {
        session: SessionId,
        described: Described,
        answer: Option<Value>,
    },
    /// `session/set_mode` (`options`: `session/set_config_option`, which
    /// answers every option), request `id`.
    SetMode {
        id: Value,
        mode: String,
        options: bool,
    },
    /// `session/set_config_option` of the model, request `id`.
    SetModel { id: Value, value: String },
    /// The daemon answered a mode change (`id`: the request to answer).
    ModeSet {
        id: Value,
        options: bool,
        result: Result<PermissionMode, String>,
    },
    /// The daemon answered a model change.
    ModelSet {
        id: Value,
        result: Result<bool, String>,
    },
    /// What a file held before the write call `call` asks about.
    Before {
        call: String,
        path: PathBuf,
        before: super::diff::Before,
        new: String,
    },
    /// The daemon answered `/btw`.
    BtwAnswered {
        /// The `/btw`'s number ([`protocol::BtwParams::id`]).
        id: u64,
        answer: Result<String, String>,
    },
}

/// What of a session is open towards the editor, for whoever must answer
/// it when the session's task ends early ([`super::Shared`]'s watcher).
#[derive(Debug, Default)]
pub struct Open {
    /// The open `session/prompt`'s request id.
    pub prompt: Option<Value>,
    /// The open `session/request_permission`s' request ids.
    pub questions: Vec<u64>,
    /// Its daemon connection is gone: nothing reaches its agent any more.
    pub gone: bool,
    /// The conversation it streams now (its agent's: another client may
    /// have moved it since the session opened).
    pub conversation: Option<SessionId>,
}

/// The open `session/prompt`.
struct Turn {
    /// The `session/prompt` request to answer.
    id: Value,
    /// The input the prompt's send was admitted as.
    input: Option<InputId>,
    /// The daemon admitted the prompt (with or without naming its input).
    admitted: bool,
    /// The send is not answered yet.
    sending: bool,
    /// The prompt's text, waiting to be sent again after a reload.
    resend: Option<String>,
    /// It was sent again once already.
    resent: bool,
    /// The runs its turn saw and how the last ended.
    answer: Answer,
    /// `session/cancel` came: when the interrupt gives up waiting next,
    /// and whether it was made hard already.
    cancel: Option<(Instant, bool)>,
    /// The interrupt said the prompt's input was taken back, or read.
    input_settled: bool,
    /// The daemon said the agent is idle while the turn's end was not seen:
    /// when the turn settles without it.
    grace: Option<Instant>,
    /// It is a `/btw` the daemon answers (its number): no run of the
    /// agent is the turn's.
    side: Option<u64>,
}

/// A permission question the editor holds.
struct Ask {
    prompt: RecordedPrompt,
    /// The id of the `session/request_permission` asking it.
    request: u64,
    /// The card the question introduced for its call and closes itself (a
    /// helper's call, or one the stream had not shown).
    own_card: Option<String>,
}

/// Which call card a question is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: String,
    /// The card is introduced by the question (no card of it exists yet).
    pub introduce: bool,
    /// The question closes the card itself when its decision ends (the
    /// stream will not: a helper's call).
    pub own: bool,
}

/// The card question `local` about `prompt` goes on: the agent's own call
/// by its id; without an id the newest open call of the tool; a helper's
/// call (its id is the helper's, never on this stream) a card of its own,
/// never its parent's.
#[must_use]
pub fn card_for(prompt: &RecordedPrompt, translator: &Translator, local: u64) -> Card {
    if let Some(helper) = &prompt.agent {
        let id = match &prompt.tool_use_id {
            Some(call) => format!("helper-{helper}-{call}"),
            None => format!("helper-{helper}-approval-{local}"),
        };
        return Card {
            introduce: !translator.knows(&id),
            id,
            own: true,
        };
    }
    match &prompt.tool_use_id {
        Some(call) => Card {
            id: call.clone(),
            introduce: !translator.knows(call),
            own: false,
        },
        None => match translator.open_call_named(&prompt.tool) {
            Some(call) => Card {
                id: call,
                introduce: false,
                own: false,
            },
            None => Card {
                id: format!("approval-{local}"),
                introduce: true,
                own: true,
            },
        },
    }
}

/// The session's state, run as one task.
pub struct Session {
    /// Its ACP id (the id of the conversation it was opened on).
    id: String,
    peer: Peer,
    backlog: Arc<Backlog>,
    daemon: Arc<Connection>,
    notes: Option<mpsc::UnboundedReceiver<Notification>>,
    commands: mpsc::UnboundedReceiver<Command>,
    tx: mpsc::UnboundedSender<Command>,
    /// The agent's conversation and its stream.
    session: SessionId,
    stream: String,
    /// The last event taken.
    mark: Mark,
    workspace: PathBuf,
    root: ProjectRoot,
    translator: Translator,
    approvals: Approvals,
    asks: HashMap<u64, Ask>,
    turn: Option<Turn>,
    /// Runs an earlier prompt left open.
    stale: Stale,
    /// What is open towards the editor.
    open: Arc<Mutex<Open>>,
    /// Why the daemon's connection is gone, once it is.
    gone: Option<String>,
    /// The mode, model and endpoints as the editor was last told.
    described: Described,
    /// The realm config (the models' context windows), when it was read.
    config: Option<Arc<meerkat_core::Config>>,
    /// The last usage sent.
    usage: Option<UsageUpdate>,
    /// The context's tokens as last read.
    context: Option<u64>,
    /// The mode this session asked the daemon for and is not answered
    /// yet: its push is this session's own change, told with the answer.
    pending_mode: Option<PermissionMode>,
    /// The daemon is seating the agent again to repair a refused
    /// compaction ([`protocol::CompactionRefusal::Repairing`]).
    repairing: bool,
}

/// What a session needs to start.
pub struct Setup {
    pub id: String,
    pub peer: Peer,
    pub daemon: Arc<Connection>,
    pub notes: mpsc::UnboundedReceiver<Notification>,
    pub stream: String,
    pub session: SessionId,
    pub workspace: PathBuf,
    pub root: ProjectRoot,
    pub described: Described,
    pub config: Option<Arc<meerkat_core::Config>>,
}

/// The `/btw` numbers of this process ([`protocol::BtwParams::id`]).
fn next_btw() -> u64 {
    static BTW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    BTW.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Session {
    /// The session over `setup`, where to send it commands, and what of it
    /// is open towards the editor.
    #[must_use]
    pub fn new(setup: Setup) -> (Self, mpsc::UnboundedSender<Command>, Arc<Mutex<Open>>) {
        let (tx, commands) = mpsc::unbounded_channel();
        let open = Arc::new(Mutex::new(Open {
            conversation: Some(setup.session.clone()),
            ..Open::default()
        }));
        let session = Self {
            id: setup.id,
            backlog: setup.peer.backlog(),
            peer: setup.peer,
            daemon: setup.daemon,
            notes: Some(setup.notes),
            commands,
            tx: tx.clone(),
            mark: Mark::rendered(&setup.session.to_string(), 0),
            session: setup.session,
            stream: setup.stream,
            workspace: setup.workspace,
            root: setup.root,
            translator: Translator::default(),
            approvals: Approvals::default(),
            asks: HashMap::new(),
            turn: None,
            stale: Stale::default(),
            open: Arc::clone(&open),
            gone: None,
            described: setup.described,
            config: setup.config,
            usage: None,
            context: None,
            pending_mode: None,
            repairing: false,
        };
        (session, tx, open)
    }

    /// Serve the session until the process leaves the daemon (its task is
    /// aborted then).
    pub async fn run(mut self) {
        loop {
            let deadline = self.turn.as_ref().and_then(|turn| {
                [turn.cancel.map(|(at, _)| at), turn.grace]
                    .into_iter()
                    .flatten()
                    .min()
            });
            // The editor reads too slowly: no more of the daemon's events
            // until it caught up.
            let paused = self.backlog.over();
            let backlog = Arc::clone(&self.backlog);
            tokio::select! {
                note = async {
                    match self.notes.as_mut() {
                        Some(notes) if !paused => notes.recv().await,
                        _ => std::future::pending().await,
                    }
                } => match note {
                    Some(note) => self.on_note(note),
                    None => self.on_gone(),
                },
                () = async {
                    if paused {
                        backlog.drained().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                command = self.commands.recv() => match command {
                    Some(command) => self.on_command(command),
                    // Never: the session holds a sender itself.
                    None => break,
                },
                () = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => self.on_deadline(),
            }
        }
    }

    fn update(&self, update: SessionUpdate) {
        self.peer.notify(
            acp::SESSION_UPDATE,
            &SessionNotification {
                session_id: self.id.clone(),
                update,
            },
        );
    }

    /// Publish what is open towards the editor.
    fn sync_open(&self) {
        let mut open = self.open.lock();
        open.prompt = self.turn.as_ref().map(|turn| turn.id.clone());
        open.questions = self.asks.values().map(|ask| ask.request).collect();
        open.gone = self.gone.is_some();
        open.conversation = Some(self.session.clone());
    }

    fn on_command(&mut self, command: Command) {
        match command {
            Command::Prompt { blocks, id } => self.prompt(blocks, id),
            Command::Cancel => self.cancel(),
            Command::Sent(sent) => self.sent(sent),
            Command::Interrupted(answer) => self.interrupted(answer),
            Command::Answered { local, outcome } => self.answered(local, outcome),
            Command::Reopened(Ok(stream)) => {
                self.stream = stream;
                self.send_again();
            }
            Command::Reopened(Err(why)) => {
                eprintln!("rk: the agent's event stream could not be opened again: {why}");
                if let Some(turn) = self.turn.as_ref()
                    && turn.resend.is_some()
                {
                    self.finish(Err(RpcError::internal(format!(
                        "the agent was reloaded and its event stream could not be opened again ({why}); send the prompt again"
                    ))));
                }
            }
            Command::Started => {
                self.offer_commands();
                self.read_tasks();
                self.read_context();
            }
            Command::Tasks(Ok(tasks)) => {
                self.update(SessionUpdate::Plan(super::options::plan(&tasks)));
            }
            Command::Tasks(Err(why)) => {
                eprintln!("rk: the conversation's tasks were not read: {why}");
            }
            // A conversation with no model call yet (a new one) is at
            // zero, so the editor stops showing the one it left; a read of
            // a conversation the agent has left since is dropped, and so
            // is one a model call's push overtook.
            Command::Context { session, tokens }
                if session == self.session && self.context.is_none() =>
            {
                self.context = Some(tokens.unwrap_or(0));
                self.send_usage();
            }
            Command::Context { .. } => {}
            Command::Offered(commands) => {
                self.update(SessionUpdate::AvailableCommandsUpdate(
                    AvailableCommandsUpdate {
                        available_commands: commands,
                    },
                ));
            }
            Command::Described {
                session,
                described,
                answer,
            } => {
                // A description of a conversation the agent has left since
                // (a read that outlasted a switch) is not told: the editor
                // shows the conversation the agent is on now, and its own
                // description follows. A model change it answers is
                // answered still, with what was read of its conversation.
                if session == self.session {
                    let mode = described.mode != self.described.mode;
                    self.described = described;
                    if mode {
                        self.update(SessionUpdate::CurrentModeUpdate(CurrentModeUpdate {
                            current_mode_id: self.described.mode.name().to_string(),
                        }));
                    }
                    self.update(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate {
                        config_options: self.described.options(),
                    }));
                    self.send_usage();
                    if let Some(id) = answer {
                        self.peer.respond_with(
                            &id,
                            Ok(SetSessionConfigOptionResponse {
                                config_options: self.described.options(),
                            }),
                        );
                    }
                } else if let Some(id) = answer {
                    self.peer.respond_with(
                        &id,
                        Ok(SetSessionConfigOptionResponse {
                            config_options: described.options(),
                        }),
                    );
                }
            }
            Command::SetMode { id, mode, options } => self.set_mode(id, &mode, options),
            Command::SetModel { id, value } => self.set_model(id, value),
            Command::ModeSet {
                id,
                options,
                result,
            } => {
                self.pending_mode = None;
                match result {
                    Ok(mode) => {
                        self.described.mode = mode;
                        // Answered, then the other of the two slots told
                        // (the answer carries the one asked of): the
                        // daemon's push of this change is not told again.
                        if options {
                            self.peer.respond_with(
                                &id,
                                Ok(SetSessionConfigOptionResponse {
                                    config_options: self.described.options(),
                                }),
                            );
                            self.update(SessionUpdate::CurrentModeUpdate(CurrentModeUpdate {
                                current_mode_id: mode.name().to_string(),
                            }));
                        } else {
                            self.peer.respond(&id, Ok(serde_json::json!({})));
                            self.update(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate {
                                config_options: self.described.options(),
                            }));
                        }
                    }
                    Err(why) => self.peer.respond(
                        &id,
                        Err(RpcError::internal(format!(
                            "the mode was not changed: {why}"
                        ))),
                    ),
                }
            }
            Command::ModelSet { id, result } => match result {
                Ok(reseated) => {
                    if reseated {
                        self.reopen();
                    }
                    let daemon = Arc::clone(&self.daemon);
                    let session = self.session.clone();
                    let tx = self.tx.clone();
                    let endpoints = self.described.endpoints.clone();
                    // Answered with the options as the daemon reads them
                    // now, by the session itself once it told the editor
                    // (`Command::Described`): the update goes out before
                    // the answer, never after it.
                    tokio::spawn(async move {
                        let mut described = describe(&daemon, &session).await;
                        if described.endpoints.is_empty() {
                            described.endpoints = endpoints;
                        }
                        let _ = tx.send(Command::Described {
                            session,
                            described,
                            answer: Some(id),
                        });
                    });
                }
                Err(why) => self.peer.respond(
                    &id,
                    Err(RpcError::invalid_params(format!(
                        "the model was not changed: {why}"
                    ))),
                ),
            },
            Command::Before {
                call,
                path,
                before,
                new,
            } => {
                let diff = super::diff::of_write(&path, &before, &new);
                if let Some(update) = self.translator.set_diff(&call, vec![diff], None, false) {
                    self.update(update);
                }
            }
            Command::BtwAnswered { id, answer } => {
                // Only the open `/btw`'s own answer: one of a `/btw`
                // cancelled before it is late and answers nothing.
                if self.turn.as_ref().is_some_and(|turn| turn.side == Some(id)) {
                    match answer {
                        Ok(text) => {
                            self.update(SessionUpdate::AgentMessageChunk(ContentChunk {
                                content: ContentBlock::text(super::translate::bounded_to(
                                    &text,
                                    super::replay::MAX_TEXT_CHARS,
                                )),
                                message_id: None,
                            }));
                            self.finish(Ok(StopReason::EndTurn));
                        }
                        Err(why) => self.finish(Err(RpcError::internal(why))),
                    }
                }
            }
        }
        self.sync_open();
    }

    /// Send the editor the usage when it changed and is known whole.
    fn send_usage(&mut self) {
        let window = self.window();
        let Some(usage) = super::options::usage(self.context, window) else {
            return;
        };
        if self.usage != Some(usage) {
            self.usage = Some(usage);
            self.update(SessionUpdate::UsageUpdate(usage));
        }
    }

    /// The context window of the agent's model, from the realm config's
    /// model registry (as the TUI's gauge reads a built-in endpoint's).
    fn window(&self) -> Option<u64> {
        let config = self.config.as_ref()?;
        let (_, model, provider) = self.described.model.as_ref()?;
        let provider = meerkat_core::Provider::parse_strict(provider)?;
        crate::endpoints::registry_context_window(config, provider, model)
    }

    /// Read the skills and offer the commands.
    fn offer_commands(&self) {
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let skills = tokio::time::timeout(
                CALL_TIMEOUT,
                remote::call::<method::Skills>(&daemon, &protocol::Empty {}),
            )
            .await
            .unwrap_or(Err(ClientError::Timeout("listing the skills")));
            let skills = match skills {
                Ok(list) => list.skills,
                Err(err) => {
                    eprintln!("rk: the skills were not listed: {err}");
                    Vec::new()
                }
            };
            let _ = tx.send(Command::Offered(super::commands::available(&skills)));
        });
    }

    /// Read the conversation's tasks (`rkat/tasks`) for the plan.
    fn read_tasks(&self) {
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        let params = protocol::SessionParams {
            session_id: self.session.clone(),
        };
        tokio::spawn(async move {
            let tasks = tokio::time::timeout(
                CALL_TIMEOUT,
                remote::call::<method::Tasks>(&daemon, &params),
            )
            .await
            .unwrap_or(Err(ClientError::Timeout("reading the tasks")))
            .map(|list| list.tasks)
            .map_err(|err| err.to_string());
            let _ = tx.send(Command::Tasks(tasks));
        });
    }

    /// Read the conversation's context (`rkat/usage`) for the usage.
    fn read_context(&self) {
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        let params = protocol::SessionParams {
            session_id: self.session.clone(),
        };
        tokio::spawn(async move {
            let usage = tokio::time::timeout(
                CALL_TIMEOUT,
                remote::call::<method::Usage>(&daemon, &params),
            )
            .await
            .unwrap_or(Err(ClientError::Timeout("reading the usage")));
            match usage {
                Ok(usage) => {
                    let _ = tx.send(Command::Context {
                        session: params.session_id,
                        tokens: usage.context.map(|context| context.tokens),
                    });
                }
                Err(err) => eprintln!("rk: the conversation's usage was not read: {err}"),
            }
        });
    }

    /// Describe the agent again (another client switched its
    /// conversation): the editor is told what changed.
    fn describe_again(&self) {
        let daemon = Arc::clone(&self.daemon);
        let session = self.session.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let described = describe(&daemon, &session).await;
            let _ = tx.send(Command::Described {
                session,
                described,
                answer: None,
            });
        });
    }

    /// `session/set_mode` or the mode option: the daemon's mode, for every
    /// agent of the workspace (`rkat/set_mode`, recorded as `/mode` does).
    fn set_mode(&mut self, id: Value, mode: &str, options: bool) {
        let Some(mode) = super::options::mode_of(mode) else {
            self.peer.respond(
                &id,
                Err(RpcError::invalid_params(format!(
                    "no mode {}: the modes are {}",
                    crate::text::one_line(mode),
                    PermissionMode::ALL.map(PermissionMode::name).join(", ")
                ))),
            );
            return;
        };
        self.pending_mode = Some(mode);
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let params = protocol::SetModeParams { mode, user: false };
            let result = tokio::time::timeout(
                CALL_TIMEOUT,
                remote::call::<method::SetMode>(&daemon, &params),
            )
            .await
            .unwrap_or(Err(ClientError::Timeout("setting the mode")))
            .map(|set| {
                if let Some(warning) = set.warning {
                    eprintln!("rk: {warning}");
                }
                set.status.mode
            })
            .map_err(|err| err.to_string());
            let _ = tx.send(Command::ModeSet {
                id,
                options,
                result,
            });
        });
    }

    /// The model option: the agent's conversation on another model
    /// (`rkat/set_model`, as `/model` sends it); one of the offered values
    /// only, and not while a prompt runs (the daemon refuses then too).
    fn set_model(&self, id: Value, value: String) {
        let offered = self
            .described
            .options()
            .into_iter()
            .find(|option| option.id == super::options::MODEL_OPTION)
            .is_some_and(|option| option.options.iter().any(|o| o.value == value));
        if !offered {
            self.peer.respond(
                &id,
                Err(RpcError::invalid_params(format!(
                    "{} is not one of the model option's values",
                    crate::text::one_line(&value)
                ))),
            );
            return;
        }
        if self.turn.is_some() {
            self.peer.respond(
                &id,
                Err(RpcError::new(
                    code::INVALID_REQUEST,
                    "a prompt is running in this session; change the model once it ends",
                )),
            );
            return;
        }
        let endpoints = crate::endpoints::EndpointRegistry::from_endpoints(
            self.described
                .endpoints
                .iter()
                .cloned()
                .filter_map(crate::endpoints::Endpoint::from_daemon)
                .collect(),
        );
        let current = self
            .described
            .model
            .as_ref()
            .map(|(endpoint, _, _)| endpoint.clone());
        let switch = match remote::model_switch(&value, &endpoints, None, current.as_deref()) {
            Ok(switch) => switch,
            Err(err) => {
                self.peer.respond(
                    &id,
                    Err(RpcError::invalid_params(format!(
                        "the model was not changed: {err}"
                    ))),
                );
                return;
            }
        };
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let params = switch.params();
            let result = tokio::time::timeout(
                CALL_TIMEOUT,
                remote::call::<method::SetModel>(&daemon, &params),
            )
            .await
            .unwrap_or(Err(ClientError::Timeout("changing the model")))
            .map(|set| set.reseated)
            .map_err(|err| err.to_string());
            let _ = tx.send(Command::ModelSet { id, result });
        });
    }

    fn prompt(&mut self, blocks: Vec<ContentBlock>, id: Value) {
        let refuse = |code: i64, message: String| {
            self.peer.respond(&id, Err(RpcError::new(code, message)));
        };
        if let Some(why) = &self.gone {
            refuse(
                code::INTERNAL_ERROR,
                format!(
                    "this session's connection to the workspace daemon is gone ({why}); start a new session"
                ),
            );
            return;
        }
        if self.turn.is_some() {
            refuse(
                code::INVALID_REQUEST,
                "a prompt is already running in this session; wait for its answer or send session/cancel".to_string(),
            );
            return;
        }
        self.turn = Some(Turn {
            id,
            input: None,
            admitted: false,
            sending: true,
            resend: None,
            resent: false,
            answer: Answer::default(),
            cancel: None,
            input_settled: false,
            grace: None,
            side: None,
        });
        let daemon = Arc::clone(&self.daemon);
        let root = self.root.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            // The links are resolved against the workspace: off the async
            // workers.
            let typed = {
                let root = root.clone();
                tokio::task::spawn_blocking(move || super::prompt::typed_of(&blocks, &root)).await
            };
            let sent = match typed {
                Ok(Ok(typed)) => send_prompted(&daemon, typed, root).await,
                Ok(Err(refused)) => Sent::Refused(RpcError::invalid_params(refused.to_string())),
                Err(err) => Sent::Failed(format!("the prompt could not be read: {err}")),
            };
            let _ = tx.send(Command::Sent(sent));
        });
    }

    /// The prompt is `/btw <question>`: the daemon answers it on the
    /// agent's model without touching its conversation (`rkat/btw`).
    fn ask_btw(&mut self, question: String) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.cancel.is_some() {
            self.finish(Ok(StopReason::Cancelled));
            return;
        }
        let id = next_btw();
        turn.side = Some(id);
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let params = protocol::BtwParams {
                id,
                question,
                running_tool: None,
                current_turn: None,
            };
            // The daemon bounds the side call itself.
            let answer = remote::call::<method::Btw>(&daemon, &params)
                .await
                .map(|answer| answer.answer)
                .map_err(|err| match err {
                    ClientError::Rpc { message, .. } => message,
                    other => other.to_string(),
                });
            let _ = tx.send(Command::BtwAnswered { id, answer });
        });
    }

    /// The prompt's text again, after the agent's reload opened its stream
    /// again.
    fn send_again(&mut self) {
        let Some(text) = self.turn.as_mut().and_then(|turn| turn.resend.take()) else {
            return;
        };
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let sent = send(&daemon, text).await;
            let _ = tx.send(Command::Sent(sent));
        });
    }

    fn sent(&mut self, sent: Sent) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.sending = false;
        match sent {
            Sent::Admitted(input) => {
                turn.admitted = true;
                turn.input = input;
                // A cancel that came before the send's answer goes now, with
                // the input it can take back.
                if turn.cancel.is_some() {
                    self.send_interrupt(false);
                }
            }
            Sent::Reloaded(text) if !turn.resent && turn.cancel.is_none() => {
                // The daemon reloaded the agent: its stream is opened again
                // from the last event taken, then the prompt goes again.
                eprintln!(
                    "rk: session {}: the agent was reloaded; sending the prompt again",
                    self.id
                );
                turn.resent = true;
                turn.sending = true;
                turn.resend = Some(text);
                self.reopen();
            }
            Sent::Reloaded(_) if turn.cancel.is_some() => self.finish(Ok(StopReason::Cancelled)),
            Sent::Reloaded(_) => self.finish(Err(RpcError::internal(
                "the agent was reloaded twice while this prompt was sent; send it again",
            ))),
            Sent::Refused(error) => self.finish(Err(error)),
            Sent::Failed(why) if turn.cancel.is_some() => {
                tracing::info!(%why, "a cancelled prompt's send failed");
                self.finish(Ok(StopReason::Cancelled));
            }
            Sent::Failed(why) => self.finish(Err(RpcError::internal(format!(
                "the prompt was not sent: {why}"
            )))),
            Sent::Btw(question) => self.ask_btw(question),
        }
    }

    /// `session/cancel`: every open question is withdrawn and dropped (an
    /// answer that still comes decides nothing), and the run is
    /// interrupted.
    fn cancel(&mut self) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.cancel.is_some() {
            return;
        }
        if let Some(id) = turn.side {
            // A `/btw`: its side call is cancelled, nothing of the agent's.
            let daemon = Arc::clone(&self.daemon);
            tokio::spawn(async move {
                let params = protocol::BtwCancelParams { id };
                let _ = tokio::time::timeout(
                    CALL_TIMEOUT,
                    remote::call::<method::BtwCancel>(&daemon, &params),
                )
                .await;
            });
            self.finish(Ok(StopReason::Cancelled));
            return;
        }
        turn.cancel = Some((Instant::now() + INTERRUPT_DEADLINE, false));
        let sending = turn.sending;
        self.drop_questions("cancelled");
        if !sending {
            self.send_interrupt(false);
        }
    }

    /// Withdraw every open question from the editor, its own cards closed
    /// as `why` says (the decision is the interrupt's, another client's or
    /// the timeout's then).
    fn drop_questions(&mut self, why: &str) {
        for (_, ask) in self.asks.drain() {
            self.peer.withdraw(ask.request);
            if let Some(card) = ask.own_card
                && let Some(update) = self.translator.close(&card, ToolCallStatus::Failed, why)
            {
                self.peer.notify(
                    acp::SESSION_UPDATE,
                    &SessionNotification {
                        session_id: self.id.clone(),
                        update,
                    },
                );
            }
        }
    }

    /// `rkat/interrupt` for the turn's run (the daemon's current one when
    /// none was seen), taking back its prompt when the agent has not read
    /// it; `hard`: cancel the run at once.
    fn send_interrupt(&self, hard: bool) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let target = match turn.answer.runs.current_open() {
            Some(run) => protocol::InterruptTarget::Run {
                run_id: run.clone(),
            },
            None => protocol::InterruptTarget::Current,
        };
        let params = protocol::InterruptParams {
            target,
            input_ids: turn.input.iter().cloned().collect(),
            hard,
        };
        let daemon = Arc::clone(&self.daemon);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let answer = tokio::time::timeout(
                CALL_TIMEOUT,
                remote::call::<method::Interrupt>(&daemon, &params),
            )
            .await
            .unwrap_or(Err(ClientError::Timeout("interrupting the run")))
            .map_err(|err| err.to_string());
            let _ = tx.send(Command::Interrupted(answer));
        });
    }

    fn interrupted(&mut self, answer: Result<protocol::Interrupted, String>) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        match answer {
            Ok(answer) => {
                let returned = turn
                    .input
                    .as_ref()
                    .is_some_and(|input| answer.returned.contains(input));
                let read = turn
                    .input
                    .as_ref()
                    .is_some_and(|input| answer.read.contains(input));
                turn.input_settled |= returned || read;
                let nothing_runs = matches!(
                    answer.run,
                    protocol::RunInterrupt::Idle | protocol::RunInterrupt::Ended
                );
                // Nothing of the turn runs and its prompt cannot run later:
                // taken back before a run took it, or the run that took it
                // is over.
                let runs = &turn.answer.runs;
                if runs.none_open() && (returned || (nothing_runs && runs.any_ended())) {
                    self.finish(Ok(StopReason::Cancelled));
                } else if let protocol::RunInterrupt::Failed { why } = answer.run {
                    eprintln!("rk: the interrupt did not stop the run: {why}");
                }
            }
            Err(why) => eprintln!("rk: the interrupt was not answered: {why}"),
        }
    }

    fn on_deadline(&mut self) {
        let now = Instant::now();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.grace.is_some_and(|at| at <= now) {
            turn.grace = None;
            let outcome = turn.answer.after_grace(turn.cancel.is_some());
            self.finish(outcome.map_err(RpcError::internal));
            return;
        }
        match turn.cancel {
            Some((at, false)) if at <= now => {
                turn.cancel = Some((now + INTERRUPT_DEADLINE, true));
                eprintln!(
                    "rk: the cancelled run did not stop within {} s; cancelling it at once",
                    INTERRUPT_DEADLINE.as_secs()
                );
                self.send_interrupt(true);
            }
            Some((at, true)) if at <= now => {
                // `cancelled` only when the prompt can no longer run unseen:
                // its input was taken back or read, or a run of it was seen.
                // Otherwise the daemon's idle notice ends the turn.
                if turn.input_settled || turn.answer.runs.any_seen() {
                    eprintln!(
                        "rk: the cancelled run has not confirmed its end; the prompt is answered cancelled (the run may still report in the daemon)"
                    );
                    self.finish(Ok(StopReason::Cancelled));
                } else {
                    eprintln!(
                        "rk: the cancelled prompt's fate is not known yet; it is answered when the agent is idle"
                    );
                    // Looked at again in an hour (the idle notice comes first).
                    turn.cancel = Some((now + Duration::from_hours(1), true));
                }
            }
            _ => {}
        }
    }

    /// The daemon's connection ended: the open prompt fails, and so does
    /// every later one.
    fn on_gone(&mut self) {
        self.notes = None;
        let why = "the workspace daemon closed the connection (it stopped or died)".to_string();
        eprintln!("rk: session {}: {why}", self.id);
        self.gone = Some(why.clone());
        self.drop_questions("the workspace daemon's connection ended");
        if self.turn.is_some() {
            self.finish(Err(RpcError::internal(why)));
        }
        self.sync_open();
    }

    fn on_note(&mut self, note: Notification) {
        let Some(push) = Push::decode(note) else {
            return;
        };
        let agent = self.daemon.agent().to_string();
        match push {
            // Every member stream of this connection is the agent's own.
            Push::Stream { event, epoch, .. } => {
                match serde_json::from_value::<EventEnvelope<AgentEvent>>(event) {
                    Ok(envelope) => {
                        if self.mark.admit(epoch.as_deref(), envelope.seq) {
                            self.on_event(&envelope.payload);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "a stream event this version cannot read");
                    }
                }
            }
            // The daemon's compaction repair seats the agent again: its
            // stream is opened again when the daemon says the repair is
            // over (the member is not seated in between).
            Push::StreamEnd(stream) if stream == self.stream && !self.repairing => self.reopen(),
            Push::CompactionRefused(note)
                if note.agent == agent && note.session_id == self.session =>
            {
                // An editor shows no compaction: nothing is said of it.
                match note.now {
                    protocol::CompactionRefusal::Repairing => self.repairing = true,
                    protocol::CompactionRefusal::Done
                    | protocol::CompactionRefusal::NotSaved { .. } => {
                        if std::mem::take(&mut self.repairing) {
                            self.reopen();
                        }
                    }
                }
            }
            Push::Reloaded(note) if note.agent == agent && note.session_id == self.session => {
                self.reopen();
            }
            Push::Decision(notice) => self.on_decision(*notice),
            Push::DecisionEnded(ended) => {
                if let Some(Change::Resolve(local, _)) = self.approvals.decision_ended(&ended)
                    && let Some(ask) = self.asks.remove(&local.0)
                {
                    // Answered from another client, or ended unanswered:
                    // the editor's question is withdrawn, its own card
                    // closed as the decision ended.
                    self.peer.withdraw(ask.request);
                    if let Some(card) = ask.own_card {
                        let (status, text) = match ended.phase {
                            Some(WireDecisionPhase::Approved | WireDecisionPhase::Executed) => {
                                (ToolCallStatus::Completed, "allowed from another client")
                            }
                            Some(WireDecisionPhase::Rejected) => {
                                (ToolCallStatus::Failed, "denied from another client")
                            }
                            _ => (
                                ToolCallStatus::Failed,
                                "the question ended unanswered; the call was denied",
                            ),
                        };
                        if let Some(update) = self.translator.close(&card, status, text) {
                            self.update(update);
                        }
                    }
                }
            }
            Push::Idle(note) if note.agent == agent && note.session_id == self.session => {
                self.on_idle(&note);
            }
            Push::Switched(moved) if moved.agent == agent && moved.session_id != self.session => {
                // Another client moved this agent to another conversation:
                // its stream follows it, from that conversation's start,
                // and so do its model, plan and usage.
                self.mark = Mark::rendered(&moved.session_id.to_string(), 0);
                self.session = moved.session_id;
                // Unknown until read (or a model call of it reports one).
                self.context = None;
                self.reopen();
                self.describe_again();
                self.read_tasks();
                self.read_context();
            }
            Push::Mode(status)
                if status.mode != self.described.mode && self.pending_mode != Some(status.mode) =>
            {
                // Another client (or plan mode's own end) changed the
                // daemon's mode.
                self.described.mode = status.mode;
                self.update(SessionUpdate::CurrentModeUpdate(CurrentModeUpdate {
                    current_mode_id: status.mode.name().to_string(),
                }));
                self.update(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate {
                    config_options: self.described.options(),
                }));
            }
            Push::Cost(note) if note.session_id == self.session => {
                self.context = note.context.map(|context| context.tokens);
                self.send_usage();
            }
            Push::FileDiff(note) if note.agent == agent => {
                // Relative to the project root when inside it.
                if let Some(path) = super::diff::absolute(&note.path, self.root.as_path()) {
                    let (diffs, line) = super::diff::of_unified(&path, &note.unified);
                    let location = ToolCallLocation { path, line };
                    if let Some(update) =
                        self.translator
                            .set_diff(&note.tool_use_id, diffs, Some(location), true)
                    {
                        self.update(update);
                    }
                }
            }
            _ => {}
        }
        self.sync_open();
    }

    /// Open the agent's stream again, from the last event taken when its
    /// position is known (else live).
    fn reopen(&self) {
        let daemon = Arc::clone(&self.daemon);
        let old = self.stream.clone();
        let from = self
            .mark
            .cursor(Some(DAEMON))
            .resumable(&self.session.to_string(), DAEMON);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let opened = tokio::time::timeout(CALL_TIMEOUT, async {
                if let Err(err) = remote::close_stream(&daemon, &old).await {
                    tracing::debug!(error = %err, "the old stream did not close");
                }
                remote::open_stream(
                    &daemon,
                    from.as_ref().map(|(epoch, seq)| (epoch.as_str(), *seq)),
                )
                .await
            })
            .await
            .unwrap_or(Err(ClientError::Timeout("opening the agent's stream")))
            .map_err(|err| err.to_string());
            let _ = tx.send(Command::Reopened(opened));
        });
    }

    /// The daemon says the agent is idle.
    fn on_idle(&mut self, note: &protocol::IdleNote) {
        // A notice of a run an earlier prompt left is not this turn's.
        if self.stale.idle_after(note.last_run.as_ref()) {
            return;
        }
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        // Only once the prompt is admitted (and nothing of it is held) does
        // idle mean it is done with.
        if turn.sending || !turn.admitted || note.held > 0 {
            return;
        }
        match turn
            .answer
            .on_idle(note.last_run.as_ref(), turn.cancel.is_some())
        {
            OnIdle::Settle(outcome) => self.finish(outcome.map_err(RpcError::internal)),
            OnIdle::Grace => {
                if turn.grace.is_none() {
                    turn.grace = Some(Instant::now() + IDLE_GRACE);
                }
            }
        }
    }

    fn on_event(&mut self, event: &AgentEvent) {
        // The late events of a run an earlier prompt left open.
        if self.stale.takes(event) {
            return;
        }
        // No prompt of this session open (or a `/btw`, which runs nothing
        // of the agent's): a run nobody here prompted.
        if self.turn.as_ref().is_none_or(|turn| turn.side.is_some()) {
            return;
        }
        // A task tool's result: the plan is read again.
        if let AgentEvent::ToolResultReceived { name, .. } = event
            && crate::daemon::tasks::changes_tasks(name)
        {
            self.read_tasks();
        }
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        match event {
            AgentEvent::RunStarted { identity, .. } => {
                turn.answer.started(identity.run_id.as_ref());
            }
            AgentEvent::TurnCompleted { stop_reason, .. } => turn.answer.llm_stopped(*stop_reason),
            AgentEvent::RunCompleted { identity, .. } => {
                turn.answer
                    .ended(identity.run_id.as_ref(), RunEnd::Completed(None));
            }
            AgentEvent::RunFailed {
                identity,
                error_report,
                ..
            } => {
                turn.answer.ended(
                    identity.run_id.as_ref(),
                    RunEnd::Failed {
                        class: error_report.class,
                        message: error_report.message.clone(),
                    },
                );
            }
            _ => {}
        }
        for update in self.translator.event(event, &self.workspace) {
            self.update(update);
        }
        // A run's end that came after the idle notice settles the turn.
        if let Some(turn) = self.turn.as_ref()
            && turn.grace.is_some()
            && turn.answer.runs.none_open()
            && turn.answer.runs.any_ended()
        {
            let outcome = turn.answer.outcome(turn.cancel.is_some());
            self.finish(outcome.map_err(RpcError::internal));
        }
    }

    /// Answer the prompt: its stop reason, or an error saying why it
    /// failed. The calls still open are marked failed first, the questions
    /// still open withdrawn, the runs still open kept as stale, and the
    /// calls forgotten.
    fn finish(&mut self, outcome: Result<StopReason, RpcError>) {
        let Some(turn) = self.turn.take() else {
            return;
        };
        let why = match &outcome {
            Ok(StopReason::Cancelled) => "cancelled",
            Ok(_) => "the turn ended before this call's result",
            Err(_) => "the turn failed before this call's result",
        };
        self.drop_questions(why);
        for update in self.translator.unfinished(why) {
            self.update(update);
        }
        self.translator.reset();
        self.stale.left_by(&turn.answer.runs);
        self.peer.respond_with(
            &turn.id,
            outcome.map(|stop_reason| PromptResponse { stop_reason }),
        );
        self.sync_open();
    }

    /// A decision the daemon pushed: this session's agent's question, while
    /// its prompt runs, goes to the editor.
    fn on_decision(&mut self, notice: meerkat_contracts::WireDecisionNotice) {
        // No prompt of the editor's runs an agent's run: none open, one
        // cancelled, or a `/btw` (the agent's runs then are not its).
        if self
            .turn
            .as_ref()
            .is_none_or(|turn| turn.cancel.is_some() || turn.side.is_some())
        {
            return;
        }
        let Some(Change::Show(prompt, local)) = self.approvals.notice(&self.session, notice) else {
            return;
        };
        let card = card_for(&prompt, &self.translator, local.0);
        if card.introduce {
            let update = self.translator.introduce(
                &card.id,
                &prompt.tool,
                &Value::Null,
                &self.workspace,
                ToolCallStatus::Pending,
            );
            self.update(update);
        }
        let mut tool_call = super::permission::tool_call(&prompt, &card.id);
        // The call's change before the question's words (one content
        // replaces the other), and the files it works on.
        let words = tool_call.content.take().unwrap_or_default();
        tool_call.content = Some(self.translator.content(&card.id, words));
        let located = self.translator.locations_of(&card.id);
        tool_call.locations = (!located.is_empty()).then_some(located);
        // A write's question shows the file as it is now against what it
        // would hold: read by the daemon's preview, only where the agent's
        // file tools read without a question.
        if let Some((path, new)) = self.translator.take_write(&card.id) {
            let daemon = Arc::clone(&self.daemon);
            let tx = self.tx.clone();
            let call = card.id.clone();
            tokio::spawn(async move {
                let params = protocol::PreviewParams {
                    path: path.display().to_string(),
                };
                let before = match tokio::time::timeout(
                    CALL_TIMEOUT,
                    remote::call::<method::Preview>(&daemon, &params),
                )
                .await
                {
                    Ok(Ok(preview)) => super::diff::before(preview),
                    Ok(Err(err)) => super::diff::Before::Unknown(err.to_string()),
                    Err(_) => super::diff::Before::Unknown(
                        "the daemon did not read it in time".to_string(),
                    ),
                };
                let _ = tx.send(Command::Before {
                    call,
                    path,
                    before,
                    new,
                });
            });
        }
        let question = RequestPermissionRequest {
            session_id: self.id.clone(),
            tool_call,
            options: super::permission::options(&prompt),
        };
        let (request, answer) = self.peer.request(acp::REQUEST_PERMISSION, &question);
        let tx = self.tx.clone();
        let local = local.0;
        tokio::spawn(async move {
            let outcome = match super::rpc::answer(answer).await {
                Ok(value) => serde_json::from_value::<RequestPermissionResponse>(value)
                    .map(|answer| answer.outcome)
                    .map_err(|err| format!("an answer this agent cannot read: {err}")),
                Err(RequestError::Answered(error)) => Err(error.to_string()),
                Err(RequestError::Closed) => Err(RequestError::Closed.to_string()),
            };
            let _ = tx.send(Command::Answered { local, outcome });
        });
        self.asks.insert(
            local,
            Ask {
                prompt,
                request,
                own_card: card.own.then_some(card.id),
            },
        );
    }

    /// The editor answered question `local`: the dialog's answer goes to
    /// the daemon as the TUI's would (whichever client answers first wins).
    /// A question withdrawn meanwhile (another client answered it, the turn
    /// was cancelled or ended) decides nothing.
    fn answered(&mut self, local: u64, outcome: Result<RequestPermissionOutcome, String>) {
        // No prompt of the editor's runs an agent's run: none open, one
        // cancelled, or a `/btw` (the agent's runs then are not its).
        if self
            .turn
            .as_ref()
            .is_none_or(|turn| turn.cancel.is_some() || turn.side.is_some())
        {
            self.asks.remove(&local);
            return;
        }
        let Some(ask) = self.asks.remove(&local) else {
            return;
        };
        let selected = match outcome {
            Ok(RequestPermissionOutcome::Selected { option_id }) => option_id,
            Ok(RequestPermissionOutcome::Cancelled) => {
                // The editor dropped the question: nothing is decided here;
                // the interrupt, another client or the timeout ends it.
                return;
            }
            Err(why) => {
                eprintln!("rk: the editor did not answer a permission question: {why}");
                return;
            }
        };
        let answer = super::permission::answer(&selected, &ask.prompt);
        let Some(decided) = self
            .approvals
            .answer_decision(crate::ui::EscalationId(local))
        else {
            return;
        };
        if let Some(card) = &ask.own_card {
            let (status, text) = match answer {
                crate::approval::desk::EscalationAnswer::AllowOnce
                | crate::approval::desk::EscalationAnswer::AllowForSession
                | crate::approval::desk::EscalationAnswer::AllowAndAddRule => {
                    (ToolCallStatus::Completed, "allowed")
                }
                _ => (ToolCallStatus::Failed, "denied"),
            };
            if let Some(update) = self.translator.close(card, status, text) {
                self.update(update);
            }
        }
        let params = decision_params(&decided.decision, &decided.digest, &answer);
        let daemon = Arc::clone(&self.daemon);
        tokio::spawn(async move {
            let result = tokio::time::timeout(CALL_TIMEOUT, remote::decide(&daemon, &params)).await;
            match result {
                Ok(Ok(_)) => {}
                // Another client answered first: the daemon refuses this one.
                Ok(Err(err)) => tracing::info!(error = %err, "the editor's answer was not taken"),
                Err(_) => eprintln!("rk: the daemon did not confirm the editor's answer"),
            }
        });
    }
}

/// The text `words` makes with `typed`'s attachments, built off the async
/// workers (the mentions read files).
async fn attached(
    words: String,
    typed: super::prompt::Typed,
    root: ProjectRoot,
) -> Result<String, Sent> {
    match tokio::task::spawn_blocking(move || {
        super::prompt::with_attachments(&words, &typed, &root)
    })
    .await
    {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(refused)) => Err(Sent::Refused(RpcError::invalid_params(refused.to_string()))),
        Err(err) => Err(Sent::Failed(format!("the prompt could not be read: {err}"))),
    }
}

/// A prompt as an editor sent it, `typed`: read from its typed words, a
/// built-in command offered to editors runs as such, `/name args` of a
/// skill the user may call is the skill call's message (`rkat/skills` read
/// now, as the TUI's look-up), anything else is the agent's as it is
/// ([`super::commands::classify`]); the files and texts attached go after
/// the message, as the TUI attaches them after what it sends.
async fn send_prompted(
    daemon: &Connection,
    typed: super::prompt::Typed,
    root: ProjectRoot,
) -> Sent {
    use super::commands::{Editor, Prompted};
    use crate::bootstrap::skills::call::{self as skill_call, Resolved};
    let send_words = |words: String| {
        let typed = typed.clone();
        let root = root.clone();
        async move {
            match attached(words, typed, root).await {
                Ok(text) => send(daemon, text).await,
                Err(sent) => sent,
            }
        }
    };
    match super::commands::classify(&typed.words) {
        Prompted::Text => send_words(typed.words.clone()).await,
        Prompted::Command(Editor::Btw(question)) => Sent::Btw(question),
        Prompted::Usage(usage) => Sent::Refused(RpcError::invalid_params(usage)),
        Prompted::Skill { name, args } => {
            let skills = tokio::time::timeout(
                CALL_TIMEOUT,
                remote::call::<method::Skills>(daemon, &protocol::Empty {}),
            )
            .await
            .unwrap_or(Err(ClientError::Timeout("listing the skills")));
            match skills {
                Ok(list) => match skill_call::resolve(&list.skills, &name, &args) {
                    Resolved::Call(message) => send_words(message).await,
                    Resolved::AgentOnly => {
                        Sent::Refused(RpcError::invalid_params(skill_call::agent_only(&name)))
                    }
                    Resolved::Unknown => send_words(typed.words.clone()).await,
                },
                Err(err) => Sent::Failed(format!(
                    "/{name} may be a skill, and the skills could not be listed: {err}"
                )),
            }
        }
    }
}

/// Hand `text` to the agent: what came of it.
async fn send(daemon: &Connection, text: String) -> Sent {
    let sent = tokio::time::timeout(
        CALL_TIMEOUT,
        remote::send(daemon, &text, false, &send_key()),
    )
    .await
    .unwrap_or(Err(ClientError::Timeout("sending the prompt")));
    match sent {
        Ok(admitted) => Sent::Admitted(admitted.map(|admitted| admitted.input)),
        Err(ClientError::Rpc { code, .. }) if code == protocol::AGENT_RELOADED => {
            Sent::Reloaded(text)
        }
        Err(err) => Sent::Failed(err.to_string()),
    }
}

/// A key no other send of this process shares
/// ([`protocol::SEND_KEY`]).
fn send_key() -> String {
    static SENDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let random = crate::hex::random::<8>().unwrap_or_default();
    format!("acp-{}-{n}-{random}", std::process::id())
}

/// Answer what a session's task left open when it ended early (it
/// panicked, or returned): the open prompt `-32603`, its questions
/// withdrawn. Not after an abort: the process is leaving then.
pub async fn watch(
    task: tokio::task::JoinHandle<()>,
    open: Arc<Mutex<Open>>,
    peer: Peer,
    id: String,
) {
    let why = match task.await {
        Err(err) if err.is_cancelled() => return,
        Err(err) => format!("the session's task failed ({err})"),
        Ok(()) => "the session's task ended".to_string(),
    };
    eprintln!("rk: session {id}: {why}");
    let open = std::mem::take(&mut *open.lock());
    for question in open.questions {
        peer.withdraw(question);
    }
    if let Some(prompt) = open.prompt {
        peer.respond(
            &prompt,
            Err(RpcError::internal(format!("{why}; start a new session"))),
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prompt(tool_use_id: Option<&str>, agent: Option<&str>) -> RecordedPrompt {
        RecordedPrompt {
            tool: "write_file".into(),
            agent: agent.map(str::to_string),
            tool_use_id: tool_use_id.map(str::to_string),
            ..RecordedPrompt::default()
        }
    }

    /// A helper's question gets a card of its own (its call id is the
    /// helper's), never the parent's open call of the same tool; the
    /// agent's own question goes on its call by id; a name match only
    /// without an id.
    #[test]
    fn a_helpers_question_does_not_take_over_the_parents_call() {
        let mut t = Translator::default();
        let ws = std::path::Path::new("/ws");
        let _ = t.introduce(
            "p1",
            "write_file",
            &Value::Null,
            ws,
            ToolCallStatus::Pending,
        );
        let helper = card_for(&prompt(Some("h1"), Some("scout")), &t, 7);
        assert_eq!(
            helper,
            Card {
                id: "helper-scout-h1".into(),
                introduce: true,
                own: true
            }
        );
        let own = card_for(&prompt(Some("p1"), None), &t, 8);
        assert_eq!(
            own,
            Card {
                id: "p1".into(),
                introduce: false,
                own: false
            }
        );
        // An id the stream has not shown yet: introduced under that id, and
        // the stream's request later updates it.
        let unseen = card_for(&prompt(Some("p2"), None), &t, 9);
        assert_eq!(
            unseen,
            Card {
                id: "p2".into(),
                introduce: true,
                own: false
            }
        );
        // No id: the newest open call of the tool.
        let by_name = card_for(&prompt(None, None), &t, 10);
        assert_eq!(by_name.id, "p1");
    }

    /// A session task that panics or ends early answers its open prompt
    /// with `-32603` and withdraws its open questions; an aborted one (the
    /// process leaving) answers nothing.
    #[tokio::test]
    async fn a_session_task_that_ends_early_answers_its_open_prompt() {
        let (out, mut written) = mpsc::unbounded_channel();
        let rpc = super::super::rpc::Rpc::new(futures::stream::empty(), out);
        let peer = rpc.peer();
        let open = Arc::new(Mutex::new(Open {
            prompt: Some(json!(5)),
            questions: vec![3],
            ..Open::default()
        }));
        let task = tokio::spawn(async { panic!("boom") });
        watch(task, Arc::clone(&open), peer.clone(), "main-a".into()).await;
        let frames: Vec<Value> = std::iter::from_fn(|| written.try_recv().ok())
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect();
        assert!(
            frames
                .iter()
                .any(|f| f["method"] == "$/cancel_request" && f["params"]["requestId"] == 3),
            "{frames:?}"
        );
        let answer = frames.iter().find(|f| f["id"] == 5).unwrap();
        assert_eq!(answer["error"]["code"], -32603, "{answer}");
        // Returned early: the same.
        *open.lock() = Open {
            prompt: Some(json!(6)),
            ..Open::default()
        };
        watch(
            tokio::spawn(async {}),
            Arc::clone(&open),
            peer.clone(),
            "main-a".into(),
        )
        .await;
        let answer: Value = serde_json::from_str(&written.try_recv().unwrap()).unwrap();
        assert_eq!(answer["id"], 6);
        // Aborted: nothing.
        *open.lock() = Open {
            prompt: Some(json!(7)),
            ..Open::default()
        };
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        watch(task, open, peer, "main-a".into()).await;
        assert!(written.try_recv().is_err());
    }
}
