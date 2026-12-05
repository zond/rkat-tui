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
//! the daemon's notifications.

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
    ContentBlock, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification, SessionUpdate, StopReason, ToolCallStatus,
    method as acp,
};
use super::translate::Translator;
use super::turn::{OnIdle, RunEnd, Runs, Stale};
use crate::approval::escalation::RecordedPrompt;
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
}

/// What of a session is open towards the editor, for whoever must answer
/// it when the session's task ends early ([`super::Shared`]'s watcher).
#[derive(Debug, Default)]
pub struct Open {
    /// The open `session/prompt`'s request id.
    pub prompt: Option<Value>,
    /// The open `session/request_permission`s' request ids.
    pub questions: Vec<u64>,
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
    runs: Runs,
    /// `session/cancel` came: when the interrupt gives up waiting next,
    /// and whether it was made hard already.
    cancel: Option<(Instant, bool)>,
    /// The interrupt said the prompt's input was taken back, or read.
    input_settled: bool,
    /// The daemon said the agent is idle while the turn's end was not seen:
    /// when the turn settles without it.
    grace: Option<Instant>,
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
    /// Its ACP id (the agent's name).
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
}

impl Session {
    /// The session over `setup`, where to send it commands, and what of it
    /// is open towards the editor.
    #[must_use]
    pub fn new(setup: Setup) -> (Self, mpsc::UnboundedSender<Command>, Arc<Mutex<Open>>) {
        let (tx, commands) = mpsc::unbounded_channel();
        let open = Arc::new(Mutex::new(Open::default()));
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
                eprintln!("rkat-tui: the agent's event stream could not be opened again: {why}");
                if let Some(turn) = self.turn.as_ref()
                    && turn.resend.is_some()
                {
                    self.finish(Err(RpcError::internal(format!(
                        "the agent was reloaded and its event stream could not be opened again ({why}); send the prompt again"
                    ))));
                }
            }
        }
        self.sync_open();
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
            runs: Runs::default(),
            cancel: None,
            input_settled: false,
            grace: None,
        });
        let daemon = Arc::clone(&self.daemon);
        let root = self.root.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            // The mentions read files: off the async workers.
            let text =
                tokio::task::spawn_blocking(move || super::prompt::text_of(&blocks, &root)).await;
            let sent = match text {
                Ok(Ok(text)) => send(&daemon, text).await,
                Ok(Err(refused)) => Sent::Refused(RpcError::invalid_params(refused.to_string())),
                Err(err) => Sent::Failed(format!("the prompt could not be read: {err}")),
            };
            let _ = tx.send(Command::Sent(sent));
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
                    "rkat-tui: session {}: the agent was reloaded; sending the prompt again",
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
        let target = match turn.runs.current_open() {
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
                if turn.runs.none_open() && (returned || (nothing_runs && turn.runs.any_ended())) {
                    self.finish(Ok(StopReason::Cancelled));
                } else if let protocol::RunInterrupt::Failed { why } = answer.run {
                    eprintln!("rkat-tui: the interrupt did not stop the run: {why}");
                }
            }
            Err(why) => eprintln!("rkat-tui: the interrupt was not answered: {why}"),
        }
    }

    fn on_deadline(&mut self) {
        let now = Instant::now();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.grace.is_some_and(|at| at <= now) {
            turn.grace = None;
            let outcome = turn.runs.after_grace(turn.cancel.is_some());
            self.finish(outcome.map_err(RpcError::internal));
            return;
        }
        match turn.cancel {
            Some((at, false)) if at <= now => {
                turn.cancel = Some((now + INTERRUPT_DEADLINE, true));
                eprintln!(
                    "rkat-tui: the cancelled run did not stop within {} s; cancelling it at once",
                    INTERRUPT_DEADLINE.as_secs()
                );
                self.send_interrupt(true);
            }
            Some((at, true)) if at <= now => {
                // `cancelled` only when the prompt can no longer run unseen:
                // its input was taken back or read, or a run of it was seen.
                // Otherwise the daemon's idle notice ends the turn.
                if turn.input_settled || turn.runs.any_seen() {
                    eprintln!(
                        "rkat-tui: the cancelled run has not confirmed its end; the prompt is answered cancelled (the run may still report in the daemon)"
                    );
                    self.finish(Ok(StopReason::Cancelled));
                } else {
                    eprintln!(
                        "rkat-tui: the cancelled prompt's fate is not known yet; it is answered when the agent is idle"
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
        eprintln!("rkat-tui: session {}: {why}", self.id);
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
            Push::StreamEnd(stream) if stream == self.stream => self.reopen(),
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
                // its stream follows it, from that conversation's start.
                self.mark = Mark::rendered(&moved.session_id.to_string(), 0);
                self.session = moved.session_id;
                self.reopen();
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
            .runs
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
        // No prompt of this session open: a run nobody here prompted.
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        match event {
            AgentEvent::RunStarted { identity, .. } => turn.runs.started(identity.run_id.as_ref()),
            AgentEvent::TurnCompleted { stop_reason, .. } => turn.runs.llm_stopped(*stop_reason),
            AgentEvent::RunCompleted { identity, .. } => {
                turn.runs
                    .ended(identity.run_id.as_ref(), RunEnd::Completed(None));
            }
            AgentEvent::RunFailed {
                identity,
                error_report,
                ..
            } => {
                turn.runs.ended(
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
            && turn.runs.none_open()
            && turn.runs.any_ended()
        {
            let outcome = turn.runs.outcome(turn.cancel.is_some());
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
        self.stale.left_by(&turn.runs);
        self.peer.respond_with(
            &turn.id,
            outcome.map(|stop_reason| PromptResponse { stop_reason }),
        );
        self.sync_open();
    }

    /// A decision the daemon pushed: this session's agent's question, while
    /// its prompt runs, goes to the editor.
    fn on_decision(&mut self, notice: meerkat_contracts::WireDecisionNotice) {
        if self.turn.as_ref().is_none_or(|turn| turn.cancel.is_some()) {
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
        let question = RequestPermissionRequest {
            session_id: self.id.clone(),
            tool_call: super::permission::tool_call(&prompt, &card.id),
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
        if self.turn.as_ref().is_none_or(|turn| turn.cancel.is_some()) {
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
                eprintln!("rkat-tui: the editor did not answer a permission question: {why}");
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
                Err(_) => eprintln!("rkat-tui: the daemon did not confirm the editor's answer"),
            }
        });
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
    eprintln!("rkat-tui: session {id}: {why}");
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
            questions: Vec::new(),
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
            questions: Vec::new(),
        };
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        watch(task, open, peer, "main-a".into()).await;
        assert!(written.try_recv().is_err());
    }
}
