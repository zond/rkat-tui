//! The workspace's daemon for `rkat-tui --acp`: found or started, attached
//! once per session, and left at the end as the process model says.
//!
//! - Without `--detach` the agent is visibly this process's: a daemon that
//!   runs already for the workspace is attached to and left running at the
//!   end; otherwise `rkat-tui-mob` is started as an ordinary child of this
//!   process ([`Launch::Child`]: the same process group, so the editor's
//!   process tree shows it), and stopped when the editor's connection ends,
//!   as `/quit` stops a daemon its client started ([`depart`]).
//! - With `--detach` it is started on demand as the TUI starts it
//!   (detached), and every agent is left running with its detach recorded,
//!   as `/detach` does.
//!
//! What this says goes to standard error, never standard output.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::cli::AttachMode;
use crate::client::launch::{self, Decision, Launch};
use crate::client::transport::{ATTACH_TIMEOUT, Connection, Notification};
use crate::client::{ClientError, SpawnPlan, remote};
use crate::daemon::endpoint::Endpoint;
use crate::daemon::protocol::{self, AgentChoice, method};

/// How long one leave call may take.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a stopping child daemon may take to exit (its stop waits for
/// the realm's databases to close).
const EXIT_TIMEOUT: Duration = Duration::from_mins(1);

/// Where the workspace's daemon is found and how it is started.
#[derive(Debug, Clone)]
pub struct Place {
    /// Its endpoint files, in the order they are probed.
    pub files: Vec<PathBuf>,
    /// How to start it.
    pub spawn: SpawnPlan,
    /// Detached, or this process's child.
    pub launch: Launch,
    /// How long a started daemon may take to write its endpoint
    /// ([`launch::START_TIMEOUT`]).
    pub start_timeout: Duration,
}

/// How long a child daemon that is told to stop (SIGTERM) may take before
/// it is killed.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// Whether the daemon behind `endpoint` is the one this process started
/// as `child`: another start that won the race writes its own pid.
#[must_use]
pub fn is_ours(endpoint: &Endpoint, child: u32) -> bool {
    endpoint.pid == child
}

/// Stop the child daemon `pid` this process started (SIGTERM, then after
/// [`STOP_GRACE`] SIGKILL) and wait until its reaper saw it exit: what to
/// say of it.
async fn stop_child(
    pid: u32,
    mut exited: tokio::sync::oneshot::Receiver<launch::DaemonExit>,
) -> String {
    if let Ok(exit) = exited.try_recv() {
        return format!(
            "the daemon this process started (pid {pid}) had exited ({})",
            exit.status
        );
    }
    signal(pid, false);
    match tokio::time::timeout(STOP_GRACE, &mut exited).await {
        Ok(Ok(exit)) => {
            return format!(
                "stopped the daemon this process started (pid {pid}): {}",
                exit.status
            );
        }
        Ok(Err(_)) => {
            return format!("the daemon this process started (pid {pid}) is no longer followed");
        }
        Err(_) => {}
    }
    signal(pid, true);
    match tokio::time::timeout(STOP_GRACE, exited).await {
        Ok(Ok(exit)) => format!(
            "killed the daemon this process started (pid {pid}): {}",
            exit.status
        ),
        _ => format!("the daemon this process started (pid {pid}) did not exit even when killed"),
    }
}

/// SIGTERM (`kill`: SIGKILL) to `pid`, a child of this process.
pub fn signal(pid: u32, kill: bool) {
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return;
        };
        let signal = if kill {
            nix::sys::signal::Signal::SIGKILL
        } else {
            nix::sys::signal::Signal::SIGTERM
        };
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), signal);
    }
    #[cfg(not(unix))]
    let _ = (pid, kill);
}

/// Whether the daemon this process started (`ours`, its pid) and attached
/// no session to may be stopped, by what it says of itself (`status`, read
/// by a probe): only when it is that one, no client is attached and no
/// agent runs detached. `Err` says why not.
///
/// # Errors
///
/// Why it is left running.
pub fn may_stop_unused(status: &protocol::Status, ours: u32) -> Result<(), String> {
    if status.pid != ours {
        return Err(format!(
            "it is pid {}, not the daemon this process started (pid {ours})",
            status.pid
        ));
    }
    if status.clients > 0 || status.agents.iter().any(|row| row.clients > 0) {
        return Err(format!("{} client(s) are attached to it", status.clients));
    }
    if status.detached || status.agents.iter().any(|row| row.detached) {
        return Err("an agent runs in it without a client (detached)".to_string());
    }
    Ok(())
}

/// A daemon this process started.
#[derive(Debug)]
struct Started {
    pid: u32,
    /// How it exited, once it does.
    exited: tokio::sync::oneshot::Receiver<launch::DaemonExit>,
}

/// The workspace's daemon, as this process reached it.
#[derive(Debug)]
pub struct Daemon {
    place: Place,
    endpoint: Endpoint,
    started: Option<Started>,
    /// The start token, until the first attach presents it (that client is
    /// the daemon's owner).
    token: Option<String>,
}

/// One session's attach.
#[derive(Debug)]
pub struct Attached {
    pub connection: Connection,
    pub notes: tokio::sync::mpsc::UnboundedReceiver<Notification>,
    /// It presented the start token: the client that started the daemon.
    pub owner: bool,
}

impl Daemon {
    /// The daemon that answers at `place`, else one started there.
    ///
    /// # Errors
    ///
    /// [`ClientError`] when none could be started or it did not come up.
    pub async fn reach(place: Place) -> Result<Self, ClientError> {
        match launch::decide(launch::probe_any(&place.files).await, AttachMode::Auto) {
            Decision::Attach(endpoint) => {
                if let Some(text) = launch::unapplied_warning(&place.spawn.argv) {
                    eprintln!("rkat-tui: {text}");
                }
                eprintln!(
                    "rkat-tui: attaching to the workspace's running daemon (pid {}); it keeps running when the editor disconnects",
                    endpoint.pid
                );
                Ok(Self {
                    place,
                    endpoint,
                    started: None,
                    token: None,
                })
            }
            Decision::Start | Decision::Refuse => {
                let token = crate::daemon::endpoint::new_token()
                    .map_err(|err| ClientError::Protocol(err.to_string()))?;
                let plan = &place.spawn;
                let mut warn = |text: String| eprintln!("rkat-tui: {text}");
                let mut started =
                    launch::start(plan, &place.files, Some(&token), place.launch, &mut warn)?;
                eprintln!(
                    "rkat-tui: started rkat-tui-mob (pid {}{}, {}; output in {})",
                    started.pid,
                    started.scope_words(),
                    match place.launch {
                        Launch::Child =>
                            "a child of this process, stopped when the editor disconnects",
                        Launch::Detached =>
                            "detached, it keeps running when the editor disconnects",
                    },
                    plan.log.display()
                );
                let waited = launch::wait(
                    &mut started,
                    plan,
                    &place.files,
                    Some(&token),
                    place.launch,
                    place.start_timeout,
                    &mut warn,
                )
                .await;
                let launch::Started { pid, exited, .. } = started;
                let child = place.launch == Launch::Child;
                match waited {
                    Ok(endpoint) if is_ours(&endpoint, pid) => Ok(Self {
                        place,
                        endpoint,
                        started: Some(Started { pid, exited }),
                        token: Some(token),
                    }),
                    // Another start won the race: that daemon is attached
                    // to as one this process did not start (no token of
                    // ours, never stopped by it); ours is stopped.
                    Ok(endpoint) => {
                        eprintln!(
                            "rkat-tui: another rkat-tui-mob (pid {}) came up first for this workspace; attaching to it",
                            endpoint.pid
                        );
                        if child {
                            eprintln!("rkat-tui: {}", stop_child(pid, exited).await);
                        }
                        Ok(Self {
                            place,
                            endpoint,
                            started: None,
                            token: None,
                        })
                    }
                    Err(err) => {
                        // A child that did not come up is not left behind.
                        if child {
                            eprintln!("rkat-tui: {}", stop_child(pid, exited).await);
                        }
                        Err(err)
                    }
                }
            }
        }
    }

    /// The pid of the daemon when this process started it as its child.
    #[must_use]
    pub fn child(&self) -> Option<u32> {
        self.started
            .as_ref()
            .filter(|_| self.place.launch == Launch::Child)
            .map(|started| started.pid)
    }

    /// Attach for one session, to the agent `choice` names (a new one, or
    /// the one that owns a conversation, as `--resume` attaches). A daemon
    /// that stopped since it was reached is reached again first (started
    /// when none answers).
    ///
    /// # Errors
    ///
    /// [`ClientError`] when the daemon cannot be reached or refuses.
    pub async fn attach(&mut self, choice: &AgentChoice) -> Result<Attached, ClientError> {
        match self.attach_once(choice).await {
            Err(ClientError::Connect { .. }) => {
                self.reach_again().await?;
                self.attach_once(choice).await
            }
            other => other,
        }
    }

    /// A probe of the daemon (a connection bound to no agent, which is no
    /// client of it), reached again first when it stopped.
    ///
    /// # Errors
    ///
    /// [`ClientError`] when the daemon cannot be reached.
    pub async fn probe(
        &mut self,
    ) -> Result<
        (
            Connection,
            tokio::sync::mpsc::UnboundedReceiver<Notification>,
        ),
        ClientError,
    > {
        match Connection::attach_as(&self.endpoint, ATTACH_TIMEOUT, None, true).await {
            Err(ClientError::Connect { .. }) => {
                self.reach_again().await?;
                Connection::attach_as(&self.endpoint, ATTACH_TIMEOUT, None, true).await
            }
            other => other,
        }
    }

    async fn reach_again(&mut self) -> Result<(), ClientError> {
        let place = self.place.clone();
        let again = Self::reach(place).await?;
        // The child that is gone was reaped; a new one replaces it.
        *self = again;
        Ok(())
    }

    async fn attach_once(&mut self, choice: &AgentChoice) -> Result<Attached, ClientError> {
        let token = self.token.clone();
        let (connection, notes) = Connection::attach_to(
            &self.endpoint,
            ATTACH_TIMEOUT,
            token.as_deref(),
            false,
            Some(choice.clone()),
        )
        .await?;
        let owner = self.token.take().is_some();
        Ok(Attached {
            connection,
            notes,
            owner,
        })
    }
}

/// One session's connection as the end of the editor's connection finds
/// it.
#[derive(Debug, Clone)]
pub struct Leaving {
    pub connection: Arc<Connection>,
    pub owner: bool,
}

/// Leave the daemon at the end of the editor's connection: with `detach`
/// every agent stays (its detach recorded); otherwise each session quits
/// as `/quit` does (the owner's last, so a daemon this process started and
/// nobody else uses stops, its agents retired), and a quit the daemon
/// would ask the user about detaches instead. A started child is waited for
/// when it stops. Returns what to say.
pub async fn depart(
    daemon: Option<Daemon>,
    mut sessions: Vec<Leaving>,
    detach: bool,
) -> Vec<String> {
    let mut said = Vec::new();
    let Some(daemon) = daemon else {
        return said;
    };
    // The owner quits last: with the others gone it is the last client.
    sessions.sort_by_key(|leaving| leaving.owner);
    let mut stopping = false;
    for leaving in &sessions {
        let (line, stopped) = leave_session(leaving, detach).await;
        stopping |= stopped;
        said.push(line);
    }
    let Some(started) = daemon.started else {
        return said;
    };
    if daemon.place.launch == Launch::Detached {
        return said;
    }
    if sessions.is_empty() && !detach {
        // Started for a session that never attached: stopped only on the
        // daemon's own word that nobody else uses it.
        stopping = stop_unused(&daemon.endpoint, started.pid, &mut said).await;
    }
    if stopping {
        match tokio::time::timeout(EXIT_TIMEOUT, started.exited).await {
            Ok(Ok(exit)) => said.push(format!(
                "the daemon (pid {}) exited ({})",
                started.pid, exit.status
            )),
            Ok(Err(_)) => {}
            Err(_) => said.push(format!(
                "the daemon (pid {}) did not exit within {} s; `kill {}` stops it",
                started.pid,
                EXIT_TIMEOUT.as_secs(),
                started.pid
            )),
        }
    }
    said
}

/// Leave the daemon for one session (`detach`: its agent stays, its detach
/// recorded; else `/quit`'s rules, a question detaching instead): what to
/// say.
pub async fn depart_one(leaving: &Leaving, detach: bool) -> String {
    leave_session(leaving, detach).await.0
}

/// [`depart_one`], and whether the daemon stops.
async fn leave_session(leaving: &Leaving, detach: bool) -> (String, bool) {
    let agent = leaving.connection.agent().to_string();
    if detach {
        return (
            match leave(&leaving.connection, false).await {
                Ok(_) => format!(
                    "detached: agent {agent} keeps running in the workspace daemon; rkat-tui -c attaches to it"
                ),
                Err(err) => format!("detached; the daemon was not told ({err}) and keeps running"),
            },
            false,
        );
    }
    match leave(&leaving.connection, true).await {
        Ok(Left::Quit(protocol::QuitOutcome::Terminated)) => (
            "stopped the workspace daemon; its agents retired, their conversations stay"
                .to_string(),
            true,
        ),
        Ok(Left::Quit(protocol::QuitOutcome::Retired { .. })) => (
            format!("agent {agent} retired; its conversation stays (rkat-tui --resume lists it)"),
            false,
        ),
        Ok(Left::Quit(protocol::QuitOutcome::Left { .. })) => (
            format!("left agent {agent} to the other clients attached to it"),
            false,
        ),
        Ok(Left::Quit(protocol::QuitOutcome::Ask { reason, .. })) => (
            match leave(&leaving.connection, false).await {
                Ok(_) => format!(
                    "the workspace daemon keeps running ({reason}): agent {agent} was detached; rkat-tui -c attaches to it"
                ),
                Err(err) => format!(
                    "the workspace daemon keeps running ({reason}); the detach was not recorded ({err})"
                ),
            },
            false,
        ),
        Ok(Left::Detached) => (format!("agent {agent} detached"), false),
        Err(err) => (
            format!(
                "agent {agent}: the daemon did not answer the quit ({err}); it may still be running: rkat-tui --list shows it"
            ),
            false,
        ),
    }
}

/// What a leave call did.
#[derive(Debug)]
enum Left {
    Quit(protocol::QuitOutcome),
    Detached,
}

/// `rkat/quit` (`quit`) or `rkat/detach` on `connection`, bounded.
async fn leave(connection: &Connection, quit: bool) -> Result<Left, ClientError> {
    let empty = protocol::Empty {};
    let call = async {
        if quit {
            remote::call::<method::Quit>(connection, &empty)
                .await
                .map(Left::Quit)
        } else {
            remote::call::<method::Detach>(connection, &empty)
                .await
                .map(|_| Left::Detached)
        }
    };
    tokio::time::timeout(LEAVE_TIMEOUT, call)
        .await
        .unwrap_or(Err(ClientError::Timeout("leaving the daemon")))
}

/// Stop the daemon at `endpoint` this process started (as child `ours`)
/// and no session attached to: a probe reads its status, and only when
/// [`may_stop_unused`] holds is it asked to shut down. Whether it was.
async fn stop_unused(endpoint: &Endpoint, ours: u32, said: &mut Vec<String>) -> bool {
    let stopped = async {
        let (connection, _notes) =
            Connection::attach_as(endpoint, ATTACH_TIMEOUT, None, true).await?;
        let status = remote::call::<method::Status>(&connection, &protocol::Empty {}).await?;
        if let Err(why) = may_stop_unused(&status, ours) {
            return Err(ClientError::Protocol(format!("it keeps running: {why}")));
        }
        remote::call::<method::Shutdown>(&connection, &protocol::ShutdownParams { retire: true })
            .await
    };
    match tokio::time::timeout(LEAVE_TIMEOUT, stopped).await {
        Ok(Ok(_) | Err(ClientError::Disconnected)) => true,
        Ok(Err(err)) => {
            said.push(format!(
                "the daemon (pid {}) this process started was not stopped: {err}",
                endpoint.pid
            ));
            false
        }
        Err(_) => {
            said.push(format!(
                "the daemon (pid {}) this process started did not answer the stop",
                endpoint.pid
            ));
            false
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(pid: u32, clients: usize, agents: serde_json::Value) -> protocol::Status {
        serde_json::from_value(json!({
            "workspace": "/w", "pid": pid, "started_at": "2026-12-05T00:00:00Z",
            "clients": clients, "detached": false, "owner": false, "running": false,
            "agents": agents
        }))
        .unwrap()
    }

    /// A daemon is stopped unused only on its own word that it is the child
    /// this process started, nobody is attached and no agent runs
    /// detached in it.
    #[test]
    fn stop_unused_leaves_a_daemon_with_clients_running() {
        let idle = json!([{"name": "main-a", "clients": 0, "detached": false}]);
        assert_eq!(may_stop_unused(&status(7, 0, idle.clone()), 7), Ok(()));
        let used = may_stop_unused(
            &status(
                7,
                1,
                json!([{"name": "main-a", "clients": 1, "detached": false}]),
            ),
            7,
        );
        assert!(used.unwrap_err().contains("attached"));
        let detached = may_stop_unused(
            &status(
                7,
                0,
                json!([{"name": "main-a", "clients": 0, "detached": true}]),
            ),
            7,
        );
        assert!(detached.unwrap_err().contains("detached"));
        let other = may_stop_unused(&status(8, 0, idle), 7);
        assert!(
            other
                .unwrap_err()
                .contains("not the daemon this process started")
        );
    }

    /// A daemon whose endpoint names another pid than the child this
    /// process started won the start race: not ours.
    #[test]
    fn our_child_that_lost_the_start_race_is_not_ours() {
        let endpoint = |pid| Endpoint {
            address: "127.0.0.1:9".parse().unwrap(),
            token: "t".into(),
            pid,
            workspace: None,
            started_at: None,
        };
        assert!(is_ours(&endpoint(41), 41));
        assert!(!is_ours(&endpoint(42), 41));
    }

    /// A child daemon that never writes its endpoint is stopped and reaped
    /// when the start gives up: no process is left behind.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_child_daemon_that_never_comes_up_is_stopped_and_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let place = Place {
            files: vec![dir.path().join("mob.endpoint")],
            spawn: SpawnPlan {
                program: PathBuf::from("/bin/sh"),
                argv: vec![
                    "-c".into(),
                    format!("echo $$ > {}; exec sleep 60", pidfile.display()).into(),
                ],
                log: launch::daemon_log(dir.path()),
                scope: crate::client::scope::ScopePlan::None,
            },
            launch: Launch::Child,
            start_timeout: Duration::from_secs(2),
        };
        let reached = Daemon::reach(place).await;
        assert!(
            matches!(reached, Err(ClientError::NeverCameUp { .. })),
            "{reached:?}"
        );
        let pid = std::fs::read_to_string(&pidfile).unwrap();
        // Reaped: not even a zombie entry is left.
        assert!(
            !std::path::Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "pid {pid} is left behind"
        );
    }
}
