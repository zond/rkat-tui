//! Conversations: `/new` and `/resume` over the mob, one agent at a
//! time.
//!
//! An agent is one member identity of the daemon's mob (`tui/main-<id>`,
//! [`super::agents`]) whatever it talks about; a conversation is the
//! session that identity runs as. `/new` retires the member (the engine
//! archives its session) and spawns the identity again, fresh; `/resume`
//! retires it and spawns it on an earlier session of its own
//! (`MemberLaunchMode::Resume`, which revives the archived session). The
//! identity, its approval gate, the `rkat/*` methods, the catch-up and
//! every client's addressing stay as they were: only the member's
//! `current_session_id` moves, which clients read with `mob/member_status`.
//!
//! A session belongs to the identity that ran it: the engine refuses to
//! seat another identity on it (`ResumeSessionBoundToAnotherMember`, its
//! durable `comms_name` names the first), so `/resume` offers another
//! agent's conversation only through that agent, and a conversation whose
//! agent quit is seated again under that agent's name.
//!
//! The engine keeps no list of a member's earlier sessions, so the daemon
//! records each session an agent ran as in
//! `<realm>/conversations.json` ([`Log`], with the agent's name; read
//! strictly, a log that cannot be read stops the daemon's start); `/resume` offers those, newest first,
//! with their first message read from the session's committed history
//! (`SessionServiceHistoryExt::read_history`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use meerkat_core::{Message, SessionHistoryQuery, SessionId, TranscriptUserRole};
use meerkat_mob::{AgentIdentity, MemberLaunchMode, MobId, MobRuntimeMode, SpawnMemberSpec};
use meerkat_mob_mcp::MobMcpState;
use serde::{Deserialize, Serialize};

use super::seat_gate::SeatGate;
use super::{AGENT_PROFILE, MOB_ID};
use crate::approval::engine::TranscriptSnapshot;
use crate::approval::transcript::{StoredTranscript, StoredWords};
use crate::mobs::{HelperKey, HelperRegistry};

/// The conversation log's file name in the realm.
pub const LOG_NAME: &str = "conversations.json";

/// How long a conversation's title may be.
const TITLE_CHARS: usize = 72;

/// How many leading messages [`Conversations::list`] reads per
/// conversation for its title (the count comes from the page's metadata).
pub const TITLE_PAGE: usize = 16;

/// How many pages of [`TITLE_PAGE`] messages [`Conversations::list`]
/// reads at most looking for a conversation's first user message.
pub const TITLE_PAGES: usize = 8;

/// The directory in the realm of each conversation's classifier
/// transcript, one `<session>.json` each: the user's words it keeps and,
/// from version [`TRANSCRIPT_VERSION`], the whole transcript
/// ([`Conversations`] as the engine's
/// [`crate::approval::engine::TranscriptStore`]).
pub const WORDS_DIR: &str = "tui_user_words";

/// The version of a words file that holds the whole transcript; version 1
/// (up to 0.1.19) holds the user's words alone.
pub const TRANSCRIPT_VERSION: u32 = 2;

/// A conversation's stored words of the user's, oldest first, and (from
/// [`TRANSCRIPT_VERSION`]) its transcript, as read. A build up to 0.1.19
/// reads the words of a version 2 file and ignores the rest.
#[derive(Debug, Deserialize)]
struct WordsFile {
    version: u32,
    /// The conversation the transcript is of (version 2).
    #[serde(default)]
    session: Option<String>,
    words: Vec<String>,
    /// The user's older messages kept from those the budget pushed out
    /// (`approval::standing`); absent means none.
    #[serde(default)]
    kept: Vec<String>,
    /// The transcript ([`StoredTranscript`], version 2): parsed apart, so a
    /// transcript that does not parse leaves the words.
    #[serde(default)]
    transcript: Option<serde_json::Value>,
}

/// [`WordsFile`] as this build writes it.
#[derive(Debug, Serialize)]
struct WordsFileOut<'a> {
    version: u32,
    session: String,
    words: &'a [String],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    kept: &'a [String],
    transcript: &'a StoredTranscript,
}

/// What a conversation's words file gives a seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredReview {
    /// The whole transcript, as it was stored (version 2, of this
    /// conversation).
    Transcript(TranscriptSnapshot),
    /// The user's words alone (version 1, a file of another version, one
    /// whose transcript does not parse; none when there is no usable
    /// file): the transcript is rebuilt from the stored session.
    Words(StoredWords),
}

/// What the words file `bytes` of `session` gives (blank words left out).
///
/// # Errors
///
/// The bytes are no [`WordsFile`].
pub(crate) fn parse_words_file(
    bytes: &[u8],
    session: &SessionId,
) -> Result<StoredReview, serde_json::Error> {
    let present = |words: Vec<String>| -> Vec<String> {
        words
            .into_iter()
            .filter(|word| !word.trim().is_empty())
            .collect()
    };
    let file = serde_json::from_slice::<WordsFile>(bytes)?;
    let words = StoredWords {
        kept: present(file.kept),
        words: present(file.words),
    };
    if file.version != TRANSCRIPT_VERSION {
        if file.version != 1 {
            tracing::warn!(%session, version = file.version, "a stored transcript of another version: the conversation is read to rebuild it");
        }
        return Ok(StoredReview::Words(words));
    }
    if file.session.as_deref() != Some(session.to_string().as_str()) {
        tracing::warn!(%session, stored = ?file.session, "a stored transcript names another conversation: it is not used");
        return Ok(StoredReview::Words(StoredWords::default()));
    }
    match file
        .transcript
        .map(serde_json::from_value::<StoredTranscript>)
    {
        Some(Ok(transcript)) => Ok(StoredReview::Transcript(TranscriptSnapshot {
            words,
            transcript,
        })),
        Some(Err(err)) => {
            tracing::warn!(%session, error = %err, "a stored transcript does not parse: the conversation is read to rebuild it");
            Ok(StoredReview::Words(words))
        }
        None => Ok(StoredReview::Words(words)),
    }
}

/// How many conversations [`Conversations::list`] reads at once.
const LIST_READS: usize = 8;

/// The conversation log cannot be read.
#[derive(Debug, thiserror::Error)]
#[error("cannot read the conversation log {}: {why}", file.display())]
pub struct LogError {
    pub file: PathBuf,
    pub why: String,
}

/// `value` as the log file's bytes (pretty JSON), or `None`, logged, when
/// it does not serialize: then nothing is written, never an empty log
/// that the strict reader refuses at the next start.
fn log_bytes<T: serde::Serialize>(value: &T) -> Option<Vec<u8>> {
    match serde_json::to_vec_pretty(value) {
        Ok(bytes) => Some(bytes),
        Err(err) => {
            tracing::warn!(error = %err, "cannot serialize the conversation log; it is not written");
            None
        }
    }
}

/// Whether `messages` hold a user turn.
#[must_use]
pub fn has_user_turn(messages: &[Message]) -> bool {
    messages
        .iter()
        .any(|message| matches!(message, Message::User(_)))
}

/// One conversation an agent ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub session_id: SessionId,
    /// The agent (member identity) that ran it; a session belongs to it.
    pub agent: String,
    /// When it was first seated (Unix seconds).
    pub started_at: u64,
    /// When it was last made current (Unix seconds).
    pub last_used: u64,
}

/// The conversation log (`conversations.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Log {
    /// Every conversation, oldest touched first (see [`Log::touch`]).
    pub sessions: Vec<Entry>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Log {
    /// The log in the realm at `realm_root`.
    #[must_use]
    pub fn path(realm_root: &Path) -> PathBuf {
        realm_root.join(LOG_NAME)
    }

    /// Read `path` strictly: `None` when there is no file, [`LogError`] when
    /// it cannot be read or parsed.
    pub fn read(path: &Path) -> Result<Option<Self>, LogError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(LogError {
                    file: path.to_path_buf(),
                    why: err.to_string(),
                });
            }
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|err| LogError {
                file: path.to_path_buf(),
                why: err.to_string(),
            })
    }

    /// Write the log to `path` (0600, by rename; tests).
    #[cfg(test)]
    fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = log_bytes(self).ok_or("the log does not serialize")?;
        crate::paths::write_atomic(path, &bytes, crate::paths::FileMode::Private, None)
            .map_err(|err| err.to_string())
    }

    /// `session` is `agent`'s current one now, or was just used: recorded
    /// when new, else its `last_used` moved and the entry moved last (the
    /// log's order breaks a tie of seconds).
    pub fn touch(&mut self, session: &SessionId, agent: &str) {
        let at = now();
        match self.sessions.iter().position(|e| &e.session_id == session) {
            Some(index) => {
                let mut entry = self.sessions.remove(index);
                entry.last_used = at;
                self.sessions.push(entry);
            }
            None => self.sessions.push(Entry {
                session_id: session.clone(),
                agent: agent.to_string(),
                started_at: at,
                last_used: at,
            }),
        }
    }

    /// `session` is `agent`'s: recorded when new (a restored agent's), its
    /// `last_used` left as it is otherwise.
    pub fn record(&mut self, session: &SessionId, agent: &str) {
        if !self.has(session) {
            self.touch(session, agent);
        }
    }

    /// Drop `session` from the log (an agent's first conversation that
    /// nobody used).
    pub fn forget(&mut self, session: &SessionId) {
        self.sessions.retain(|e| &e.session_id != session);
    }

    /// The agent `session` belongs to, when it is one of the log's.
    #[must_use]
    pub fn agent_of(&self, session: &SessionId) -> Option<&str> {
        self.sessions
            .iter()
            .find(|e| &e.session_id == session)
            .map(|e| e.agent.as_str())
    }

    /// Whether `session` is one of the log's.
    #[must_use]
    pub fn has(&self, session: &SessionId) -> bool {
        self.sessions.iter().any(|e| &e.session_id == session)
    }

    /// The entries, last used first (of two used in the same second, the
    /// one touched later).
    #[must_use]
    pub fn newest_first(&self) -> Vec<Entry> {
        let mut entries: Vec<Entry> = self.sessions.iter().rev().cloned().collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.last_used));
        entries
    }
}

/// One row of `rkat/conversations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub session_id: SessionId,
    /// The agent that ran it.
    pub agent: String,
    /// Another live agent runs as it now (not the caller's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_use: Option<String>,
    /// When it was last current (Unix seconds).
    pub last_used: u64,
    /// How many messages its history holds (`None`: unreadable).
    pub messages: Option<usize>,
    /// Its first user message, cut short.
    pub title: Option<String>,
    /// Whether the caller's agent runs as it now.
    pub current: bool,
}

/// Why a switch was refused or failed.
#[derive(Debug, thiserror::Error)]
pub enum SwitchError {
    /// `/resume` named a session no agent of this workspace ran as.
    #[error("session {0} is not one of this workspace's conversations")]
    Unknown(SessionId),
    /// `/resume` named another agent's conversation: the engine seats a
    /// session only under the identity that ran it.
    #[error("conversation {session} is agent {agent}'s")]
    OtherAgent {
        session: SessionId,
        /// Its agent.
        agent: String,
    },
    /// `/resume` named the current conversation.
    #[error("already in this conversation")]
    Current,
    /// The agent's run is open (a turn is running): a switch would
    /// retire the member mid-turn.
    #[error("a turn is running; interrupt it first (Esc)")]
    Running,
    /// The engine refused a step.
    #[error("{step}: {source}")]
    Mob {
        /// What was being done.
        step: &'static str,
        #[source]
        source: Box<meerkat_mob::MobError>,
    },
    #[error("the agent has no session after the switch")]
    NoSession,
    /// The switch failed after the member left the mob, and seating its
    /// previous conversation again failed too: the agent is gone (its
    /// conversations stay in the log).
    #[error("agent {agent} was lost: {cause}, and its conversation could not be seated again")]
    Lost {
        agent: String,
        /// Why the switch failed.
        #[source]
        cause: Box<SwitchError>,
    },
}

impl SwitchError {
    fn mob(step: &'static str, source: meerkat_mob::MobError) -> Self {
        Self::Mob {
            step,
            source: Box::new(source),
        }
    }
}

/// What a switch spawns the agent on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A fresh session (`/new`).
    Fresh,
    /// An earlier session (`/resume`).
    Resume(SessionId),
}

/// The conversation log's writer: every write carries the order in which
/// its log was serialized (under the log's lock), and a write older than
/// the last one written is dropped, so writes that land out of order
/// (one off the async loop, one inline) never put an older log back.
#[derive(Debug)]
struct LogWriter {
    file: PathBuf,
    next: std::sync::atomic::AtomicU64,
    /// The order of the last log written.
    written: parking_lot::Mutex<u64>,
}

/// One conversation's words file ([`WORDS_DIR`]): the newest transcript
/// the engine told of and not written yet, written off the caller's path
/// (the decision path, the proxy's line loop) by one blocking task at a
/// time, which writes the newest each time it looks: changes that come
/// faster than the writes are one write. The daemon's stop, and a seat
/// before it reads the file, write what is left ([`Self::flush`]).
#[derive(Debug)]
struct TranscriptWriter {
    file: PathBuf,
    session: SessionId,
    latest: parking_lot::Mutex<Option<TranscriptSnapshot>>,
    /// A blocking task writes now.
    writing: std::sync::atomic::AtomicBool,
    /// One write at a time, the newest taken under it.
    write: parking_lot::Mutex<()>,
}

impl TranscriptWriter {
    /// Write the newest transcript unless it is written already.
    fn flush(&self) {
        let _one = self.write.lock();
        let Some(snapshot) = self.latest.lock().take() else {
            return;
        };
        let file = WordsFileOut {
            version: TRANSCRIPT_VERSION,
            session: self.session.to_string(),
            words: &snapshot.words.words,
            kept: &snapshot.words.kept,
            transcript: &snapshot.transcript,
        };
        let written = serde_json::to_vec(&file)
            .map_err(|err| err.to_string())
            .and_then(|bytes| {
                crate::paths::write_atomic(
                    &self.file,
                    &bytes,
                    crate::paths::FileMode::Private,
                    None,
                )
                .map_err(|err| err.to_string())
            });
        if let Err(err) = written {
            tracing::warn!(session = %self.session, file = %self.file.display(), error = %err, "cannot store the classifier's transcript; a restart before the next write rebuilds it from the conversation");
        }
    }

    /// Have the newest transcript written by a blocking task, unless one
    /// is under way (it writes it).
    fn schedule(self: &Arc<Self>) {
        use std::sync::atomic::Ordering;
        if self.writing.swap(true, Ordering::SeqCst) {
            return;
        }
        let writer = Arc::clone(self);
        let run = move || {
            loop {
                writer.flush();
                writer.writing.store(false, Ordering::SeqCst);
                // A change told after the last look and before `writing`
                // was cleared saw a task under way: written here.
                if writer.latest.lock().is_none() || writer.writing.swap(true, Ordering::SeqCst) {
                    break;
                }
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(run)),
            Err(_) => run(),
        }
    }
}

impl LogWriter {
    fn new(file: PathBuf) -> Self {
        Self {
            file,
            next: std::sync::atomic::AtomicU64::new(0),
            written: parking_lot::Mutex::new(0),
        }
    }

    /// The next order number (taken under the log's lock).
    fn order(&self) -> u64 {
        self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Write `bytes`, the log of order `order`, unless a newer one was
    /// written already.
    fn write(&self, order: u64, bytes: &[u8]) {
        let mut written = self.written.lock();
        if order <= *written {
            return;
        }
        match crate::paths::write_atomic(&self.file, bytes, crate::paths::FileMode::Private, None) {
            Ok(()) => *written = order,
            Err(err) => {
                tracing::warn!(file = %self.file.display(), error = %err, "cannot write the conversation's record");
            }
        }
    }
}

/// The agents' conversations.
pub struct Conversations {
    state: Arc<MobMcpState>,
    registry: Arc<HelperRegistry>,
    log_file: PathBuf,
    log: parking_lot::Mutex<Log>,
    writer: Arc<LogWriter>,
    /// [`WORDS_DIR`] in the realm.
    words_dir: PathBuf,
    /// The words files' writers, by conversation.
    words_writers: parking_lot::Mutex<std::collections::HashMap<SessionId, Arc<TranscriptWriter>>>,
    /// One switch at a time per agent.
    switching: parking_lot::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// How many times each agent was seated (a switch, a reseat, a seat
    /// restored after a failed switch): each seat is a new incarnation of
    /// the member, whose event stream the old one's subscription never
    /// reaches ([`Self::seat_of`]).
    seats: parking_lot::Mutex<std::collections::HashMap<String, u64>>,
    /// Told every seat.
    seated_tx: tokio::sync::watch::Sender<u64>,
    /// The start-up model and binding (a fresh conversation's, until the
    /// client switches it).
    model: String,
    auth_binding: Option<meerkat_core::AuthBindingRef>,
    /// Seats under its gate, so no router reinstalls the engine's default
    /// mob tools meanwhile ([`super::deferral::Deferral`]).
    deferral: Option<Arc<super::deferral::Deferral>>,
    /// Ends the background shell jobs of a conversation an agent left
    /// ([`super::shell_jobs`]).
    shell_jobs: Option<Arc<super::shell_jobs::ShellJobs>>,
    /// Shut by a reseat, passed by every input of ours to an agent
    /// ([`super::seat_gate`]).
    gate: Arc<SeatGate>,
    /// Tests: how many of the next spawns fail ([`Self::spawn`]).
    #[cfg(any(test, feature = "test-support"))]
    spawn_faults: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// Tests: holds the next reseat after its decision, before the retire
    /// ([`Self::hold_next_reseat`]).
    #[cfg(any(test, feature = "test-support"))]
    reseat_hold: parking_lot::Mutex<Option<Arc<ReseatHold>>>,
    /// Tests: how many whole stored sessions [`Self::seed`] read.
    #[cfg(any(test, feature = "test-support"))]
    session_reads: std::sync::atomic::AtomicUsize,
}

/// Tests: a reseat held after its decision that the agent is idle and
/// before the engine retires the member ([`Conversations::hold_next_reseat`]).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct ReseatHold {
    reached: tokio::sync::watch::Sender<bool>,
    released: tokio::sync::watch::Sender<bool>,
}

#[cfg(any(test, feature = "test-support"))]
impl ReseatHold {
    fn new() -> Self {
        Self {
            reached: tokio::sync::watch::channel(false).0,
            released: tokio::sync::watch::channel(false).0,
        }
    }

    /// Resolves once the reseat is held.
    pub async fn reached(&self) {
        let mut reached = self.reached.subscribe();
        let _ = reached.wait_for(|reached| *reached).await;
    }

    /// Let the reseat go on.
    pub fn release(&self) {
        self.released.send_replace(true);
    }

    async fn hold(&self) {
        self.reached.send_replace(true);
        let mut released = self.released.subscribe();
        let _ = released.wait_for(|released| *released).await;
    }
}

impl std::fmt::Debug for Conversations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conversations")
            .field("log_file", &self.log_file)
            .finish_non_exhaustive()
    }
}

impl Conversations {
    /// The conversations of the realm at `realm_root`, the agents' reseats
    /// shutting `gate`.
    ///
    /// # Errors
    ///
    /// [`LogError`] when the conversation log cannot be read: it is not
    /// started anew over (a new log would forget every conversation).
    pub fn open(
        state: Arc<MobMcpState>,
        registry: Arc<HelperRegistry>,
        realm_root: &Path,
        model: String,
        auth_binding: Option<meerkat_core::AuthBindingRef>,
        gate: Arc<SeatGate>,
    ) -> Result<Self, LogError> {
        let log_file = Log::path(realm_root);
        let log = Log::read(&log_file)?.unwrap_or_default();
        Ok(Self {
            state,
            registry,
            words_dir: realm_root.join(WORDS_DIR),
            writer: Arc::new(LogWriter::new(log_file.clone())),
            words_writers: parking_lot::Mutex::default(),
            log_file,
            log: parking_lot::Mutex::new(log),
            switching: parking_lot::Mutex::default(),
            seats: parking_lot::Mutex::default(),
            seated_tx: tokio::sync::watch::channel(0).0,
            model,
            auth_binding,
            deferral: None,
            shell_jobs: None,
            gate,
            #[cfg(any(test, feature = "test-support"))]
            spawn_faults: None,
            #[cfg(any(test, feature = "test-support"))]
            reseat_hold: parking_lot::Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            session_reads: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// Tests: hold the next reseat ([`Self::reseat`]) after it decided
    /// the agent is idle, before the engine retires the member, until the
    /// hold is released.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn hold_next_reseat(&self) -> Arc<ReseatHold> {
        let hold = Arc::new(ReseatHold::new());
        *self.reseat_hold.lock() = Some(Arc::clone(&hold));
        hold
    }

    /// Seat the agents under `deferral`'s gate.
    #[must_use]
    pub fn with_deferral(mut self, deferral: Arc<super::deferral::Deferral>) -> Self {
        self.deferral = Some(deferral);
        self
    }

    /// End the background shell jobs of every conversation an agent
    /// leaves (a switch to another one, the agent retired) with `jobs`.
    #[must_use]
    pub fn with_shell_jobs(mut self, jobs: Arc<super::shell_jobs::ShellJobs>) -> Self {
        self.shell_jobs = Some(jobs);
        self
    }

    /// `session` was left: its background shell jobs end, off the
    /// caller's task.
    fn left(&self, session: &SessionId) {
        if let Some(jobs) = &self.shell_jobs {
            jobs.end_of_later(session.clone());
        }
    }

    /// Fail as many of the next spawns as `faults` holds (each failure
    /// takes one), with [`SwitchError::NoSession`]: a switch, and seating
    /// its previous conversation again, can then be made to fail.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_spawn_faults(
        mut self,
        faults: Option<Arc<std::sync::atomic::AtomicUsize>>,
    ) -> Self {
        self.spawn_faults = faults;
        self
    }

    /// The helper key of `agent`.
    #[must_use]
    pub fn key(agent: &str) -> HelperKey {
        HelperKey::new(MobId::from(MOB_ID), AgentIdentity::from(agent))
    }

    /// The gate every input of ours to an agent passes and a reseat shuts.
    #[must_use]
    pub fn gate(&self) -> &Arc<SeatGate> {
        &self.gate
    }

    fn lock_of(&self, agent: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(self.switching.lock().entry(agent.to_string()).or_default())
    }

    /// The session `agent` runs as now.
    #[must_use]
    pub fn current(&self, agent: &str) -> Option<SessionId> {
        self.registry.root_session(&Self::key(agent))
    }

    /// How many times `agent` was seated: it changes with every new
    /// incarnation of its member.
    #[must_use]
    pub fn seat_of(&self, agent: &str) -> u64 {
        self.seats.lock().get(agent).copied().unwrap_or(0)
    }

    /// Changes whenever an agent is seated ([`Self::seat_of`] says which).
    #[must_use]
    pub fn seatings(&self) -> tokio::sync::watch::Receiver<u64> {
        self.seated_tx.subscribe()
    }

    /// `agent` was seated anew.
    fn seat_changed(&self, agent: &str) {
        *self.seats.lock().entry(agent.to_string()).or_insert(0) += 1;
        self.seated_tx.send_modify(|n| *n += 1);
    }

    /// The model `session` runs on, when it is open here.
    #[must_use]
    pub fn model_of(&self, session: &SessionId) -> Option<String> {
        self.registry.model_of(session)
    }

    /// The agent the log says ran `session`.
    #[must_use]
    pub fn agent_of(&self, session: &SessionId) -> Option<String> {
        self.log.lock().agent_of(session).map(str::to_string)
    }

    /// The log's entries, last used first.
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        self.log.lock().newest_first()
    }

    /// Record `session` as `agent`'s current conversation. Called for
    /// every prompt and steer from the proxy's line loop: the log changes
    /// in memory here and is written by a blocking task (on a runtime), so
    /// the loop never waits for a file system sync.
    pub fn touch(&self, session: &SessionId, agent: &str) {
        let Some((order, bytes)) = self.changed(|log| log.touch(session, agent)) else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let writer = Arc::clone(&self.writer);
                drop(runtime.spawn_blocking(move || writer.write(order, &bytes)));
            }
            Err(_) => self.writer.write(order, &bytes),
        }
    }

    /// Record `session` as `agent`'s when the log does not have it yet.
    pub fn record(&self, session: &SessionId, agent: &str) {
        let changed = self.changed(|log| {
            if !log.has(session) {
                log.record(session, agent);
            }
        });
        if let Some((order, bytes)) = changed {
            self.writer.write(order, &bytes);
        }
    }

    /// Drop `session` from the log.
    pub fn forget(&self, session: &SessionId) {
        if let Some((order, bytes)) = self.changed(|log| log.forget(session)) {
            self.writer.write(order, &bytes);
        }
    }

    /// Write the log as it is now (the daemon's stop: a write still on its
    /// way is then older and dropped).
    pub fn flush(&self) {
        if let Some((order, bytes)) = self.changed(|_| {}) {
            self.writer.write(order, &bytes);
        }
        let words: Vec<Arc<TranscriptWriter>> =
            self.words_writers.lock().values().cloned().collect();
        for writer in words {
            writer.flush();
        }
    }

    /// Change the log with `change` and serialize it, under its lock: the
    /// order number and bytes to write (`None`, logged, when it does not
    /// serialize: nothing is written).
    fn changed(&self, change: impl FnOnce(&mut Log)) -> Option<(u64, Vec<u8>)> {
        let mut log = self.log.lock();
        change(&mut log);
        let bytes = log_bytes(&*log)?;
        Some((self.writer.order(), bytes))
    }

    /// Whether `agent`'s run is open now: [`RunState::Unknown`] when its
    /// status cannot be read or says nothing of its run (not idle).
    pub async fn running(&self, agent: &str) -> RunState {
        self.state
            .mob_member_status(&MobId::from(MOB_ID), &AgentIdentity::from(agent))
            .await
            .map_or(RunState::Unknown, |status| run_state(&status))
    }

    /// The conversations, last used first, with their size and first
    /// message: each conversation's history is read [`TITLE_PAGE`]
    /// messages at a time until its first user message (at most
    /// [`TITLE_PAGES`] pages; the size is the first page's message count),
    /// [`LIST_READS`] conversations at a time. `viewer` is the caller's
    /// agent (its current one is marked current); `live` names every live
    /// agent and the session it runs as (another agent's is marked in use).
    pub async fn list(&self, viewer: Option<&str>, live: &[(String, SessionId)]) -> Vec<Listed> {
        use futures::StreamExt as _;
        let entries = self.log.lock().newest_first();
        let service = self.state.session_service();
        futures::stream::iter(entries)
            .map(|entry| {
                let service = Arc::clone(&service);
                let holder = live
                    .iter()
                    .find(|(_, session)| session == &entry.session_id)
                    .map(|(agent, _)| agent.clone());
                let current = holder.is_some() && holder.as_deref() == viewer;
                let in_use = holder.filter(|_| !current);
                async move {
                    let session = entry.session_id.clone();
                    let read = |offset| {
                        let service = Arc::clone(&service);
                        let session = session.clone();
                        async move {
                            service
                                .read_history(
                                    &session,
                                    SessionHistoryQuery {
                                        offset,
                                        limit: Some(TITLE_PAGE),
                                    },
                                )
                                .await
                                .ok()
                        }
                    };
                    let (count, title) = count_and_title(read).await;
                    Listed {
                        current,
                        title,
                        messages: count,
                        session_id: entry.session_id,
                        agent: entry.agent,
                        in_use,
                        last_used: entry.last_used,
                    }
                }
            })
            .buffered(LIST_READS)
            .collect::<Vec<_>>()
            .await
    }

    /// What the realm holds, for a re-home that would replace it: each
    /// conversation of the log with a user turn, or whose history cannot
    /// be read, in words (empty: provably empty).
    pub async fn holding(&self) -> Vec<String> {
        const PAGE: usize = 64;
        let entries = self.log.lock().newest_first();
        let service = self.state.session_service();
        let mut held = Vec::new();
        for entry in entries {
            let mut offset = 0;
            loop {
                let page = service
                    .read_history(
                        &entry.session_id,
                        SessionHistoryQuery {
                            offset,
                            limit: Some(PAGE),
                        },
                    )
                    .await;
                match page {
                    Ok(page) if has_user_turn(&page.messages) => {
                        held.push(format!("conversation {} has user turns", entry.session_id));
                        break;
                    }
                    Ok(page) if page.has_more && !page.messages.is_empty() => {
                        offset += page.messages.len();
                    }
                    Ok(_) => break,
                    Err(err) => {
                        held.push(format!(
                            "conversation {} cannot be read ({err})",
                            entry.session_id
                        ));
                        break;
                    }
                }
            }
        }
        held
    }

    /// `session`'s committed messages.
    pub async fn messages(
        &self,
        session: &SessionId,
    ) -> Result<Vec<Message>, meerkat_core::service::SessionError> {
        let service = self.state.session_service();
        service
            .read_history(
                session,
                SessionHistoryQuery {
                    offset: 0,
                    limit: None,
                },
            )
            .await
            .map(|page| page.messages)
    }

    /// Give the approval `engine` the classifier transcript of `session`,
    /// a conversation seated again (a restore at start, `/resume`, an
    /// attach to a conversation whose agent quit): the classifier then
    /// sees what the user asked before and what the agent did.
    ///
    /// The transcript the daemon stored for it ([`WORDS_DIR`], version
    /// [`TRANSCRIPT_VERSION`]) is taken as it was stored, and the session
    /// is not read. Without one (a conversation 0.1.19 or earlier wrote,
    /// a file of another version, or one that does not parse) the
    /// transcript is rebuilt from the session's committed history, its
    /// whole read (the human's words and tool calls): the stored
    /// conversation alone does not say which messages were the user's (a
    /// `mob/member_send` carries no typed authorship) and a compaction
    /// replaces the older ones with a summary, which is not the user's
    /// words; the words the daemon stored as the user typed them give them
    /// back, in their places
    /// ([`crate::approval::transcript::ApprovalTranscript::seed_with_words`]).
    /// The rebuilt transcript is stored then. A session that cannot be
    /// read is left unseeded.
    ///
    /// Returns the stored conversation when it read it (the whole
    /// session), which the seat's check of its instructions reads too
    /// ([`super::instructions::Instructions::needs`]) rather than reading
    /// it again; `None` when the stored transcript answered.
    pub async fn seed(
        &self,
        engine: &crate::approval::ApprovalEngine,
        session: &SessionId,
    ) -> Option<meerkat_core::Session> {
        let words = match self.stored_review(session) {
            StoredReview::Transcript(snapshot) => {
                engine.restore_transcript(session, &snapshot);
                return None;
            }
            StoredReview::Words(words) => words,
        };
        #[cfg(any(test, feature = "test-support"))]
        self.session_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self
            .state
            .session_service()
            .load_persisted_session(session)
            .await
        {
            Ok(Some(stored)) => {
                engine.seed_transcript(&words.kept, &words.words, &stored);
                Some(stored)
            }
            Ok(None) => None,
            Err(err) => {
                tracing::warn!(%session, error = %err, "cannot seed the classifier transcript");
                None
            }
        }
    }

    /// Tests: how many whole stored sessions [`Self::seed`] read so far
    /// (none for a conversation whose stored transcript answered).
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn session_reads(&self) -> usize {
        self.session_reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Where the classifier's transcript of `session` is stored.
    fn words_path(&self, session: &SessionId) -> PathBuf {
        self.words_dir.join(format!("{session}.json"))
    }

    /// What the words file of `session` gives a seat
    /// ([`parse_words_file`]); no words when there is no file, or one that
    /// cannot be read or parsed (logged). A write still on its way is made
    /// first: the read is of the newest.
    fn stored_review(&self, session: &SessionId) -> StoredReview {
        let pending = self.words_writers.lock().get(session).cloned();
        if let Some(writer) = pending {
            writer.flush();
        }
        let path = self.words_path(session);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return StoredReview::Words(StoredWords::default());
            }
            Err(err) => {
                tracing::warn!(%session, file = %path.display(), error = %err, "cannot read the classifier's stored transcript; it is rebuilt from the conversation, which shows none of the user's words as theirs");
                return StoredReview::Words(StoredWords::default());
            }
        };
        match parse_words_file(&bytes, session) {
            Ok(review) => review,
            Err(err) => {
                tracing::warn!(%session, file = %path.display(), error = %err, "the classifier's stored transcript does not parse; it is rebuilt from the conversation, which shows none of the user's words as theirs");
                StoredReview::Words(StoredWords::default())
            }
        }
    }

    /// The model identity `session` runs on now (its model, provider and
    /// auth binding; `None`: unreadable).
    pub async fn llm_identity(
        &self,
        session: &SessionId,
    ) -> Option<meerkat_core::SessionLlmIdentity> {
        let view = self
            .state
            .session_service()
            .load_persisted_session_metadata(session)
            .await
            .ok()??;
        Some(view.session_metadata?.llm_identity())
    }

    /// The configured endpoint `session`'s durable auth binding names
    /// (`None`: a built-in endpoint, or unreadable).
    pub async fn endpoint_of(&self, session: &SessionId) -> Option<String> {
        let view = self
            .state
            .session_service()
            .load_persisted_session_metadata(session)
            .await
            .ok()??;
        let binding = view.session_metadata?.auth_binding?;
        crate::endpoints::is_endpoint_realm(binding.realm.as_str())
            .then(|| binding.binding.as_str().to_string())
    }

    /// A conversation's total token usage, as the engine keeps it with the
    /// session (`SessionService::read`'s billing; the wire's
    /// `events/snapshot` and `session/read` carry no usage).
    pub async fn usage(
        &self,
        session: &SessionId,
    ) -> Result<meerkat_core::Usage, meerkat_core::service::SessionError> {
        self.state
            .session_service()
            .read(session)
            .await
            .map(|view| view.billing.usage)
    }

    /// Make `target` `agent`'s conversation: stop the current one's
    /// helpers, retire the member and spawn it again on `target`. When the
    /// spawn fails the member is spawned back on the session it had.
    /// Returns the session it runs as now. The member leaves its mob for
    /// the switch: its wiring goes with it, which the caller restores
    /// ([`super::agents::Agents::switch`]).
    pub async fn switch(&self, agent: &str, target: Target) -> Result<SessionId, SwitchError> {
        self.seat(agent, target, false).await
    }

    /// Seat `agent` again on the session it runs as, so its agent is built
    /// anew from the realm config (a model profile written since is in a
    /// rebuilt agent's model registry only: the engine captures the
    /// registry at build). Refused while a turn runs or the runtime holds
    /// input of the agent's; decided and made with its input gate shut, so
    /// no input of ours is lost to the retire ([`super::seat_gate`]).
    ///
    /// # Errors
    ///
    /// [`SwitchError`]; [`SwitchError::NoSession`] without a session,
    /// [`SwitchError::Running`] when a run is open or input is held.
    pub async fn reseat(&self, agent: &str) -> Result<SessionId, SwitchError> {
        let current = self.current(agent).ok_or(SwitchError::NoSession)?;
        self.seat(agent, Target::Resume(current), true).await
    }

    /// Seat `agent`, which is no member now, on `target` (a new agent, or
    /// one whose earlier conversation is seated again after it quit), and
    /// record it. Returns the session it runs as.
    ///
    /// # Errors
    ///
    /// [`SwitchError`]: the engine refused the spawn, or `target` is
    /// another agent's conversation.
    pub async fn seat_new(&self, agent: &str, target: &Target) -> Result<SessionId, SwitchError> {
        let lock = self.lock_of(agent);
        let _one = lock.lock().await;
        if let Target::Resume(session) = target {
            self.check_own(agent, session)?;
        }
        let mob = MobId::from(MOB_ID);
        self.spawn(&mob, agent, target).await?;
        self.seated(&mob, agent).await
    }

    /// Retire `agent` (it leaves the mob; the engine archives its session,
    /// which stays in the log and can be seated again under its name): its
    /// helpers are stopped first. Returns the session it ran as.
    ///
    /// # Errors
    ///
    /// [`SwitchError::Mob`] when the engine refuses the retire.
    pub async fn retire(&self, agent: &str) -> Result<Option<SessionId>, SwitchError> {
        let lock = self.lock_of(agent);
        let _one = lock.lock().await;
        let previous = self.current(agent);
        if let Some(previous) = &previous {
            crate::mobs::cancel_helpers(&self.state, &self.registry, previous).await;
        }
        self.state
            .mob_retire(&MobId::from(MOB_ID), AgentIdentity::from(agent))
            .await
            .map_err(|err| SwitchError::mob("retiring the agent", err))?;
        if let Some(previous) = &previous {
            self.left(previous);
        }
        self.registry.unregister_root(&Self::key(agent));
        self.registry.remove_scratch(agent);
        self.switching.lock().remove(agent);
        Ok(previous)
    }

    /// [`SwitchError::Unknown`] or [`SwitchError::OtherAgent`] unless
    /// `session` is one of `agent`'s conversations.
    fn check_own(&self, agent: &str, session: &SessionId) -> Result<(), SwitchError> {
        match self.log.lock().agent_of(session) {
            None => Err(SwitchError::Unknown(session.clone())),
            Some(owner) if owner != agent => Err(SwitchError::OtherAgent {
                session: session.clone(),
                agent: owner.to_string(),
            }),
            Some(_) => Ok(()),
        }
    }

    /// [`Self::switch`]; `again`: the current session is a valid target
    /// ([`Self::reseat`]).
    async fn seat(
        &self,
        agent: &str,
        target: Target,
        again: bool,
    ) -> Result<SessionId, SwitchError> {
        let lock = self.lock_of(agent);
        let _one = lock.lock().await;
        let previous = self.current(agent);
        if let Target::Resume(session) = &target {
            if previous.as_ref() == Some(session) && !again {
                return Err(SwitchError::Current);
            }
            self.check_own(agent, session)?;
        }
        let mob = MobId::from(MOB_ID);
        let identity = AgentIdentity::from(agent);
        // Another client may be running a turn: its own guard is in
        // another process. The engine's run phase decides.
        self.refuse_running(&mob, &identity).await?;
        if let Some(previous) = &previous {
            crate::mobs::cancel_helpers(&self.state, &self.registry, previous).await;
        }
        // A reseat decides with the agent's input gate shut, and keeps it
        // shut until the agent is seated again (`super::seat_gate`): an
        // input of ours answered before the decision is seen in the
        // runtime (its run, or held unfinished, queued ones included) and
        // the reseat is refused, retiring nothing; one that comes after it
        // waits and goes to the seated member, on the same session.
        let _excluded = match (again, &previous) {
            (true, Some(previous)) => {
                let excluded = self.gate.exclude(agent).await;
                self.refuse_running(&mob, &identity).await?;
                let held = self.gate.held(previous).await;
                if held > 0 {
                    tracing::info!(%agent, session = %previous, held, "not seated again: the runtime holds input of the agent's");
                    return Err(SwitchError::Running);
                }
                Some(excluded)
            }
            // A switch to another conversation: once more right before the
            // retire, a turn another client started while the helpers were
            // being cancelled is not retired mid-run. Its gate stays open
            // (the user leaves this conversation), so a turn admitted in
            // between still loses its member (see `docs/evidence.md`); the
            // window is that of one status read.
            _ => {
                self.refuse_running(&mob, &identity).await?;
                None
            }
        };
        #[cfg(any(test, feature = "test-support"))]
        if again {
            let hold = self.reseat_hold.lock().take();
            if let Some(hold) = hold {
                hold.hold().await;
            }
        }
        self.state
            .mob_retire(&mob, identity.clone())
            .await
            .map_err(|err| SwitchError::mob("retiring the agent", err))?;
        // Seated again on the same session: its retired actor must be gone
        // first, or the new one shares runtime state the old one's exit
        // drops (an auth lease rotation then finds its store gone).
        if again && let Some(previous) = &previous {
            self.state
                .session_service()
                .await_removed_actor_exit(previous)
                .await;
        }
        let spawned = self.spawn(&mob, agent, &target).await;
        if let Err(err) = spawned {
            tracing::warn!(error = %err, "the switch failed; seating the previous conversation again");
            let restored = match &previous {
                Some(previous) => match self
                    .spawn(&mob, agent, &Target::Resume(previous.clone()))
                    .await
                {
                    Ok(()) => {
                        self.seat_changed(agent);
                        true
                    }
                    Err(again) => {
                        tracing::error!(error = %again, "the previous conversation could not be seated again");
                        false
                    }
                },
                None => false,
            };
            if !restored {
                // Out of the mob: no owner any more.
                self.registry.unregister_root(&Self::key(agent));
                return Err(SwitchError::Lost {
                    agent: agent.to_string(),
                    cause: Box::new(err),
                });
            }
            return Err(err);
        }
        let session = self.seated(&mob, agent).await?;
        tracing::info!(%session, ?previous, agent, "the agent switched conversations");
        // The conversation left behind: its background jobs end (a reseat
        // on the same conversation keeps them).
        if let Some(previous) = previous.as_ref().filter(|previous| **previous != session) {
            self.left(previous);
        }
        Ok(session)
    }

    /// The session the just spawned `agent` runs as, registered as an
    /// owner (on its session's model, else the start-up one) and recorded
    /// in the log.
    async fn seated(&self, mob: &MobId, agent: &str) -> Result<SessionId, SwitchError> {
        let session = self
            .state
            .mob_member_status(mob, &AgentIdentity::from(agent))
            .await
            .map_err(|err| SwitchError::mob("reading the agent", err))?
            .current_session_id
            .ok_or(SwitchError::NoSession)?;
        self.register(agent, &session);
        self.touch(&session, agent);
        self.seat_changed(agent);
        Ok(session)
    }

    /// Register `agent` as an owner running as `session`, on its session's
    /// model when the registry knows it, else the start-up one.
    pub fn register(&self, agent: &str, session: &SessionId) {
        let (model, binding) = match self.registry.model_of(session) {
            Some(model) => (model, self.registry.auth_binding_of(session)),
            None => (self.model.clone(), self.auth_binding.clone()),
        };
        self.registry
            .register_root(Self::key(agent), session, &model, binding.as_ref());
    }

    /// Run `apply` on `agent`'s current session if it is idle and live
    /// when checked: no conversation switch runs meanwhile (the switch lock
    /// is held), no run is open when `apply` starts, and the member's
    /// session is materialized in the runtime (a model switch,
    /// `rkat/set_model`). Idle when checked, not kept idle: a run that
    /// starts after the check (a peer's message, another client's prompt,
    /// a daemon note) is not held off, and the engine then refuses a
    /// reconfigure of the running session itself; each caller says so in
    /// plain words.
    ///
    /// A member the daemon restored at start is seated but dormant until
    /// something reaches it: the runtime has no state for its session, and
    /// the engine's LLM reconfigure refuses it ("Runtime not ready:
    /// destroyed"). The member is woken first
    /// ([`meerkat_mob::MobHandle::ensure_member_live`], which runs no turn).
    ///
    /// # Errors
    ///
    /// [`SwitchError::Running`] when a turn runs, [`SwitchError::NoSession`]
    /// when the agent has none, [`SwitchError::Mob`] when its status
    /// cannot be read or the engine refuses to wake it.
    pub async fn apply_if_idle<T, F>(
        &self,
        agent: &str,
        apply: impl FnOnce(SessionId) -> F,
    ) -> Result<T, SwitchError>
    where
        F: std::future::Future<Output = T>,
    {
        let lock = self.lock_of(agent);
        let _one = lock.lock().await;
        let session = self.current(agent).ok_or(SwitchError::NoSession)?;
        let mob = MobId::from(MOB_ID);
        let identity = AgentIdentity::from(agent);
        self.refuse_running(&mob, &identity).await?;
        self.ensure_live(&mob, &identity).await?;
        Ok(apply(session).await)
    }

    /// [`Self::apply_if_idle`] for a change the engine also takes on a
    /// dormant member's stored session (the system prompt's keyed update,
    /// [`super::instructions`]): a member restored dormant is neither woken
    /// nor read for its run (it has none) and `apply` writes its session as
    /// it is stored; any other member is checked idle and woken as there.
    /// Dormant when checked: one woken after the check is the engine's busy
    /// answer, or converges on the write.
    pub async fn apply_dormant_or_idle<T, F>(
        &self,
        agent: &str,
        apply: impl FnOnce(SessionId) -> F,
    ) -> Result<T, SwitchError>
    where
        F: std::future::Future<Output = T>,
    {
        let lock = self.lock_of(agent);
        let _one = lock.lock().await;
        let session = self.current(agent).ok_or(SwitchError::NoSession)?;
        let mob = MobId::from(MOB_ID);
        let identity = AgentIdentity::from(agent);
        if !self.handle(&mob).await?.member_unmaterialized(&identity) {
            self.refuse_running(&mob, &identity).await?;
            self.ensure_live(&mob, &identity).await?;
        }
        Ok(apply(session).await)
    }

    /// The handle of `mob`.
    async fn handle(&self, mob: &MobId) -> Result<meerkat_mob::MobHandle, SwitchError> {
        let handles = self
            .state
            .mob_handles_snapshot()
            .await
            .map_err(|err| SwitchError::mob("finding the agent's mob", err))?;
        handles
            .into_iter()
            .find_map(|(id, handle)| (&id == mob).then_some(handle))
            .ok_or_else(|| {
                SwitchError::mob(
                    "finding the agent's mob",
                    meerkat_mob::MobError::MobNotFound(mob.clone()),
                )
            })
    }

    /// Wake `identity` of `mob` when its session is not materialized in
    /// the runtime ([`Self::apply_if_idle`]).
    async fn ensure_live(&self, mob: &MobId, identity: &AgentIdentity) -> Result<(), SwitchError> {
        self.handle(mob)
            .await?
            .ensure_member_live(identity)
            .await
            .map_err(|err| SwitchError::mob("waking the agent", err))
    }

    /// [`SwitchError::Running`] when the member's run is open now.
    async fn refuse_running(
        &self,
        mob: &MobId,
        identity: &AgentIdentity,
    ) -> Result<(), SwitchError> {
        let status = self
            .state
            .mob_member_status(mob, identity)
            .await
            .map_err(|err| SwitchError::mob("reading the agent", err))?;
        if run_open(&status) {
            return Err(SwitchError::Running);
        }
        Ok(())
    }

    async fn spawn(&self, mob: &MobId, agent: &str, target: &Target) -> Result<(), SwitchError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(faults) = &self.spawn_faults
            && faults
                .fetch_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |n| n.checked_sub(1),
                )
                .is_ok()
        {
            return Err(SwitchError::NoSession);
        }
        let mut spec = SpawnMemberSpec::host_root(AGENT_PROFILE, agent);
        spec.runtime_mode = Some(MobRuntimeMode::TurnDriven);
        if let Target::Resume(session) = target {
            spec.launch_mode = MemberLaunchMode::Resume {
                bridge_session_id: session.clone(),
                resume_from_role: None,
            };
        }
        let _building = match &self.deferral {
            Some(deferral) => Some(deferral.building().await),
            None => None,
        };
        self.state
            .mob_spawn_spec(mob, spec)
            .await
            .map(drop)
            .map_err(|err| SwitchError::mob("seating the agent", err))
    }
}

/// The daemon stores each conversation's classifier transcript: a
/// conversation of the log's (an agent's; a helper's session has no
/// transcript of its own, its calls are its agent's) gets its words file
/// written with the newest transcript, off the caller's path
/// ([`TranscriptWriter`]).
impl crate::approval::engine::TranscriptStore for Conversations {
    fn changed(&self, session: &SessionId, snapshot: TranscriptSnapshot) {
        if !self.log.lock().has(session) {
            return;
        }
        let writer = Arc::clone(
            self.words_writers
                .lock()
                .entry(session.clone())
                .or_insert_with(|| {
                    Arc::new(TranscriptWriter {
                        file: self.words_path(session),
                        session: session.clone(),
                        latest: parking_lot::Mutex::new(None),
                        writing: std::sync::atomic::AtomicBool::new(false),
                        write: parking_lot::Mutex::new(()),
                    })
                }),
        );
        *writer.latest.lock() = Some(snapshot);
        writer.schedule();
    }
}

/// [`Conversations`] as the approval engine's transcript store, held
/// weakly: the conversations hold the mob state, which holds the engine
/// (every member's dispatch admission), so a strong hold from the engine
/// would keep them all past the daemon's stop.
pub struct WeakTranscriptStore(pub std::sync::Weak<Conversations>);

impl crate::approval::engine::TranscriptStore for WeakTranscriptStore {
    fn changed(&self, session: &SessionId, snapshot: TranscriptSnapshot) {
        if let Some(conversations) = self.0.upgrade() {
            crate::approval::engine::TranscriptStore::changed(&*conversations, session, snapshot);
        }
    }
}

/// A conversation's message count (from its first page) and title (its
/// first user message), reading pages of [`TITLE_PAGE`] with `read(offset)`
/// until a title is found, the history ends, or [`TITLE_PAGES`] pages were
/// read. `(None, None)` when the first page is unreadable.
pub async fn count_and_title<R, F>(read: R) -> (Option<usize>, Option<String>)
where
    R: Fn(usize) -> F,
    F: std::future::Future<Output = Option<meerkat_core::SessionHistoryPage>>,
{
    let Some(first) = read(0).await else {
        return (None, None);
    };
    let count = Some(first.message_count);
    let mut page = first;
    let mut offset = 0;
    for _ in 1..TITLE_PAGES {
        if let Some(title) = title(&page.messages) {
            return (count, Some(title));
        }
        offset += page.messages.len();
        if !page.has_more || page.messages.is_empty() {
            return (count, None);
        }
        match read(offset).await {
            Some(next) => page = next,
            None => return (count, None),
        }
    }
    (count, title(&page.messages))
}

/// What a member's run is doing, as far as its status says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// Its run is open.
    Running,
    /// Its run is closed.
    Idle,
    /// The status could not be read, or carries no run state: neither
    /// running nor idle is known (a retire cancels anyway).
    Unknown,
}

impl RunState {
    /// As `rkat/status` reports it: `None` when unknown.
    #[must_use]
    pub fn reported(self) -> Option<bool> {
        match self {
            Self::Running => Some(true),
            Self::Idle => Some(false),
            Self::Unknown => None,
        }
    }
}

/// What the member's snapshot says of its run.
#[must_use]
pub fn run_state(status: &meerkat_mob::MobMemberSnapshot) -> RunState {
    run_state_of(status.progress.as_ref().map(|progress| progress.run_state))
}

/// [`run_state`] of a snapshot whose progress says `state` (`None`: it
/// carries no progress).
fn run_state_of(state: Option<meerkat_mob::MemberRunState>) -> RunState {
    match state {
        Some(meerkat_mob::MemberRunState::RunOpen) => RunState::Running,
        Some(meerkat_mob::MemberRunState::Idle) => RunState::Idle,
        Some(meerkat_mob::MemberRunState::Unknown) | None => RunState::Unknown,
    }
}

/// Whether the member's snapshot says its run is open.
#[must_use]
pub fn run_open(status: &meerkat_mob::MobMemberSnapshot) -> bool {
    run_state(status) == RunState::Running
}

/// The first conversational user message of `messages`, cut to
/// [`TITLE_CHARS`] on one line.
#[must_use]
pub fn title(messages: &[Message]) -> Option<String> {
    messages.iter().find_map(|message| match message {
        Message::User(user) if user.transcript_role == TranscriptUserRole::Conversational => {
            let text = user.text_content();
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if line.is_empty() {
                return None;
            }
            Some(if line.chars().count() > TITLE_CHARS {
                format!(
                    "{}…",
                    line.chars().take(TITLE_CHARS - 1).collect::<String>()
                )
            } else {
                line
            })
        }
        _ => None,
    })
}

/// Resolve a `/resume` reference against the conversations (last used
/// first): `last` (`~`, `~0`), `~N`, a full id, or a unique id prefix.
/// `last` and `~N` count the conversations other than the current one (the
/// current one is the most recently used, so `last` would always name it):
/// `last` is the one before it; with `mine` (this client's agent) only that
/// agent's conversations count, the ones it can resume. An id is
/// matched by its start (a prefix), else by its end (the short form
/// [`crate::text::short_id`] shows).
///
/// # Errors
///
/// Why nothing (or more than one conversation) matches.
pub fn resolve(
    reference: &str,
    listed: &[Listed],
    mine: Option<&str>,
) -> Result<SessionId, String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err("empty session reference".to_string());
    }
    let offset = match reference {
        "last" | "~" | "~0" => Some(0),
        s => match s.strip_prefix('~') {
            Some(n) => Some(
                n.parse::<usize>()
                    .map_err(|_| "expected ~N where N is a non-negative number".to_string())?,
            ),
            None => None,
        },
    };
    if let Some(offset) = offset {
        let others: Vec<&Listed> = listed
            .iter()
            .filter(|row| !row.current)
            .filter(|row| mine.is_none_or(|mine| row.agent == mine))
            .collect();
        return match others.get(offset) {
            Some(row) => Ok(row.session_id.clone()),
            None if others.is_empty() => Err(if mine.is_some() {
                "no other conversations of this agent".to_string()
            } else {
                "no other conversations in this workspace".to_string()
            }),
            None => Err(format!(
                "only {} other conversation(s) exist; ~{offset} is out of range",
                others.len()
            )),
        };
    }
    // A prefix first; else the short form shown everywhere
    // ([`crate::text::short_id`]: the id's end).
    let reference_lower = reference.to_ascii_lowercase();
    let ids: Vec<(String, &Listed)> = listed
        .iter()
        .map(|row| (row.session_id.to_string(), row))
        .collect();
    let by = |test: &dyn Fn(&str) -> bool| -> Vec<&Listed> {
        ids.iter()
            .filter(|(id, _)| test(id))
            .map(|(_, row)| *row)
            .collect()
    };
    let mut found = by(&|id| id.starts_with(&reference_lower));
    if found.is_empty() {
        found = by(&|id| id.ends_with(&reference_lower));
    }
    let mut matches = found.into_iter();
    match (matches.next(), matches.next()) {
        (Some(only), None) => Ok(only.session_id.clone()),
        (None, _) => Err(format!(
            "no conversation or earlier session of this workspace matches `{reference}`"
        )),
        (Some(_), Some(_)) => Err(format!(
            "`{reference}` is ambiguous ({} conversations match); use more characters",
            2 + matches.count()
        )),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {

    /// A status without a run state is unknown, not idle: as idle, a retire
    /// would skip the cancel and `/agents` say idle.
    #[test]
    fn a_status_without_a_run_state_is_unknown_not_idle() {
        use meerkat_mob::MemberRunState;
        assert_eq!(
            run_state_of(Some(MemberRunState::RunOpen)),
            RunState::Running
        );
        assert_eq!(run_state_of(Some(MemberRunState::Idle)), RunState::Idle);
        assert_eq!(
            run_state_of(Some(MemberRunState::Unknown)),
            RunState::Unknown
        );
        assert_eq!(run_state_of(None), RunState::Unknown);
        assert_eq!(RunState::Unknown.reported(), None);
        assert_eq!(RunState::Idle.reported(), Some(false));
    }

    use super::*;

    /// Writes that land out of order never put an older log back, and a
    /// flush writes the log as it is.
    #[test]
    fn an_older_log_write_never_replaces_a_newer_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("log.json");
        let writer = LogWriter {
            file: file.clone(),
            next: std::sync::atomic::AtomicU64::new(0),
            written: parking_lot::Mutex::new(0),
        };
        let (one, two) = (writer.order(), writer.order());
        writer.write(two, b"two");
        writer.write(one, b"one");
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        let three = writer.order();
        writer.write(three, b"three");
        assert_eq!(std::fs::read(&file).unwrap(), b"three");
    }

    /// Fail closed: a log that does not serialize is an error and leaves
    /// the file as it was, never an empty log the next start refuses.
    #[test]
    fn a_log_that_does_not_serialize_writes_nothing() {
        struct Unserializable;
        impl serde::Serialize for Unserializable {
            fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("refused"))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let file = Log::path(dir.path());
        let mut log = Log::default();
        log.touch(&SessionId::new(), "main-a");
        log.save(&file).unwrap();
        let before = std::fs::read(&file).unwrap();
        // The writer is handed bytes only when there are some.
        assert!(log_bytes(&Unserializable).is_none());
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(Log::read(&file).unwrap(), Some(log));
    }

    #[test]
    fn the_log_records_each_session_once_and_lists_the_last_used_first() {
        let dir = tempfile::tempdir().unwrap();
        let file = Log::path(dir.path());
        let (a, b) = (SessionId::new(), SessionId::new());
        assert_eq!(Log::read(&file).unwrap(), None);
        let mut log = Log::default();
        log.touch(&a, "main-a");
        log.touch(&b, "main-b");
        log.sessions[1].last_used = 1;
        log.touch(&a, "main-a");
        log.save(&file).unwrap();
        let back = Log::read(&file).unwrap().unwrap();
        assert_eq!(back.sessions.len(), 2);
        assert!(back.has(&a) && back.has(&b));
        assert_eq!(back.newest_first()[0].session_id, a);
        assert_eq!(back.agent_of(&b), Some("main-b"));
        // Used in the same second, the one touched later is the newer: a
        // turn on `b` after `a` was seated (else `-c` after a restart joins
        // the idle agent seated last).
        let mut tie = back.clone();
        for entry in &mut tie.sessions {
            entry.last_used = 7;
        }
        tie.touch(&b, "main-b");
        for entry in &mut tie.sessions {
            entry.last_used = 7;
        }
        assert_eq!(tie.newest_first()[0].session_id, b);
        tie.touch(&a, "main-a");
        for entry in &mut tie.sessions {
            entry.last_used = 7;
        }
        assert_eq!(tie.newest_first()[0].session_id, a);
        let mut forgot = back;
        forgot.forget(&b);
        assert!(!forgot.has(&b) && forgot.has(&a));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A log that cannot be read is an error naming it, not an empty
        // log (which would forget every conversation), and so is one of
        // another shape (an entry naming no agent).
        std::fs::write(&file, "garbage").unwrap();
        let err = Log::read(&file).unwrap_err();
        assert!(err.to_string().contains(file.to_str().unwrap()), "{err}");
        std::fs::write(
            &file,
            serde_json::json!({"sessions": [{"session_id": a, "started_at": 1, "last_used": 2}]})
                .to_string(),
        )
        .unwrap();
        assert!(Log::read(&file).is_err());
    }

    /// A conversation that opens with notes before the first prompt is
    /// titled from a later page; the paging is bounded.
    #[tokio::test]
    async fn the_title_is_looked_for_past_the_first_page() {
        use meerkat_core::{SessionHistoryPage, SystemMessage};
        let session = SessionId::new();
        let history = |prompt_at: usize, len: usize| {
            let session = session.clone();
            move |offset: usize| {
                let messages: Vec<Message> = (offset..len.min(offset + TITLE_PAGE))
                    .map(|i| {
                        if i == prompt_at {
                            Message::User(meerkat_core::UserMessage::text("the real prompt"))
                        } else {
                            Message::System(SystemMessage::new(format!("note {i}")))
                        }
                    })
                    .collect();
                let page = SessionHistoryPage {
                    session_id: session.clone(),
                    message_count: len,
                    offset,
                    limit: Some(TITLE_PAGE),
                    has_more: offset + messages.len() < len,
                    messages,
                };
                async move { Some(page) }
            }
        };
        let late = TITLE_PAGE * 2 + 3;
        assert_eq!(
            count_and_title(history(late, 200)).await,
            (Some(200), Some("the real prompt".to_string()))
        );
        // Beyond the bound: counted, untitled.
        assert_eq!(
            count_and_title(history(TITLE_PAGE * TITLE_PAGES + 1, 500)).await,
            (Some(500), None)
        );
        // A short history without a prompt ends at its end.
        assert_eq!(count_and_title(history(99, 5)).await, (Some(5), None));
        let unreadable = |_offset: usize| async { None };
        assert_eq!(count_and_title(unreadable).await, (None, None));
    }

    #[test]
    fn a_title_is_the_first_user_line_cut_short() {
        let user = |text: &str| Message::User(meerkat_core::UserMessage::text(text.to_string()));
        assert_eq!(title(&[]), None);
        assert_eq!(
            title(&[user("  fix\n the   bug "), user("later")]).as_deref(),
            Some("fix the bug")
        );
        let long = "x".repeat(200);
        let cut = title(&[user(&long)]).unwrap();
        assert_eq!(cut.chars().count(), TITLE_CHARS);
        assert!(cut.ends_with('…'));
    }
}
