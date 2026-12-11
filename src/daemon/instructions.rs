//! This build's own instructions on a conversation an earlier build began.
//!
//! An agent's instructions are written into its conversation's system
//! prompt once, when it is first seated; a helper's likewise. The engine
//! keeps that prompt row as it is across every later seat (a resume writes
//! no prompt), so after an upgrade an agent restored on an old
//! conversation keeps the old build's sentences about its tools and
//! helpers, and acts on them.
//!
//! On a seat on a stored conversation (a restore at start, `/resume`, an
//! attach to a conversation whose agent quit) and on a restored helper, the
//! daemon reads the conversation's prompt row: when it holds this build's
//! own sections word for word ([`agent_sections`], [`helper_sections`]),
//! nothing is done. Else the row is replaced through the engine's keyed
//! system-prompt update ([`meerkat_core::SystemPromptUpdateRequest`]): the
//! first one adopts the unkeyed row the first seat wrote, a later one
//! supersedes the latest version of [`PROMPT_KEY`]. The model and a
//! compaction read only the latest version of a key, so the old text does
//! not stay beside the new; the rest of the row (the base prompt, the
//! instruction files, the skills, the tools' instructions) is kept as it
//! was. The prompt row itself is the record of the revision: a row with
//! none of this build's text is older.
//!
//! The engine has no read of the prompt row alone: a history read loads the
//! whole session, seconds on a long one. So each conversation whose row
//! was seen holding this build's sections, or was brought up to them, is
//! noted in the realm ([`RECORD_FILE`]) under a digest of those sections
//! ([`Instructions::needs`]), and so is each conversation this daemon
//! seats fresh ([`Instructions::seated_fresh`]); a later seat with the same
//! sections reads nothing. A conversation with no note, or a note of other
//! sections (an upgrade that changed them), is read as before, and so is
//! every conversation when another daemon served the realm since the
//! record was written (an older build, which could change a conversation's
//! instructions and not the record; [`Instructions::served`]).
//!
//! The update needs the session idle; one refused as busy is made again
//! when its run ends ([`Instructions::run_ended`]). A member the engine
//! restored dormant is not woken for it: the engine writes a dormant
//! session's update store-only and its next build reads the new row
//! (`upgrades::an_agent_s_older_instructions_are_replaced_once`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use meerkat_core::{Message, SessionId};
use meerkat_rpc::session_runtime::SessionRuntime;
use serde::{Deserialize, Serialize};

use super::audit::{AuditLog, Line};
use crate::paths::{FileMode, write_atomic};

/// The key of the replaceable prompt slot this module writes.
pub const PROMPT_KEY: &str = "rkat-tui-instructions";

/// The record of the conversations whose instructions are known current,
/// under the realm directory.
pub const RECORD_FILE: &str = "tui_instructions.json";

/// The record's format version.
const RECORD_VERSION: u32 = 1;

/// The record's contents: each conversation and the digest of the
/// sections its prompt row was last seen holding ([`digest`]), and the
/// realm's last use as this daemon last recorded it in the realm's
/// manifest ([`crate::bootstrap::realm_home::record_use`]).
#[derive(Debug, Serialize, Deserialize)]
struct RecordFile {
    version: u32,
    #[serde(default)]
    current: BTreeMap<String, String>,
    /// Absent: the record names no use (it was written by a build before
    /// it, and is not trusted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    served: Option<String>,
}

/// The digest of `sections` the record keeps.
fn digest(sections: &[String]) -> String {
    let mut bytes = Vec::new();
    for section in sections {
        bytes.extend_from_slice(section.trim_end().as_bytes());
        bytes.push(0);
    }
    crate::hex::sha256(&bytes)
}

/// The conversations whose instructions are known current, in memory and
/// (when persistent) in [`RECORD_FILE`].
///
/// A daemon of a build without the record (0.1.19 and earlier) that serves
/// the realm in between may write its own instructions into a
/// conversation the record holds as current, and cannot clear the note.
/// Every build records the realm's last use in the realm's manifest when
/// it serves (`workspace.toml`'s `last_used`, to the second), and this
/// daemon notes each moment it records there ([`Instructions::served`]): a
/// record whose moment is not the manifest's at the next start is not
/// trusted, and every conversation is read once more.
#[derive(Debug)]
struct Record {
    /// The file (`None`: memory only).
    path: Option<PathBuf>,
    current: parking_lot::Mutex<BTreeMap<String, String>>,
    /// The realm's last use this daemon recorded last (`None`: none yet).
    served: parking_lot::Mutex<Option<String>>,
}

impl Record {
    /// The record under `realm_root`, whose manifest records `last_use`
    /// ([`crate::bootstrap::realm_home::last_use_of`]): a missing file is
    /// empty; one that cannot be read, parsed, is of another version or
    /// names another last use (another daemon served the realm since) is
    /// logged and taken as empty (every conversation is read once more).
    fn open(realm_root: &Path, last_use: Option<&str>) -> Self {
        let path = realm_root.join(RECORD_FILE);
        let current = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<RecordFile>(&bytes) {
                Ok(file) if file.version != RECORD_VERSION => {
                    tracing::warn!(path = %path.display(), version = file.version, "instructions record of an unknown version: each conversation's instructions are read");
                    BTreeMap::new()
                }
                Ok(file) if last_use.is_none() || file.served.as_deref() != last_use => {
                    tracing::info!(path = %path.display(), recorded = ?file.served, manifest = ?last_use, "the realm was served by another daemon since the instructions record was written: each conversation's instructions are read once");
                    BTreeMap::new()
                }
                Ok(file) => file.current,
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "instructions record unreadable: each conversation's instructions are read");
                    BTreeMap::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "instructions record unreadable: each conversation's instructions are read");
                BTreeMap::new()
            }
        };
        Self {
            path: Some(path),
            current: parking_lot::Mutex::new(current),
            served: parking_lot::Mutex::new(None),
        }
    }

    /// This daemon recorded `moment` as the realm's last use: noted and
    /// written (a failed write is logged; the next start reads every
    /// conversation once more).
    fn served(&self, moment: String) {
        let current = self.current.lock();
        *self.served.lock() = Some(moment);
        self.write(&current);
    }

    /// Write the record with `current` (held under its lock by the caller).
    fn write(&self, current: &BTreeMap<String, String>) {
        let Some(path) = &self.path else {
            return;
        };
        let file = RecordFile {
            version: RECORD_VERSION,
            current: current.clone(),
            served: self.served.lock().clone(),
        };
        let written = serde_json::to_vec_pretty(&file)
            .map_err(|err| err.to_string())
            .and_then(|bytes| {
                write_atomic(path, &bytes, FileMode::Private, path.parent())
                    .map_err(|err| err.to_string())
            });
        if let Err(err) = written {
            tracing::warn!(path = %path.display(), error = %err, "cannot write the instructions record; the next start reads the conversation's instructions again");
        }
    }

    /// Whether `session` is recorded as holding the sections of `digest`.
    fn holds(&self, session: &SessionId, digest: &str) -> bool {
        self.current
            .lock()
            .get(&session.to_string())
            .is_some_and(|recorded| recorded == digest)
    }

    /// Record `session` as holding the sections of `digest`. A failed write
    /// is logged: the next start reads the conversation again.
    fn note(&self, session: &SessionId, digest: String) {
        let mut current = self.current.lock();
        let key = session.to_string();
        if current.get(&key) == Some(&digest) {
            return;
        }
        current.insert(key, digest);
        self.write(&current);
    }
}

/// What the agent's clients are told once its instructions were replaced.
pub const UPGRADED_NOTICE: &str = "the agent's instructions were brought up to this build's";

/// The audit event of a replacement.
const AUDIT_EVENT: &str = "instructions_updated";

/// The start of the scratch-directory line
/// ([`crate::mobs::customizer::scratch_instruction`]): a section of its own.
const SCRATCH_LINE: &str = "Your scratch directory is ";

/// The start of the helper-models line
/// ([`crate::config::helper_models::HelperModels::instruction`]).
const MODELS_LINE: &str = "Helper models:";

/// The sections of an agent's instructions that are this build's own text
/// (the instruction files, the notes index and the helper models are the
/// workspace's and the settings', and stay as the conversation began);
/// `memory`: the realm's semantic memory is on; `jobs`: whether the agents
/// may start background shell jobs (the approval engine's
/// [`crate::approval::engine::ApprovalEngine::background_jobs`]).
#[must_use]
pub fn agent_sections(
    name: &str,
    memory: bool,
    jobs: crate::approval::policy::BackgroundJobs,
) -> Vec<String> {
    vec![
        crate::bootstrap::persona::coding_persona(jobs),
        crate::bootstrap::persona::agents_persona(name, jobs),
        super::deferral::PERSONA.to_string(),
        crate::bootstrap::persona::compaction_persona(memory, false),
    ]
}

/// The sections of a helper's instructions that are this build's own text;
/// `memory`: the realm's semantic memory is on.
#[must_use]
pub fn helper_sections(memory: bool) -> Vec<String> {
    vec![
        crate::bootstrap::persona::HELPER_PERSONA.to_string(),
        crate::bootstrap::persona::compaction_persona(memory, true),
    ]
}

/// Tests: `section` as an earlier build might have written it (its
/// heading, then a sentence this build does not have).
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn stale(section: &str) -> String {
    match section.split_once('\n') {
        Some((heading, rest)) => {
            format!("{heading}\n\nOLD-BUILD-LINE: what an earlier build said here.\n{rest}")
        }
        None => format!("{section}\nOLD-BUILD-LINE\n"),
    }
}

/// Whether `line` begins a section that is not one of this build's own:
/// where an earlier build's section ends in a prompt.
fn begins_other(line: &str) -> bool {
    line.starts_with("# ")
        || line.starts_with('<')
        || line.starts_with(SCRATCH_LINE)
        || line.starts_with(MODELS_LINE)
        || line.starts_with(crate::bootstrap::confinement::SANDBOX_INSTRUCTION)
}

/// The byte range in `prompt` of the section headed by `heading` (a line
/// of its own): from the heading to the next line that begins another
/// section, else the end.
fn span_of(prompt: &str, heading: &str) -> Option<std::ops::Range<usize>> {
    let mut offset = 0;
    let mut start = None;
    for line in prompt.split_inclusive('\n') {
        let text = line.trim_end_matches('\n');
        match start {
            None if text == heading => start = Some(offset),
            Some(start) if begins_other(text) => return Some(start..offset),
            _ => {}
        }
        offset += line.len();
    }
    start.map(|start| start..prompt.len())
}

/// `prompt` with this build's `sections` in it, or `None` when it holds
/// each of them word for word already.
///
/// A section is known by its heading (its first line): an earlier build's
/// section under the same heading is replaced, the first one found by all
/// of `sections` in their order and the others removed. A prompt holding
/// none of the headings gets the sections at its end.
#[must_use]
pub fn brought_up(prompt: &str, sections: &[String]) -> Option<String> {
    if sections
        .iter()
        .all(|section| prompt.contains(section.trim_end()))
    {
        return None;
    }
    let joined = sections
        .iter()
        .map(|section| section.trim_end())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut spans: Vec<std::ops::Range<usize>> = sections
        .iter()
        .filter_map(|section| section.lines().next())
        .filter_map(|heading| span_of(prompt, heading))
        .collect();
    spans.sort_by_key(|span| span.start);
    spans.dedup();
    let Some(first) = spans.first().cloned() else {
        return Some(format!("{}\n\n{joined}\n", prompt.trim_end()));
    };
    let mut out = String::with_capacity(prompt.len() + joined.len());
    out.push_str(&prompt[..first.start]);
    out.push_str(&joined);
    out.push_str(if first.end < prompt.len() {
        "\n\n"
    } else {
        "\n"
    });
    let mut at = first.end;
    for span in &spans[1..] {
        if span.start >= at {
            out.push_str(&prompt[at..span.start]);
            at = span.end;
        }
    }
    out.push_str(&prompt[at..]);
    Some(out)
}

/// The prompt row of `messages` that holds the conversation's
/// instructions: the latest version of [`PROMPT_KEY`], else the first
/// plain System row naming one of `sections`' headings, else the first
/// plain System row. With its index and keyed version.
fn target<'a>(
    messages: &'a [Message],
    sections: &[String],
) -> Option<(usize, &'a str, Option<meerkat_core::SystemPromptVersion>)> {
    let keyed = messages.iter().enumerate().rev().find_map(|(index, m)| {
        let Message::System(system) = m else {
            return None;
        };
        let version = system.prompt_version.as_ref()?;
        (version.key.as_str() == PROMPT_KEY).then_some((
            index,
            system.content.as_str(),
            Some(version.version),
        ))
    });
    if keyed.is_some() {
        return keyed;
    }
    let plain: Vec<(usize, &str)> = messages
        .iter()
        .enumerate()
        .filter_map(|(index, m)| match m {
            Message::System(system)
                if system.identity.is_none()
                    && system.prompt_version.is_none()
                    && system.instruction_activation.is_none()
                    && system.instruction_entry.is_none() =>
            {
                Some((index, system.content.as_str()))
            }
            _ => None,
        })
        .collect();
    let headings: Vec<&str> = sections.iter().filter_map(|s| s.lines().next()).collect();
    plain
        .iter()
        .find(|(_, content)| {
            headings
                .iter()
                .any(|heading| span_of(content, heading).is_some())
        })
        .or_else(|| plain.first())
        .map(|(index, content)| (*index, *content, None))
}

/// What a bring-up did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The conversation's instructions are this build's: nothing was sent.
    Current,
    /// They were replaced now.
    Updated,
    /// The session was busy: they are replaced when its run ends.
    Waiting,
    /// The conversation has no prompt row to bring up, or it could not be
    /// read or written (logged).
    Failed(String),
}

/// Who a conversation's instructions are for (the audit line names it).
#[derive(Debug, Clone)]
pub struct Whose {
    /// The agent, or the helper's label.
    pub name: String,
    /// The agent the audit line is of (`None`: a helper's, a line of the
    /// workspace's).
    pub agent: Option<String>,
    /// The sections this build gives it.
    pub sections: Vec<String>,
}

/// The daemon's bring-ups.
pub struct Instructions {
    runtime: Weak<SessionRuntime>,
    /// Where the audit lines go (none: the audit log did not open).
    audit: Option<Arc<AuditLog>>,
    /// The conversations whose bring-up waits for their run's end.
    waiting: parking_lot::Mutex<HashMap<SessionId, Whose>>,
    /// Tells the agents' side of a bring-up made at a run's end.
    on_updated: parking_lot::Mutex<Option<OnUpdated>>,
    /// Whether a bring-up was made with no `on_updated` (said once,
    /// [`crate::late`]).
    no_hook: std::sync::atomic::AtomicBool,
    /// The conversations whose instructions are known current.
    record: Record,
    /// Tests: the agents and helpers are seated with [`stale`] sections.
    #[cfg(any(test, feature = "test-support"))]
    stale: bool,
    /// Tests: how many conversations were read whole.
    #[cfg(any(test, feature = "test-support"))]
    reads: std::sync::atomic::AtomicUsize,
}

/// The name of the hook the daemon's start-up binds ([`crate::late`]).
const ON_UPDATED: &str = "the instructions' bring-up hook";

/// Called with the conversation and whose it is when a waiting bring-up
/// was made.
pub type OnUpdated = Arc<dyn Fn(&SessionId, &Whose) + Send + Sync>;

impl std::fmt::Debug for Instructions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Instructions").finish_non_exhaustive()
    }
}

impl Instructions {
    /// Over `runtime`'s sessions, writing the audit lines to `audit` and
    /// the record of current conversations under `realm_root`.
    #[must_use]
    pub fn new(
        runtime: &Arc<SessionRuntime>,
        audit: Option<Arc<AuditLog>>,
        realm_root: &Path,
    ) -> Arc<Self> {
        Arc::new(Self::built(runtime, audit, realm_root))
    }

    fn built(
        runtime: &Arc<SessionRuntime>,
        audit: Option<Arc<AuditLog>>,
        realm_root: &Path,
    ) -> Self {
        Self {
            runtime: Arc::downgrade(runtime),
            audit,
            waiting: parking_lot::Mutex::new(HashMap::new()),
            on_updated: parking_lot::Mutex::new(None),
            no_hook: std::sync::atomic::AtomicBool::new(false),
            record: Record::open(
                realm_root,
                crate::bootstrap::realm_home::last_use_of(realm_root).as_deref(),
            ),
            #[cfg(any(test, feature = "test-support"))]
            stale: false,
            #[cfg(any(test, feature = "test-support"))]
            reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Tests: [`Self::new`], seating with [`stale`] sections.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn stale(
        runtime: &Arc<SessionRuntime>,
        audit: Option<Arc<AuditLog>>,
        realm_root: &Path,
    ) -> Arc<Self> {
        Arc::new(Self {
            stale: true,
            ..Self::built(runtime, audit, realm_root)
        })
    }

    /// Tests: how many conversations were read whole for their
    /// instructions so far.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `section` as this daemon seats it (tests: [`stale`]).
    #[must_use]
    pub fn seated(&self, section: String) -> String {
        #[cfg(any(test, feature = "test-support"))]
        if self.stale {
            return stale(&section);
        }
        section
    }

    /// Call `on_updated` when a waiting bring-up was made.
    pub fn on_updated(&self, on_updated: OnUpdated) {
        *self.on_updated.lock() = Some(on_updated);
    }

    /// Whether [`Self::on_updated`] was called ([`crate::late`]).
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_bound(&self) -> bool {
        self.on_updated.lock().is_some()
    }

    /// This daemon recorded `moment` as the realm's last use in its
    /// manifest ([`crate::bootstrap::realm_home::record_use`]): the record
    /// names it, so the next start trusts the record only when no other
    /// daemon recorded a use since ([`Record`]).
    pub fn served(&self, moment: String) {
        self.record.served(moment);
    }

    /// `session` was seated fresh for `whose`: this build wrote its
    /// sections into the new conversation's prompt, so it is recorded as
    /// current and a later seat reads nothing for them.
    pub fn seated_fresh(&self, session: &SessionId, whose: &Whose) {
        #[cfg(any(test, feature = "test-support"))]
        if self.stale {
            return;
        }
        self.record.note(session, digest(&whose.sections));
    }

    /// Whether `messages` need a bring-up for `sections`.
    #[must_use]
    pub fn needed(messages: &[Message], sections: &[String]) -> bool {
        target(messages, sections)
            .is_some_and(|(_, prompt, _)| brought_up(prompt, sections).is_some())
    }

    /// Whether `session`'s stored conversation needs a bring-up for
    /// `whose` (unreadable: no). With `stored` (the caller read the
    /// conversation already, a seat whose classifier transcript was
    /// rebuilt from it) the messages answer, whatever the record says: the
    /// check is free there. Else a conversation recorded as holding these
    /// sections is not read, and any other is read; a record another
    /// daemon may have made untrue is not trusted at all ([`Record`]). One
    /// found current is recorded.
    pub async fn needs(
        &self,
        session: &SessionId,
        whose: &Whose,
        stored: Option<&[Message]>,
    ) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if self.stale {
            return false;
        }
        let digest = digest(&whose.sections);
        if stored.is_none() && self.record.holds(session, &digest) {
            return false;
        }
        let needed = match stored {
            Some(messages) => Self::needed(messages, &whose.sections),
            None => match self.messages(session).await {
                Ok(messages) => Self::needed(&messages, &whose.sections),
                Err(err) => {
                    tracing::warn!(%session, error = %err, "cannot read a conversation's instructions");
                    return false;
                }
            },
        };
        if !needed {
            self.record.note(session, digest);
        }
        needed
    }

    async fn messages(&self, session: &SessionId) -> Result<Vec<Message>, String> {
        #[cfg(any(test, feature = "test-support"))]
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let runtime = self.runtime.upgrade().ok_or("the daemon stops")?;
        runtime
            .session_service()
            .read_history(
                session,
                meerkat_core::SessionHistoryQuery {
                    offset: 0,
                    limit: None,
                },
            )
            .await
            .map(|page| page.messages)
            .map_err(|err| err.to_string())
    }

    /// Bring `session`'s instructions up to `whose`'s sections: the session
    /// is dormant (the engine writes it store-only, without waking it) or
    /// live and idle, or the update waits for its run's end.
    pub async fn bring_up(&self, session: &SessionId, whose: &Whose) -> Outcome {
        #[cfg(any(test, feature = "test-support"))]
        if self.stale {
            return Outcome::Current;
        }
        let messages = match self.messages(session).await {
            Ok(messages) => messages,
            Err(err) => return self.failed(session, whose, err),
        };
        let Some((index, prompt, version)) = target(&messages, &whose.sections) else {
            return self.failed(session, whose, "it has no system prompt".to_string());
        };
        let Some(content) = brought_up(prompt, &whose.sections) else {
            self.waiting.lock().remove(session);
            self.record.note(session, digest(&whose.sections));
            return Outcome::Current;
        };
        let Some(runtime) = self.runtime.upgrade() else {
            return Outcome::Failed("the daemon stops".to_string());
        };
        let Ok(key) = meerkat_core::SystemPromptKey::new(PROMPT_KEY) else {
            return Outcome::Failed("the prompt key is empty".to_string());
        };
        let request = meerkat_core::SystemPromptUpdateRequest {
            key,
            expected_version: version,
            target_message_index: version.is_none().then_some(index),
            content,
            actor: Some("rkat-tui".to_string()),
            expected_parent_revision: None,
        };
        match runtime.update_system_prompt(session, request).await {
            Ok(result) => {
                self.waiting.lock().remove(session);
                self.record.note(session, digest(&whose.sections));
                tracing::info!(%session, name = %whose.name, version = result.version.get(), "brought a conversation's instructions up to this build's");
                if let Some(audit) = &self.audit {
                    let mut line = Line::event(
                        AUDIT_EVENT,
                        format!(
                            "the instructions of `{}` were brought up to this build's (prompt version {})",
                            whose.name,
                            result.version.get()
                        ),
                    );
                    line.agent.clone_from(&whose.agent);
                    line.session = Some(session.to_string());
                    audit.write(&line);
                }
                Outcome::Updated
            }
            Err(err) if err.code == meerkat_rpc::error::SESSION_BUSY => {
                tracing::info!(%session, name = %whose.name, "a conversation's instructions are brought up when its run ends");
                self.waiting.lock().insert(session.clone(), whose.clone());
                Outcome::Waiting
            }
            Err(err) => self.failed(session, whose, err.message),
        }
    }

    fn failed(&self, session: &SessionId, whose: &Whose, why: String) -> Outcome {
        self.waiting.lock().remove(session);
        tracing::warn!(%session, name = %whose.name, %why, "cannot bring a conversation's instructions up to this build's");
        Outcome::Failed(why)
    }

    /// Whether a bring-up of `session` waits for its run's end.
    #[must_use]
    pub fn is_waiting(&self, session: &SessionId) -> bool {
        self.waiting.lock().contains_key(session)
    }

    /// Make `session`'s bring-up for `whose` when its run ends (it runs
    /// now).
    pub fn wait(&self, session: &SessionId, whose: Whose) {
        self.waiting.lock().insert(session.clone(), whose);
    }

    /// `session`'s run ended: a bring-up waiting for it is made now.
    pub async fn run_ended(&self, session: &SessionId) {
        let Some(whose) = self.waiting.lock().get(session).cloned() else {
            return;
        };
        if self.bring_up(session, &whose).await == Outcome::Updated {
            let on_updated = self.on_updated.lock().clone();
            match on_updated {
                Some(on_updated) => on_updated(session, &whose),
                None => crate::late::warn_once(&self.no_hook, ON_UPDATED),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::approval::policy::BackgroundJobs;

    fn prompt(sections: &[String]) -> String {
        format!(
            "You are a base prompt.\n\n# Instructions (from AGENTS.md)\n\nrules\n\n{}\n\nHelper models: on your own.\n\n# Inter-agent Communication\n\ntools\n",
            sections.join("\n\n")
        )
    }

    /// No section of this build holds a line that would end it early.
    #[test]
    fn a_section_of_this_build_is_one_span() {
        let mut all = agent_sections("main-ab12", true, BackgroundJobs::Offered);
        all.extend(helper_sections(true));
        for section in &all {
            let heading = section.lines().next().unwrap();
            assert!(heading.starts_with("# "), "{heading}");
            let span = span_of(section, heading).unwrap();
            assert_eq!(span, 0..section.len(), "{section}");
        }
        // The lines that end one are what the other sections begin with.
        let scratch = crate::mobs::customizer::scratch_instruction(std::path::Path::new("/s"));
        assert!(scratch.starts_with(SCRATCH_LINE), "{scratch}");
        let models = crate::config::helper_models::HelperModels::default().instruction();
        assert!(models.starts_with(MODELS_LINE), "{models}");
        let sandbox = crate::bootstrap::confinement::HomeGrants {
            ssh: Some("/h/.ssh".into()),
            git_config: true,
        }
        .instruction()
        .unwrap();
        assert!(begins_other(&sandbox), "{sandbox}");
    }

    #[test]
    fn a_prompt_with_this_build_s_sections_is_left_alone() {
        let sections = agent_sections("main-ab12", true, BackgroundJobs::Offered);
        assert_eq!(brought_up(&prompt(&sections), &sections), None);
    }

    /// An earlier build's sections are replaced in place: the rest of the
    /// prompt stays, the old sentences go, the new ones are there once.
    #[test]
    fn an_older_build_s_sections_are_replaced_in_place() {
        let sections = agent_sections("main-ab12", true, BackgroundJobs::Offered);
        let old: Vec<String> = sections.iter().map(|s| stale(s)).collect();
        let new = brought_up(&prompt(&old), &sections).unwrap();
        assert_eq!(new, prompt(&sections).replace("\n\n\n", "\n\n"));
        assert!(!new.contains("OLD-BUILD-LINE"), "{new}");
        assert_eq!(brought_up(&new, &sections), None);
    }

    /// A section an earlier build did not have joins the ones it had; one
    /// with no heading of this build's gets them at its end.
    #[test]
    fn missing_sections_are_added() {
        let sections = agent_sections("main-ab12", true, BackgroundJobs::Offered);
        let old = vec![stale(&sections[0]), stale(&sections[1])];
        let new = brought_up(&prompt(&old), &sections).unwrap();
        for section in &sections {
            assert_eq!(new.matches(section.trim_end()).count(), 1, "{new}");
        }
        assert!(new.contains("Helper models: on your own."), "{new}");
        let bare = "You are a base prompt.\n";
        let new = brought_up(bare, &helper_sections(true)).unwrap();
        assert!(
            new.starts_with("You are a base prompt.\n\n# Working as a helper"),
            "{new}"
        );
    }

    /// A fresh helper's `instructions.files` sections follow its persona:
    /// they begin with `# `, so an earlier build's persona ends where they
    /// begin, and a bring-up keeps them word for word.
    #[test]
    fn a_helper_s_instruction_files_stay_as_they_were() {
        let sections = helper_sections(true);
        let file =
            "# Instructions (from /opt/wrapper/notes.md)\n\nWRAPPER-RULES apply.\nsecond line";
        let old: Vec<String> = sections.iter().map(|s| stale(s)).collect();
        let prompt = format!(
            "You are a base prompt.\n\n{}\n\n{file}\n\nHelper models: on your own.\n",
            old.join("\n\n")
        );
        let new = brought_up(&prompt, &sections).unwrap();
        assert!(!new.contains("OLD-BUILD-LINE"), "{new}");
        assert_eq!(new.matches(file).count(), 1, "{new}");
        assert!(
            new.find(sections[0].trim_end()).unwrap() < new.find(file).unwrap(),
            "{new}"
        );
        assert_eq!(brought_up(&new, &sections), None);
    }

    /// The record holds a conversation under the digest of the sections
    /// it was seen holding: other sections (a build that changed them) are
    /// not held, it is read back by the next start, and a file of another
    /// version or that does not parse is taken as empty (each conversation
    /// is read again).
    #[test]
    fn the_record_holds_a_conversation_under_its_sections() {
        let realm = tempfile::tempdir().unwrap();
        let sections = helper_sections(true);
        let session = SessionId::new();
        let used = "2026-12-11T10:00:00Z";
        let record = Record::open(realm.path(), Some(used));
        assert!(!record.holds(&session, &digest(&sections)));
        record.served(used.to_string());
        record.note(&session, digest(&sections));
        assert!(record.holds(&session, &digest(&sections)));
        let other: Vec<String> = sections.iter().map(|s| stale(s)).collect();
        assert!(!record.holds(&session, &digest(&other)));
        assert!(!record.holds(&SessionId::new(), &digest(&sections)));

        let reopened = Record::open(realm.path(), Some(used));
        assert!(reopened.holds(&session, &digest(&sections)));

        let path = realm.path().join(RECORD_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("\"version\": 1", "\"version\": 2")).unwrap();
        assert!(!Record::open(realm.path(), Some(used)).holds(&session, &digest(&sections)));
        std::fs::write(&path, "not json").unwrap();
        assert!(!Record::open(realm.path(), Some(used)).holds(&session, &digest(&sections)));
    }

    /// A record is trusted only when the realm's manifest names the last
    /// use this daemon recorded: another daemon that served the realm
    /// since (an older build that could change a conversation's
    /// instructions and not the record) wrote another moment there, and a
    /// record that names none (an earlier build's of this file) or a realm
    /// whose manifest cannot be read is not trusted either.
    #[test]
    fn a_record_another_daemon_may_have_made_untrue_is_not_trusted() {
        let realm = tempfile::tempdir().unwrap();
        let sections = agent_sections("main-ab12", true, BackgroundJobs::Offered);
        let session = SessionId::new();
        let record = Record::open(realm.path(), None);
        record.note(&session, digest(&sections));
        record.served("2026-12-11T10:00:00Z".to_string());
        let held = |last_use: Option<&str>| {
            Record::open(realm.path(), last_use).holds(&session, &digest(&sections))
        };
        assert!(held(Some("2026-12-11T10:00:00Z")));
        assert!(!held(Some("2026-12-11T10:05:00Z")), "another daemon's use");
        assert!(!held(None), "no manifest");
        let path = realm.path().join(RECORD_FILE);
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file.as_object_mut().unwrap().remove("served");
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(
            !held(Some("2026-12-11T10:00:00Z")),
            "a record naming no use"
        );
    }

    fn system(content: &str) -> Message {
        Message::System(meerkat_core::types::SystemMessage::new(content))
    }

    /// The row brought up is the one holding the instructions, not a later
    /// `/remember` row.
    #[test]
    fn the_target_is_the_row_with_the_instructions() {
        let sections = helper_sections(true);
        let messages = vec![
            system("base\n\n# Working as a helper\n\nold\n"),
            system("# Remembered instruction\n\nx"),
        ];
        let (index, _, version) = target(&messages, &sections).unwrap();
        assert_eq!((index, version), (0, None));
        assert!(Instructions::needed(&messages, &sections));
    }
}
