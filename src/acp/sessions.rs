//! The session lifecycle requests: `session/new`, `session/load`,
//! `session/resume` and `session/list`.
//!
//! An ACP session id is the id of the conversation the session opened
//! (the daemon's `SessionId`, a UUID): what `/resume` and `rk --resume`
//! name, stored in the realm for as long as the conversation is,
//! so an id from an earlier `rk --acp` (or a TUI's conversation)
//! still loads. A new session is a new agent's fresh conversation; a
//! loaded or resumed one is attached as `rk --resume <id>` attaches:
//! to the agent that owns the conversation, seated again on it when that
//! agent retired, and switched back to it (`rkat/resume`) when that agent
//! moved on to another one. When the owner is live with other clients
//! (a TUI), the editor's session is one more client of the same agent:
//! both see the same conversation, and whichever prompts, prompts it.
//!
//! The id stays the one the editor was given. If another client moves
//! the session's agent to another conversation, the session follows the
//! agent (its stream, model, plan and usage are the new conversation's).
//! A `session/load` or `session/resume` of the id then switches the agent
//! back to the conversation the id names, as a fresh load would; that is
//! refused while a prompt of the session runs (and by the daemon while the
//! agent runs any turn). A session whose daemon connection is gone is
//! dropped by a load of its id, which attaches again from scratch.
//!
//! The setup lock ([`super::Shared::setting`]) is held while the daemon is
//! reached and the agent attached, never across the history's replay or
//! anything else that waits on the editor; a session between its attach
//! and its insertion is registered as being opened, so the process's
//! leave departs it too and one id is never opened twice at once.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::Value;

use super::rpc::{Drained, Peer, RpcError, code};
use super::schema::{
    ListSessionsRequest, ListSessionsResponse, LoadSessionResponse, NewSessionResponse,
    SessionInfo, SessionNotification, method,
};
use super::session::{self, Command, Described, Session, Setup};
use super::{Handle, Shared, daemon, refusal};
use crate::client::transport::{Connection, Notification};
use crate::client::{ClientError, remote};
use crate::daemon::protocol::{self, AgentChoice};
use meerkat_core::SessionId;

/// How long opening a session's agent may take (its attach, its stream,
/// a switch back to the conversation).
const OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How many sessions one `session/list` answer names at most.
pub const LIST_PAGE: usize = 50;

/// What a session request opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opening {
    /// A new agent's fresh conversation.
    New,
    /// The stored conversation `id`, its history replayed (`session/load`)
    /// or not (`session/resume`).
    Stored { id: String, replay: bool },
}

/// The parts of a setup request that are not used, named on standard
/// error.
pub fn ignored(mcp_servers: &[Value], system_prompt: bool, directories: bool) {
    if !mcp_servers.is_empty() {
        let names: Vec<String> = mcp_servers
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
            "rk: ignoring the {} MCP server(s) the editor passed ({}): they would run unreviewed; configure MCP servers in tui.toml or .mcp.json instead",
            names.len(),
            names.join(", ")
        );
    }
    if system_prompt {
        eprintln!("rk: ignoring the editor's system prompt (not offered)");
    }
    if directories {
        eprintln!(
            "rk: ignoring the editor's additional directories (not offered): the agent works in its workspace"
        );
    }
}

/// The session `session/list` shows of a conversation `row` of the
/// workspace `cwd`: its id, its title cleaned and cut, and when it was
/// last used.
#[must_use]
pub fn info(row: &crate::daemon::conversations::Listed, cwd: &std::path::Path) -> SessionInfo {
    SessionInfo {
        session_id: row.session_id.to_string(),
        cwd: cwd.to_path_buf(),
        title: row
            .title
            .as_deref()
            .map(|title| super::translate::short(title, super::translate::MAX_TITLE_CHARS)),
        updated_at: i64::try_from(row.last_used)
            .ok()
            .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
    }
}

/// One page of `rows` from `cursor` (an offset, as this side wrote it):
/// the sessions and the next page's cursor.
///
/// # Errors
///
/// `-32602` for a cursor this side did not write.
pub fn page(
    rows: &[crate::daemon::conversations::Listed],
    cwd: &std::path::Path,
    cursor: Option<&str>,
) -> Result<ListSessionsResponse, RpcError> {
    let from = match cursor {
        None => 0,
        Some(cursor) => cursor
            .parse::<usize>()
            .ok()
            .filter(|from| *from <= rows.len())
            .ok_or_else(|| RpcError::invalid_params("session/list: invalid cursor"))?,
    };
    let to = (from + LIST_PAGE).min(rows.len());
    Ok(ListSessionsResponse {
        sessions: rows
            .get(from..to)
            .unwrap_or_default()
            .iter()
            .map(|row| info(row, cwd))
            .collect(),
        next_cursor: (to < rows.len()).then(|| to.to_string()),
    })
}

/// The conversations worth listing: those the user said something in (a
/// fresh agent's unused one is not).
fn listable(
    rows: Vec<crate::daemon::conversations::Listed>,
) -> Vec<crate::daemon::conversations::Listed> {
    rows.into_iter()
        // A message of the user's titles it (a fresh agent's holds only
        // its system prompt).
        .filter(|row| row.title.is_some() && row.messages != Some(0))
        .collect()
}

/// An empty first page.
fn nothing() -> ListSessionsResponse {
    ListSessionsResponse {
        sessions: Vec::new(),
        next_cursor: None,
    }
}

/// The refusal of a request that comes while the process leaves.
fn shutting_down() -> RpcError {
    refusal(
        code::INTERNAL_ERROR,
        "this agent is shutting down (the editor's connection ended)",
    )
}

/// The daemon's conversations, read on a probe of `daemon`.
async fn conversations(
    daemon: &mut daemon::Daemon,
) -> Result<Vec<crate::daemon::conversations::Listed>, RpcError> {
    tokio::time::timeout(OPEN_TIMEOUT, async {
        let (probe, _notes) = daemon.probe().await?;
        remote::conversations(&probe).await
    })
    .await
    .unwrap_or(Err(ClientError::Timeout("listing the conversations")))
    .map_err(|err| {
        refusal(
            code::INTERNAL_ERROR,
            format!("the workspace's conversations could not be listed: {err}"),
        )
    })
}

/// A session attached and followed, not yet serving.
struct Followed {
    session: SessionId,
    stream: String,
    described: Described,
}

/// What an open session of this process is, for a load of its id.
struct Here {
    connection: Arc<Connection>,
    open: Arc<parking_lot::Mutex<session::Open>>,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
}

impl Shared {
    /// Reach the served workspace's daemon, started when none answers.
    async fn reach(&self, setting: &mut super::Setting) -> Result<(), RpcError> {
        if setting.daemon.is_some() {
            return Ok(());
        }
        let Some(workspace) = setting.workspace.as_ref() else {
            return Err(refusal(code::INTERNAL_ERROR, "no workspace is served"));
        };
        let reached = daemon::Daemon::reach(workspace.place.clone())
            .await
            .map_err(|err| {
                refusal(
                    code::INTERNAL_ERROR,
                    format!("the workspace daemon could not be reached or started: {err}"),
                )
            })?;
        if let Some(pid) = reached.child() {
            self.child.store(pid, Ordering::SeqCst);
        }
        setting.daemon = Some(reached);
        Ok(())
    }

    /// Open a session in `cwd` as `opening` says: the workspace's daemon
    /// reached (or started) for the first one, the agent attached, its
    /// stream open, a stored conversation's history replayed to `peer`
    /// before this returns. Its id and what it shows.
    pub(super) async fn open(
        self: &Arc<Self>,
        cwd: &std::path::Path,
        opening: Opening,
        peer: Peer,
    ) -> Result<(String, Described), RpcError> {
        if !self.initialized.load(Ordering::SeqCst) {
            return Err(refusal(
                code::INVALID_REQUEST,
                "call initialize before opening a session",
            ));
        }
        let target = match &opening {
            Opening::New => None,
            Opening::Stored { id, .. } => {
                Some(SessionId::parse(id.trim()).map_err(|_| RpcError::session_not_found(id))?)
            }
        };
        let mut setting = self.setting.lock().await;
        // The process is leaving: a daemon started now would be left by
        // nobody.
        if setting.closing {
            return Err(shutting_down());
        }
        let (root, project_root) = {
            let workspace = self.workspace(&mut setting, cwd)?;
            (workspace.root.clone(), workspace.project_root.clone())
        };
        // A list's spare daemon: the served daemon when it is this
        // workspace's, else departed.
        if let Some((spare_root, _)) = &setting.spare {
            if spare_root == &root && setting.daemon.is_none() {
                setting.daemon = setting.spare.take().map(|(_, spare)| spare);
            } else {
                for line in setting.depart_spare(&self.child).await {
                    eprintln!("rk: {line}");
                }
            }
        }
        if !setting.config_read {
            setting.config_read = true;
            let mut args = self.args.clone();
            args.context_root = Some(root.clone());
            let config = async {
                let layers = crate::bootstrap::read_layers(&args)?;
                crate::bootstrap::load_config(&layers.scope).await
            };
            match config.await {
                Ok(config) => setting.config = Some(Arc::new(config)),
                Err(err) => {
                    eprintln!(
                        "rk: the realm config was not read ({err}): no context usage is sent"
                    );
                }
            }
        }
        let config = setting.config.clone();
        if let (Some(target), Opening::Stored { id, replay }) = (&target, &opening) {
            // Open in this process already: that session answers (a gone
            // one is dropped, and the id attached again from scratch).
            let here = {
                let mut sessions = self.sessions.lock();
                if sessions
                    .opening
                    .values()
                    .any(|(opening, _)| opening.as_deref() == Some(id.as_str()))
                {
                    return Err(refusal(
                        code::INVALID_REQUEST,
                        format!("session {id} is being opened already"),
                    ));
                }
                let gone = sessions
                    .open
                    .get(id)
                    .is_some_and(|handle| handle.open.lock().gone);
                if gone {
                    if let Some(handle) = sessions.open.remove(id) {
                        handle.task.abort();
                    }
                    eprintln!(
                        "rk: session {id}: its connection to the daemon was gone; attaching again"
                    );
                }
                sessions.open.get(id).map(|handle| Here {
                    connection: Arc::clone(&handle.leaving.connection),
                    open: Arc::clone(&handle.open),
                    commands: handle.commands.clone(),
                })
            };
            if let Some(here) = here {
                drop(setting);
                return reopen_here(here, target, id, *replay, &peer, &root).await;
            }
        }
        self.reach(&mut setting).await?;
        let Some(daemon) = setting.daemon.as_mut() else {
            return Err(refusal(code::INTERNAL_ERROR, "no daemon"));
        };
        // A stored conversation must be one of the workspace's: the daemon
        // binds an unknown reference to its most recent agent instead.
        if let Some(target) = &target
            && !conversations(daemon)
                .await?
                .iter()
                .any(|row| &row.session_id == target)
        {
            return Err(RpcError::session_not_found(&target.to_string()));
        }
        let choice = match &target {
            None => AgentChoice::New,
            Some(target) => AgentChoice::Conversation {
                reference: target.to_string(),
            },
        };
        let attached = daemon.attach(&choice).await.map_err(|err| {
            refusal(
                code::INTERNAL_ERROR,
                format!("the workspace daemon refused the session's agent: {err}"),
            )
        })?;
        let daemon::Attached {
            connection,
            notes,
            owner,
        } = attached;
        let connection = Arc::new(connection);
        let leaving = daemon::Leaving {
            connection: Arc::clone(&connection),
            owner,
        };
        // Registered as being opened (the leave departs it from now on),
        // then the lock goes: nothing below holds it.
        let number = {
            let mut sessions = self.sessions.lock();
            sessions.next += 1;
            let number = sessions.next;
            let id = match &opening {
                Opening::Stored { id, .. } => Some(id.clone()),
                Opening::New => None,
            };
            sessions.opening.insert(number, (id, Some(leaving.clone())));
            number
        };
        drop(setting);
        let replay = matches!(opening, Opening::Stored { replay: true, .. });
        let followed = follow(&connection, target.as_ref(), replay, &peer, &root).await;
        let followed = match followed {
            Ok(followed) => followed,
            Err(err) => {
                // Still ours: its agent is left as a quit leaves it (else
                // the process's leave did).
                let ours = self.sessions.lock().opening.remove(&number).is_some();
                if ours {
                    let said = daemon::depart_one(&leaving, self.detach).await;
                    eprintln!("rk: {said}");
                }
                return Err(err);
            }
        };
        let Followed {
            session,
            stream,
            described,
        } = followed;
        let id = session.to_string();
        let agent = connection.agent().to_string();
        {
            let mut sessions = self.sessions.lock();
            if sessions.opening.remove(&number).is_none() {
                // The process left meanwhile, this agent with it.
                return Err(shutting_down());
            }
            sessions.open.insert(
                id.clone(),
                start(
                    StartArgs {
                        id: id.clone(),
                        peer,
                        connection,
                        notes,
                        stream,
                        session,
                        workspace: root,
                        root: project_root,
                        described: described.clone(),
                        config,
                    },
                    leaving,
                ),
            );
        }
        eprintln!(
            "rk: session {id}: agent {agent} of the workspace daemon{}",
            match opening {
                Opening::New => "",
                Opening::Stored { replay: true, .. } => " (loaded)",
                Opening::Stored { replay: false, .. } => " (resumed)",
            }
        );
        Ok((id, described))
    }

    /// `session/new`'s answer for an opened session.
    #[must_use]
    pub(super) fn new_answer(id: String, described: &Described) -> NewSessionResponse {
        NewSessionResponse {
            session_id: id,
            modes: Some(described.modes()),
            config_options: Some(described.options()),
        }
    }

    /// `session/load`'s and `session/resume`'s answer.
    #[must_use]
    pub(super) fn load_answer(described: &Described) -> LoadSessionResponse {
        LoadSessionResponse {
            modes: Some(described.modes()),
            config_options: Some(described.options()),
        }
    }

    /// `session/list`: the workspace's conversations, last used first, a
    /// page at a time. Nothing is served by it: without a `cwd` it lists
    /// the served workspace (none yet: an empty page); with the served
    /// workspace's `cwd` the same; with another workspace's `cwd` while one
    /// is served, none; with a `cwd` while none is served, that
    /// workspace's daemon is reached (or started) to list them and kept as
    /// the spare ([`super::Setting::spare`]), which the first session of
    /// that workspace takes over and anything else departs.
    pub(super) async fn list(
        self: &Arc<Self>,
        request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, RpcError> {
        if !self.initialized.load(Ordering::SeqCst) {
            return Err(refusal(
                code::INVALID_REQUEST,
                "call initialize before session/list",
            ));
        }
        let mut setting = self.setting.lock().await;
        if setting.closing {
            return Err(shutting_down());
        }
        let served = setting.workspace.as_ref().map(|ws| ws.root.clone());
        match (&request.cwd, served) {
            (None, None) => Ok(nothing()),
            (Some(cwd), Some(served)) if self.resolve(cwd)?.root != served => Ok(nothing()),
            (_, Some(served)) => {
                self.reach(&mut setting).await?;
                let Some(daemon) = setting.daemon.as_mut() else {
                    return Err(refusal(code::INTERNAL_ERROR, "no daemon"));
                };
                let rows = conversations(daemon).await?;
                page(&listable(rows), &served, request.cursor.as_deref())
            }
            (Some(cwd), None) => {
                let workspace = self.resolve(cwd)?;
                // A spare of another workspace goes first.
                if setting
                    .spare
                    .as_ref()
                    .is_some_and(|(root, _)| root != &workspace.root)
                {
                    for line in setting.depart_spare(&self.child).await {
                        eprintln!("rk: {line}");
                    }
                }
                if setting.spare.is_none() {
                    let reached = daemon::Daemon::reach(workspace.place.clone())
                        .await
                        .map_err(|err| {
                            refusal(
                                code::INTERNAL_ERROR,
                                format!(
                                    "the workspace daemon could not be reached or started: {err}"
                                ),
                            )
                        })?;
                    if let Some(pid) = reached.child() {
                        self.child.store(pid, Ordering::SeqCst);
                    }
                    setting.spare = Some((workspace.root.clone(), reached));
                }
                let Some((_, spare)) = setting.spare.as_mut() else {
                    return Err(refusal(code::INTERNAL_ERROR, "no daemon"));
                };
                // Kept, serving nothing: the session that usually follows
                // a list takes it over.
                let rows = conversations(spare).await?;
                page(&listable(rows), &workspace.root, request.cursor.as_deref())
            }
        }
    }
}

/// What a session task starts with.
struct StartArgs {
    id: String,
    peer: Peer,
    connection: Arc<Connection>,
    notes: tokio::sync::mpsc::UnboundedReceiver<Notification>,
    stream: String,
    session: SessionId,
    workspace: std::path::PathBuf,
    root: crate::paths::ProjectRoot,
    described: Described,
    config: Option<Arc<meerkat_core::Config>>,
}

/// Start the session's task: its handle.
fn start(args: StartArgs, leaving: daemon::Leaving) -> Handle {
    let StartArgs {
        id,
        peer,
        connection,
        notes,
        stream,
        session,
        workspace,
        root,
        described,
        config,
    } = args;
    let (task_session, commands, open) = Session::new(Setup {
        id: id.clone(),
        peer: peer.clone(),
        daemon: connection,
        notes,
        stream,
        session,
        workspace,
        root,
        described,
        config,
    });
    let run = tokio::spawn(task_session.run());
    let task = run.abort_handle();
    // A task that panics or ends early answers what it left open.
    tokio::spawn(session::watch(run, Arc::clone(&open), peer, id));
    Handle {
        commands,
        leaving,
        task,
        open,
    }
}

/// Follow the agent attached on `connection`: its conversation (`target`'s,
/// switched back to it when its agent moved on), its stream open, its
/// history replayed when asked, what it shows read.
async fn follow(
    connection: &Arc<Connection>,
    target: Option<&SessionId>,
    replay: bool,
    peer: &Peer,
    workspace: &std::path::Path,
) -> Result<Followed, RpcError> {
    let opened = tokio::time::timeout(OPEN_TIMEOUT, async {
        connection
            .call(protocol::engine::INITIALIZE, serde_json::json!({}))
            .await?;
        let mut session = connection
            .session()
            .cloned()
            .ok_or(ClientError::NoSession)?;
        // The owner moved on to another conversation since: back to this
        // one, as `--resume` switches (refused while it runs).
        if let Some(target) = target
            && &session != target
        {
            session = remote::switch(connection, Some(target)).await?.0;
        }
        let stream = remote::open_stream(connection, None).await?;
        Ok::<_, ClientError>((session, stream))
    })
    .await
    .unwrap_or(Err(ClientError::Timeout("opening the agent's stream")))
    .map_err(|err| {
        refusal(
            code::INTERNAL_ERROR,
            format!("the session's conversation could not be followed: {err}"),
        )
    })?;
    let (session, stream) = opened;
    if replay {
        replay_history(connection, &session, &session.to_string(), peer, workspace).await?;
    }
    let described = session::describe(connection, &session).await;
    Ok(Followed {
        session,
        stream,
        described,
    })
}

/// A load or resume of `id`, open in this process as `here`: its agent
/// switched back to `target` when it moved on (refused while a prompt of
/// it runs), the history replayed when asked, what it shows read.
async fn reopen_here(
    here: Here,
    target: &SessionId,
    id: &str,
    replay: bool,
    peer: &Peer,
    workspace: &std::path::Path,
) -> Result<(String, Described), RpcError> {
    let (prompt, conversation) = {
        let open = here.open.lock();
        (open.prompt.is_some(), open.conversation.clone())
    };
    if prompt {
        return Err(refusal(
            code::INVALID_REQUEST,
            format!(
                "session {id} is open here with a prompt running; wait for its answer or cancel it"
            ),
        ));
    }
    // Where its agent is now is the daemon's to say: this process hears
    // of a move by a push, and a load that comes before that push would
    // take the agent for still being on `target` and switch nothing.
    let conversation = agent_conversation(&here.connection).await.or(conversation);
    if conversation.as_ref() != Some(target) {
        tokio::time::timeout(OPEN_TIMEOUT, remote::switch(&here.connection, Some(target)))
            .await
            .unwrap_or(Err(ClientError::Timeout("switching the agent back")))
            .map_err(|err| {
                refusal(
                    code::INVALID_REQUEST,
                    format!(
                        "session {id}'s agent works on another conversation now and was not switched back to it: {err}"
                    ),
                )
            })?;
    }
    if replay {
        replay_history(&here.connection, target, id, peer, workspace).await?;
    }
    let described = session::describe(&here.connection, target).await;
    // Told only once the session follows `target` (else the switch's push
    // has it described again).
    let _ = here.commands.send(Command::Described {
        session: target.clone(),
        described: described.clone(),
        answer: None,
    });
    Ok((id.to_string(), described))
}

/// The conversation the agent of `connection` runs as now, as the daemon's
/// status says (`None`: it could not be read).
async fn agent_conversation(connection: &Connection) -> Option<SessionId> {
    let status = tokio::time::timeout(
        OPEN_TIMEOUT,
        remote::call::<protocol::method::Status>(connection, &protocol::Empty {}),
    )
    .await
    .ok()?
    .ok()?;
    status
        .agents
        .into_iter()
        .find(|row| row.name == connection.agent())
        .and_then(|row| row.session_id)
}

/// Replay conversation `session`'s committed messages to `peer` as session
/// `id`'s updates ([`super::replay`]), waiting whenever more than the
/// backlog's bound is queued for the editor; stopped when nothing reaches
/// the editor any more.
async fn replay_history(
    connection: &Connection,
    session: &SessionId,
    id: &str,
    peer: &Peer,
    workspace: &std::path::Path,
) -> Result<(), RpcError> {
    let messages = tokio::time::timeout(
        OPEN_TIMEOUT,
        remote::call::<protocol::method::Transcript>(
            connection,
            &protocol::SessionParams {
                session_id: session.clone(),
            },
        ),
    )
    .await
    .unwrap_or(Err(ClientError::Timeout("reading the conversation")))
    .map_err(|err| {
        refusal(
            code::INTERNAL_ERROR,
            format!("the conversation could not be read: {err}"),
        )
    })?
    .messages;
    let backlog = peer.backlog();
    let mut replay = super::replay::Replay::new(workspace);
    let send = |updates: Vec<super::schema::SessionUpdate>| {
        for update in updates {
            peer.notify(
                method::SESSION_UPDATE,
                &SessionNotification {
                    session_id: id.to_string(),
                    update,
                },
            );
        }
    };
    for message in &messages {
        if backlog.drained().await == Drained::Closed {
            return Err(shutting_down());
        }
        send(replay.message(message));
    }
    send(replay.finish());
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::daemon::conversations::Listed;

    fn row(n: u64, messages: Option<usize>) -> Listed {
        Listed {
            session_id: SessionId::new(),
            agent: "main-a".into(),
            in_use: None,
            last_used: 1_764_892_800 + n,
            messages,
            title: Some(format!("task {n}\u{202e}")),
            current: false,
        }
    }

    /// The list pages by an offset cursor, names each conversation by its
    /// id with its title cleaned and its last use as RFC 3339; an empty
    /// conversation is not listed; a cursor this side did not write is
    /// `-32602`.
    #[test]
    fn the_list_pages_the_conversations() {
        let rows: Vec<Listed> = (0..(LIST_PAGE as u64 + 3))
            .map(|n| row(n, Some(2)))
            .collect();
        let cwd = std::path::Path::new("/ws");
        let first = page(&rows, cwd, None).unwrap();
        assert_eq!(first.sessions.len(), LIST_PAGE);
        assert_eq!(first.next_cursor.as_deref(), Some("50"));
        assert_eq!(first.sessions[0].session_id, rows[0].session_id.to_string());
        assert_eq!(
            first.sessions[0].updated_at.as_deref(),
            Some("2025-12-05T00:00:00Z")
        );
        assert!(
            !first.sessions[0]
                .title
                .as_ref()
                .unwrap()
                .contains('\u{202e}')
        );
        let last = page(&rows, cwd, first.next_cursor.as_deref()).unwrap();
        assert_eq!(last.sessions.len(), 3);
        assert_eq!(last.next_cursor, None);
        assert_eq!(page(&rows, cwd, Some("x")).unwrap_err().code, -32602);
        assert_eq!(page(&rows, cwd, Some("999")).unwrap_err().code, -32602);
        let unread_untitled = Listed {
            title: None,
            ..row(3, None)
        };
        assert_eq!(
            listable(vec![row(1, Some(0)), row(2, None), unread_untitled]).len(),
            1
        );
    }

    /// A replay stops once nothing reaches the editor any more (its
    /// writer is gone with the backlog over the bound), never waiting for
    /// it: the leave that follows cannot hang on it.
    #[tokio::test]
    async fn a_closed_backlog_releases_its_waiters() {
        let backlog = Arc::new(super::super::rpc::Backlog::default());
        let (out, _written) = tokio::sync::mpsc::unbounded_channel();
        let peer = super::super::rpc::Rpc::new(futures::stream::empty(), out).peer();
        // Over the bound, written by nobody.
        peer.notify("x", &"y".repeat(super::super::rpc::MAX_BACKLOG_BYTES));
        let backlog_of_peer = peer.backlog();
        assert!(backlog_of_peer.over());
        let waiter = tokio::spawn({
            let backlog = Arc::clone(&backlog_of_peer);
            async move { backlog.drained().await }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        backlog_of_peer.close();
        assert_eq!(waiter.await.unwrap(), Drained::Closed);
        assert!(!backlog_of_peer.over(), "nobody waits once closed");
        assert_eq!(backlog.drained().await, Drained::Room);
    }
}
