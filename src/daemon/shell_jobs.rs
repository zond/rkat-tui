//! The agents' background shell jobs (`shell` with `background`) end with
//! their conversation.
//!
//! The engine runs a background job on its own: the job outlives the turn
//! that started it, and its outcome comes back to the session that started
//! it as a notice, which starts a run of its own when the agent is idle.
//! It also outlives the conversation and the daemon: nothing in the engine
//! ends a session's jobs when the session is archived (`/new`, `/resume`,
//! the agent leaving) or when the mobs and the runtime stop, and a job still
//! recorded as running keeps its record so until its lease runs out
//! (`docs/evidence.md`, "Background shell jobs on Meerkat 0.9.21").
//!
//! [`ShellJobs`] ends them through the job store, as the engine's own
//! `shell_job_cancel` does: a job no attempt runs is cancelled at once; a
//! running one gets a durable cancel request, which its attempt reads on its
//! next lease heartbeat (every 10 s), ends the job's process group and
//! commits the cancellation. An end then waits, bounded, until the store
//! records every job it asked as ended: a job's cancellation is committed
//! only once its processes are contained, so that is the positive sign the
//! processes are gone. A job left past the wait is logged by id.
//!
//! Helpers start no background job (the gate refuses one,
//! [`crate::approval::engine::BACKGROUND_HELPER`]), so only the agents'
//! conversations hold any.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use meerkat::DetachedJobStore;
use meerkat_core::SessionId;
use meerkat_tools::builtin::shell::{end_session_shell_jobs, session_shell_jobs_not_ended};

/// The runners whose jobs are shell processes: `shell` with `background`,
/// and a monitor (withheld from every member, but a job an earlier build
/// recorded is ended too). The engine's own names
/// (`meerkat-tools` `builtin/shell/job_manager.rs`).
const SHELL_RUNNERS: [&str; 2] = ["meerkat.shell", "meerkat.monitor_script"];

/// How long an end waits for the jobs it asked to stop: a running job's
/// attempt reads the request on its next lease heartbeat, at most 10 s
/// later, and then ends its processes.
pub const END_WAIT: Duration = Duration::from_secs(20);

/// How often an end reads whether its jobs have ended.
const END_POLL: Duration = Duration::from_millis(100);

/// How many live jobs one read of the store looks at.
const LIVE_LIMIT: usize = 10_000;

/// What an end did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ended {
    /// The jobs it asked to stop.
    pub asked: usize,
    /// Those not recorded as ended when the wait ran out, or that the
    /// store refused or could not be read for, by id.
    pub left: Vec<String>,
}

/// Ends the agents' background shell jobs through the realm's job store.
pub struct ShellJobs {
    store: Arc<dyn DetachedJobStore>,
    /// How long an end waits ([`END_WAIT`]).
    wait: Duration,
}

impl std::fmt::Debug for ShellJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellJobs").finish_non_exhaustive()
    }
}

impl ShellJobs {
    /// Over the realm's job store (the persistence bundle's).
    #[must_use]
    pub fn new(store: Arc<dyn DetachedJobStore>) -> Self {
        Self {
            store,
            wait: END_WAIT,
        }
    }

    /// End the jobs `session` started, and wait until they are recorded
    /// as ended (at most [`END_WAIT`]).
    pub async fn end_of(&self, session: &SessionId) -> Ended {
        self.end(Some(session)).await
    }

    /// End every agent's jobs (the daemon stops), and wait as
    /// [`Self::end_of`] does.
    pub async fn end_all(&self) -> Ended {
        self.end(None).await
    }

    /// End `session`'s jobs off the caller's task (a conversation that was
    /// left: the switch does not wait for them).
    pub fn end_of_later(self: &Arc<Self>, session: SessionId) {
        let jobs = Arc::clone(self);
        tokio::spawn(async move {
            jobs.end_of(&session).await;
        });
    }

    /// The realm tags and origin sessions of the shell jobs that have not
    /// ended (of `session` only, when given).
    async fn origins(
        &self,
        session: Option<&SessionId>,
    ) -> Result<Vec<(String, SessionId)>, String> {
        let live = self
            .store
            .list_census_candidates(None, LIVE_LIMIT)
            .await
            .map_err(|err| err.to_string())?;
        let origins: BTreeSet<(String, SessionId)> = live
            .into_iter()
            .filter(|job| {
                job.terminal_result.is_none()
                    && SHELL_RUNNERS.contains(&job.spec.runner.name())
                    && session.is_none_or(|session| job.spec.origin_session_id == *session)
            })
            .map(|job| (job.spec.realm_id, job.spec.origin_session_id))
            .collect();
        Ok(origins.into_iter().collect())
    }

    async fn end(&self, session: Option<&SessionId>) -> Ended {
        let origins = match self.origins(session).await {
            Ok(origins) => origins,
            Err(err) => {
                tracing::warn!(error = %err, ?session, "the background shell jobs could not be read to end them");
                return Ended {
                    asked: 0,
                    left: vec![format!("the job store could not be read: {err}")],
                };
            }
        };
        if origins.is_empty() {
            return Ended::default();
        }
        let deadline = Instant::now() + self.wait;
        let mut ended = Ended::default();
        for (realm, origin) in &origins {
            match end_session_shell_jobs(Arc::clone(&self.store), realm, origin, Some(deadline))
                .await
            {
                Ok(end) => {
                    ended.asked += end.cancelled.len() + end.cancel_requested.len();
                    for (job, error) in end.unanswered {
                        tracing::warn!(%job, %error, session = %origin, "the store refused a background shell job's cancel");
                    }
                    for job in end.not_reached {
                        tracing::warn!(%job, session = %origin, "a background shell job was not asked to stop in time");
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, session = %origin, "a conversation's background shell jobs could not be listed to end them");
                }
            }
        }
        // Until every job of these conversations is recorded as ended: a
        // cancellation is committed once its processes are contained.
        loop {
            let mut left = Vec::new();
            for (realm, origin) in &origins {
                match session_shell_jobs_not_ended(Arc::clone(&self.store), realm, origin).await {
                    Ok(jobs) => left.extend(jobs.iter().map(ToString::to_string)),
                    Err(err) => left.push(format!("{origin}: {err}")),
                }
            }
            if left.is_empty() || Instant::now() >= deadline {
                ended.left = left;
                break;
            }
            tokio::time::sleep(END_POLL).await;
        }
        if ended.left.is_empty() {
            tracing::info!(asked = ended.asked, ?session, "background shell jobs ended");
        } else {
            tracing::warn!(left = ?ended.left, ?session, "background shell jobs still running after the wait to end them");
        }
        ended
    }
}
