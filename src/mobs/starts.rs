//! The fresh `assign` helpers whose start is under way, persisted under the
//! realm (`<realm>/tui_helper_starts.json`), so a start the daemon did not
//! finish converges at the next start.
//!
//! From Meerkat 0.9.20 a member spawned with a first message is a kickoff
//! whose notices wake every wired peer, so `assign` seats a fresh helper
//! with no first message and then sends its task as work
//! (`crate::daemon::assign`). A daemon that dies between the two leaves a
//! helper seated with no task: nothing would ever run it, and its caller
//! never heard of it. So each start is recorded before the helper is
//! seated ([`HelperStarts::begin`]) and the record goes once the start is
//! settled ([`HelperStarts::done`]): the task's send was accepted, or the
//! seat failed, or the helper whose task was refused was retired. What a
//! later daemon finds left over was never settled: its helper, still
//! seated, is retired before the agents are admitted
//! ([`retire_unfinished`]), and its caller is told once they are
//! ([`super::endings::HelperEndings::start_unfinished`]), then the record
//! goes ([`HelperStarts::resolved`]).
//!
//! A record of starts under way, not of helpers started properly: a helper
//! an earlier build seated (with its task as its first message) has no
//! record and is never taken for an unfinished one. Each record names the
//! daemon run that wrote it ([`HelperStarts::run`]), so a start of this
//! run is never resolved as a leftover, even one of the same name.
//!
//! A file that cannot be read is logged and taken as empty (the daemon
//! starts; at worst a helper of an unfinished start stays seated, idle);
//! one that cannot be written refuses the start, as a binding's write does.

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::registry::{HelperKey, HelperTag};
use crate::paths::{AtomicWriteError, FileMode, write_atomic};

/// The file, under the realm directory.
pub const STARTS_FILE: &str = "tui_helper_starts.json";

/// The file format's version.
const FORMAT_VERSION: u32 = 1;

/// One helper start under way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRecord {
    /// The helper's mob and member identity.
    #[serde(flatten)]
    pub key: HelperKey,
    /// Whom it works for, its label path (its caller's path and its name)
    /// and its kind: what its caller is told by.
    #[serde(flatten)]
    pub tag: HelperTag,
    /// The daemon run that began it ([`HelperStarts::run`]).
    pub run: String,
}

/// The file's contents.
#[derive(Debug, Serialize, Deserialize)]
struct FileFormat {
    version: u32,
    #[serde(default)]
    starts: Vec<StartRecord>,
}

/// Failures writing the file.
#[derive(Debug, thiserror::Error)]
pub enum StartsError {
    #[error("cannot encode the helper starts: {0}")]
    Encode(serde_json::Error),
    #[error(transparent)]
    Write(#[from] AtomicWriteError),
}

/// The helper starts under way, in memory and (when persistent) in the
/// file; every change is written whole, atomically, under the one lock.
#[derive(Debug)]
pub struct HelperStarts {
    /// The file (`None`: memory only).
    path: Option<PathBuf>,
    /// This daemon run's id.
    run: String,
    starts: Mutex<Vec<StartRecord>>,
    /// Tests: what they set and observe.
    #[cfg(any(test, feature = "test-support"))]
    probe: StartsProbe,
}

/// The tests' switch and record.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
struct StartsProbe {
    /// A start goes no further once its helper is seated
    /// ([`HelperStarts::stop_before_task`]).
    stop_before_task: std::sync::atomic::AtomicBool,
    /// Each leftover resolved at this start, and whether it was seated.
    resolved: Mutex<Vec<(HelperKey, bool)>>,
}

/// An id for this daemon run.
fn run_id() -> String {
    crate::hex::random::<8>().unwrap_or_else(|_| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        format!("{nanos:x}-{}", std::process::id())
    })
}

impl HelperStarts {
    /// The starts recorded under `realm_root`. A missing file is none; one
    /// that cannot be read or parsed is logged and taken as none.
    #[must_use]
    pub fn open(realm_root: &Path) -> Self {
        let path = realm_root.join(STARTS_FILE);
        let starts = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<FileFormat>(&bytes) {
                Ok(file) if file.version == FORMAT_VERSION => file.starts,
                Ok(file) => {
                    tracing::warn!(path = %path.display(), version = file.version, "helper starts of an unknown version: none is resolved");
                    Vec::new()
                }
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "helper starts unreadable: none is resolved");
                    Vec::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "helper starts unreadable: none is resolved");
                Vec::new()
            }
        };
        Self::with(Some(path), starts)
    }

    /// No starts, in memory only.
    #[must_use]
    pub fn in_memory() -> Self {
        Self::with(None, Vec::new())
    }

    fn with(path: Option<PathBuf>, starts: Vec<StartRecord>) -> Self {
        Self {
            path,
            run: run_id(),
            starts: Mutex::new(starts),
            #[cfg(any(test, feature = "test-support"))]
            probe: StartsProbe::default(),
        }
    }

    /// Write `starts` whole.
    fn persist(&self, starts: &[StartRecord]) -> Result<(), StartsError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = FileFormat {
            version: FORMAT_VERSION,
            starts: starts.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(StartsError::Encode)?;
        write_atomic(path, &bytes, FileMode::Private, path.parent())?;
        Ok(())
    }

    /// The start of `key` (`tag`) begins now, before it is seated: recorded
    /// in this run's name (one of this run under that key is replaced).
    ///
    /// # Errors
    ///
    /// The file cannot be written: nothing is recorded, and the start
    /// must not go on.
    pub fn begin(&self, key: &HelperKey, tag: &HelperTag) -> Result<(), StartsError> {
        let mut starts = self.starts.lock();
        let mut next = starts.clone();
        next.retain(|start| !(start.key == *key && start.run == self.run));
        next.push(StartRecord {
            key: key.clone(),
            tag: tag.clone(),
            run: self.run.clone(),
        });
        self.persist(&next)?;
        *starts = next;
        Ok(())
    }

    /// The start of `key` in this run is settled: its record goes. A
    /// failed write is logged; the record stays in the file, and a later
    /// start resolves it (retires the helper if it is still seated).
    pub fn done(&self, key: &HelperKey) {
        self.remove(|start| start.key == *key && start.run == self.run);
    }

    /// The starts earlier runs left unfinished.
    #[must_use]
    pub fn leftover(&self) -> Vec<StartRecord> {
        self.starts
            .lock()
            .iter()
            .filter(|start| start.run != self.run)
            .cloned()
            .collect()
    }

    /// The leftover `record` is resolved (its helper is not seated, its
    /// caller was told): it goes.
    pub fn resolved(&self, record: &StartRecord) {
        self.remove(|start| start == record);
    }

    fn remove(&self, gone: impl Fn(&StartRecord) -> bool) {
        let mut starts = self.starts.lock();
        if !starts.iter().any(&gone) {
            return;
        }
        starts.retain(|start| !gone(start));
        if let Err(err) = self.persist(&starts) {
            tracing::warn!(error = %err, "the helper starts were not saved: a start settled now may be resolved again at the next start");
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl HelperStarts {
    /// Tests: this daemon run's id, which its records carry.
    #[must_use]
    pub fn run(&self) -> &str {
        &self.run
    }

    /// Tests: from now on a fresh helper's start goes no further once it is
    /// seated, as if the daemon stopped there (its record stays, its task
    /// is not sent).
    pub fn stop_before_task(&self) {
        self.probe
            .stop_before_task
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Tests: whether a start stops once its helper is seated
    /// ([`Self::stop_before_task`]).
    #[must_use]
    pub fn stops_before_task(&self) -> bool {
        self.probe
            .stop_before_task
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Tests: the leftovers retired or found gone at this start, with
    /// whether each was seated.
    #[must_use]
    pub fn resolved_at_start(&self) -> Vec<(HelperKey, bool)> {
        self.probe.resolved.lock().clone()
    }

    /// Tests: every record held now, this run's too.
    #[must_use]
    pub fn records(&self) -> Vec<StartRecord> {
        self.starts.lock().clone()
    }
}

/// Retire through `state` the seated helper of every start an earlier run
/// left unfinished ([`HelperStarts::leftover`]), before the agents are
/// admitted: nobody can reach it as a helper. Each is settled in
/// `registry`'s endings with nothing told (its caller is told once the
/// agents are, [`super::endings::HelperEndings::start_unfinished`]) and its
/// retire owed, so a stop before it reaches the engine leaves it to the
/// next start. Returns the records whose helper is gone now (retired, or
/// not seated); a helper the engine kept refusing to retire stays seated
/// and its record stays, for the next start.
pub async fn retire_unfinished(
    state: &meerkat_mob_mcp::MobMcpState,
    registry: &super::HelperRegistry,
) -> Vec<StartRecord> {
    let mut gone = Vec::new();
    for record in registry.starts().leftover() {
        let key = &record.key;
        let handle = match state.handle_for(&key.mob).await {
            Ok(handle) => handle,
            Err(err) => {
                // Its mob is gone (destroyed): so is the helper.
                tracing::info!(helper = %key, error = %err, "the mob of a helper whose start was not finished cannot be reached: it is not seated");
                #[cfg(any(test, feature = "test-support"))]
                registry
                    .starts()
                    .probe
                    .resolved
                    .lock()
                    .push((key.clone(), false));
                gone.push(record);
                continue;
            }
        };
        let seated = handle
            .list_members()
            .await
            .iter()
            .any(|member| member.agent_identity == key.member);
        if seated {
            tracing::info!(helper = %key, "a helper the last daemon seated and stopped before giving its task: it is retired");
            registry.endings().left(key);
            registry.owe_retire(key);
            if let Err(err) = registry
                .endings()
                .retirements()
                .stop_helper(&handle, key)
                .await
            {
                tracing::warn!(helper = %key, error = %err, "a helper whose start was not finished stays seated: it is retired at the next start");
                continue;
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        registry
            .starts()
            .probe
            .resolved
            .lock()
            .push((key.clone(), seated));
        gone.push(record);
    }
    gone
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::mobs::{HelperContext, HelperKind, HelperLife};
    use meerkat_core::SessionId;
    use meerkat_mob::{AgentIdentity, MobId};

    fn key(name: &str) -> HelperKey {
        HelperKey::new(MobId::from("tui"), AgentIdentity::from(name))
    }

    fn tag(name: &str) -> HelperTag {
        HelperTag {
            owner: SessionId::new(),
            path: vec![name.to_string()],
            model: "m".into(),
            kind: HelperKind::Started(HelperContext::Fresh, HelperLife::Single),
        }
    }

    /// A start begun and not settled is a leftover for the next run, with
    /// what its caller is told by; one settled leaves no record; the next
    /// run's own starts are not leftovers, and a resolved one goes.
    #[test]
    fn an_unsettled_start_is_left_over_for_the_next_run_only() {
        let dir = tempfile::tempdir().unwrap();
        let first = HelperStarts::open(dir.path());
        first.begin(&key("scout"), &tag("scout")).unwrap();
        first.begin(&key("done"), &tag("done")).unwrap();
        first.done(&key("done"));
        assert!(first.leftover().is_empty(), "its own starts are not");
        let text = std::fs::read_to_string(dir.path().join(STARTS_FILE)).unwrap();
        assert!(
            text.contains("scout") && !text.contains("\"done\""),
            "{text}"
        );

        let second = HelperStarts::open(dir.path());
        assert_ne!(second.run(), first.run());
        let left = second.leftover();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].key, key("scout"));
        assert_eq!(left[0].tag.label(), "scout");
        // A start of this run under the same name is its own.
        second.begin(&key("scout"), &tag("scout")).unwrap();
        assert_eq!(second.leftover(), left);
        second.resolved(&left[0]);
        assert!(second.leftover().is_empty());
        assert_eq!(second.records().len(), 1, "this run's start stays");
        second.done(&key("scout"));
        let reopened = HelperStarts::open(dir.path());
        assert!(reopened.records().is_empty());
    }

    /// The normal path leaves nothing: begun and done, the file holds no
    /// start.
    #[test]
    fn a_settled_start_leaves_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let starts = HelperStarts::open(dir.path());
        starts.begin(&key("scout"), &tag("scout")).unwrap();
        starts.done(&key("scout"));
        assert!(HelperStarts::open(dir.path()).records().is_empty());
    }

    /// A damaged, unknown or unreadable file does not stop the daemon: it
    /// is taken as no starts, and the next write replaces it.
    #[test]
    fn a_damaged_or_unreadable_file_is_taken_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STARTS_FILE);
        for damaged in [
            "{not json".to_string(),
            r#"{"version": 99, "starts": []}"#.to_string(),
            r#"{"version": 1, "starts": [{"mob": 3}]}"#.to_string(),
        ] {
            std::fs::write(&path, &damaged).unwrap();
            let starts = HelperStarts::open(dir.path());
            assert!(starts.records().is_empty(), "{damaged}");
            starts.begin(&key("scout"), &tag("scout")).unwrap();
            assert_eq!(HelperStarts::open(dir.path()).records().len(), 1);
        }
        // A directory where the file should be: unreadable, and a start
        // cannot be recorded (refused, so it does not go on).
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let starts = HelperStarts::open(dir.path());
        assert!(starts.records().is_empty());
        assert!(starts.begin(&key("scout"), &tag("scout")).is_err());
        assert!(starts.records().is_empty(), "nothing recorded");
    }
}
