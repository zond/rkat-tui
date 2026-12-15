//! A checkpoint's steps for an agent and for a helper
//! ([`crate::daemon::checkpoint`] says what a checkpoint is): the status
//! run, the review, and the verdict's line, audit line and continue.

use std::sync::Arc;

use meerkat_core::types::HandlingMode;
use meerkat_core::{AgentEvent, SessionId};
use meerkat_mob::{AgentIdentity, BoundedResultSpec, BoundedTurnFailure, MemberTurnOptions, MobId};
use tokio::sync::{mpsc, oneshot, watch};

use super::super::MOB_ID;
use super::Agents;
use super::notes::steer_member;
use crate::approval::checkpoint::CheckpointVerdict;
use crate::config::registry::{CHECKPOINT_CONTINUES, int_in_force};
use crate::daemon::checkpoint::{
    Begun, CONTINUE_INSTRUCTION, CONTINUE_LABEL, Line, MAX_STATUS, Outcome, STATUS_LABEL, Subject,
    fork_retired_line, is_status_request, plain, reason_of_error, status_request,
};
use crate::daemon::protocol::TriggerCause;
use crate::mobs::endings::LimitReached;

/// Whose run a checkpoint reviews, with the session whose transcript it
/// reads.
#[derive(Clone, Copy)]
enum Reviewed<'a> {
    /// The agent's own run, on its session.
    Agent(&'a SessionId),
    /// A helper's run, on the session of the agent it works for (the
    /// user's words read as the agent's).
    Helper(&'a SessionId),
}

/// Why a status could not be read.
enum StatusError {
    /// The user cancelled the checkpoint (its run was interrupted).
    Cancelled,
    /// Anything else, in words.
    Failed(String),
}

/// What asking for a status came to.
struct Asked {
    /// The status, or why there is none.
    status: Result<String, StatusError>,
    /// Its status run started (its end, seen or not, is the checkpoint's).
    ran: bool,
}

/// How many of the status turn's own events wait to be read.
const STATUS_EVENTS: usize = 64;

/// The longest a status request may wait for its run to start (the runs
/// queued ahead of it take their time; this only bounds a start that is
/// never seen).
const STATUS_QUEUE_WAIT: std::time::Duration = std::time::Duration::from_hours(1);

/// Resolve when `cancelled` turns `true` (never when its sender is gone).
async fn until_cancelled(cancelled: &mut watch::Receiver<bool>) {
    if cancelled.wait_for(|cancelled| *cancelled).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Read the status turn's own events (`events`) to their end, telling
/// `started` when its run starts: the status run is known by its input
/// ([`is_status_request`]), so an event of another run never counts.
async fn watch_start(
    mut events: mpsc::Receiver<meerkat_core::EventEnvelope<AgentEvent>>,
    started: oneshot::Sender<()>,
) {
    let mut started = Some(started);
    while let Some(event) = events.recv().await {
        if let AgentEvent::RunStarted { input, .. } = &event.payload
            && input
                .prompt_text()
                .is_some_and(|text| is_status_request(&text))
            && let Some(started) = started.take()
        {
            let _ = started.send(());
        }
    }
}

impl Agents {
    /// `name`'s run in `session` ended at its limit after `steps` model
    /// calls: its checkpoint starts, off the caller's task (one at a time).
    pub(crate) fn agent_at_limit(self: &Arc<Self>, name: &str, session: &SessionId, steps: u64) {
        let subject = Subject::Agent(name.to_string());
        let Some(begun) = self.checkpoints.begin(&subject) else {
            tracing::debug!(agent = %name, "a checkpoint of the agent is under way already");
            return;
        };
        let agents = Arc::clone(self);
        let (name, session) = (name.to_string(), session.clone());
        let id = begun.id;
        let task = tokio::spawn(async move {
            agents.agent_checkpoint(&name, &session, steps, begun).await;
            agents.checkpoints.end(&Subject::Agent(name), id);
        });
        self.checkpoints.running(&subject, id, task.abort_handle());
    }

    /// The user interrupted `name` or sent it a message: a checkpoint of
    /// it under way is cancelled (nothing continues); a message also
    /// starts its streak again.
    pub(crate) fn user_acted(&self, name: &str, message: bool) {
        let subject = Subject::Agent(name.to_string());
        if self.checkpoints.cancel(&subject) {
            tracing::info!(agent = %name, "the user cancelled the agent's checkpoint");
        }
        if message {
            self.checkpoints.reset(&subject);
        }
    }

    /// An agent's checkpoint, start to end.
    async fn agent_checkpoint(&self, name: &str, session: &SessionId, steps: u64, begun: Begun) {
        let Begun { id, mut cancelled } = begun;
        // Busy all along: no idle note goes meanwhile.
        let _busy = self.core.activity.sending(name);
        let subject = Subject::Agent(name.to_string());
        let request = status_request(steps);
        self.audit_run(
            name,
            None,
            "checkpoint",
            format!("after {steps} steps; the agent is asked for its status"),
        );
        self.tell_triggered(
            name,
            session,
            (TriggerCause::Checkpoint, STATUS_LABEL.to_string()),
            request.clone(),
        );
        let (mob, member) = (MobId::from(MOB_ID), AgentIdentity::from(name));
        let status = tokio::select! {
            asked = self.ask_status(&mob, &member, request) => asked.status,
            () = until_cancelled(&mut cancelled) => Err(StatusError::Cancelled),
        };
        // The runs an input queued ahead of the status request started
        // count too.
        let steps = steps + self.checkpoints.extra_steps(&subject);
        let mut outcome = match status {
            Err(StatusError::Cancelled) => Outcome::Cancelled,
            Err(StatusError::Failed(why)) => Outcome::Stopped(format!(
                "the agent's status could not be read: {}",
                plain(&why)
            )),
            Ok(status) => {
                let cap = int_in_force(&CHECKPOINT_CONTINUES, &self.core.settings.layers());
                let streak = self.checkpoints.streak(&subject);
                self.review(
                    Reviewed::Agent(session),
                    &status,
                    steps,
                    streak,
                    cap,
                    &mut cancelled,
                )
                .await
            }
        };
        if *cancelled.borrow() {
            outcome = Outcome::Cancelled;
        }
        if self.core.lifecycle.is_terminating() || !self.is_live(name) {
            return;
        }
        let line = Line {
            helper: None,
            steps,
        };
        if let Outcome::Continuing(_) = outcome {
            self.checkpoints.continued(&subject);
        }
        self.decided(name, session, &line, &outcome);
        // Over before the continue run starts: that run may reach its own
        // checkpoint at once.
        self.checkpoints.end(&subject, id);
        if let Outcome::Continuing(_) = outcome {
            self.tell_triggered(
                name,
                session,
                (TriggerCause::Checkpoint, CONTINUE_LABEL.to_string()),
                CONTINUE_INSTRUCTION.to_string(),
            );
            let sent =
                super::notes::steer_agent(&self.core, name, CONTINUE_INSTRUCTION.to_string()).await;
            if let Err(err) = sent {
                tracing::warn!(agent = %name, error = %err, "the agent was not told to go on");
                self.notice(
                    name,
                    true,
                    format!("the agent was not told to go on after its checkpoint: {err}; say \"continue\" to go on"),
                );
            }
        }
    }

    /// The review of a status (`streak` automatic continues in a row so
    /// far, `cap` allowed): the cap first, then the classifier's model.
    async fn review(
        &self,
        reviewed: Reviewed<'_>,
        status: &str,
        steps: u64,
        streak: u64,
        cap: u64,
        cancelled: &mut watch::Receiver<bool>,
    ) -> Outcome {
        if streak >= cap {
            return Outcome::Capped(cap);
        }
        let (session, helper) = match reviewed {
            Reviewed::Agent(session) => (session, false),
            Reviewed::Helper(session) => (session, true),
        };
        let verdict = tokio::select! {
            verdict = self.core.engine.review_checkpoint(session, helper, status, steps) => verdict,
            () = until_cancelled(cancelled) => return Outcome::Cancelled,
        };
        match verdict {
            Ok(CheckpointVerdict::Continue { reason }) => Outcome::Continuing(plain(&reason)),
            Ok(CheckpointVerdict::Stop { reason }) => Outcome::Stopped(plain(&reason)),
            Err(err) => Outcome::Stopped(reason_of_error(&err)),
        }
    }

    /// The verdict `outcome` of a checkpoint of `session` (an agent's, or
    /// the one its helper works for): counted, audited and told to the
    /// clients of the agent `name`.
    fn decided(&self, name: &str, session: &SessionId, line: &Line<'_>, outcome: &Outcome) {
        let text = line.text(outcome);
        match outcome {
            Outcome::Continuing(_) => self.core.engine.checkpoint_decided(session, true),
            Outcome::Stopped(_) | Outcome::Capped(_) => {
                self.core.engine.checkpoint_decided(session, false);
            }
            Outcome::Cancelled => {}
        }
        self.audit_run(name, None, "checkpoint_verdict", text.clone());
        self.notice(name, !matches!(outcome, Outcome::Continuing(_)), text);
    }

    fn notice(&self, name: &str, warn: bool, text: String) {
        self.core.decisions.agent_notice(name, warn, text);
    }

    /// Ask `member` of `mob` for its status in a run of its own with its
    /// tools off, and wait for its answer: for its run to start as long as
    /// the runs queued ahead of it take, then at most
    /// [`crate::daemon::checkpoint::Checkpoints::status_wait`] from that
    /// start.
    async fn ask_status(&self, mob: &MobId, member: &AgentIdentity, request: String) -> Asked {
        let failed = |err: &dyn std::fmt::Display| Asked {
            status: Err(StatusError::Failed(err.to_string())),
            ran: false,
        };
        let spec = match BoundedResultSpec::new("checkpoint status", MAX_STATUS) {
            Ok(spec) => spec,
            Err(err) => return failed(&err),
        };
        let handle = match self.core.state.handle_for(mob).await {
            Ok(handle) => handle,
            Err(err) => return failed(&err),
        };
        let member_id = member;
        let member = match handle.member(member).await {
            Ok(member) => member,
            Err(err) => return failed(&err),
        };
        let overlay = meerkat_core::TurnToolOverlay {
            tool_choice_plan: vec![meerkat_core::ToolChoice::None],
            ..meerkat_core::TurnToolOverlay::default()
        };
        let (events_tx, events_rx) = mpsc::channel(STATUS_EVENTS);
        let (started_tx, mut started_rx) = oneshot::channel();
        tokio::spawn(watch_start(events_rx, started_tx));
        let turn = {
            let _admitted = super::notes::admitted(&self.core, mob, member_id).await;
            member
                .start_turn_bounded(
                    request,
                    HandlingMode::Queue,
                    MemberTurnOptions::new().with_turn_tool_overlay(overlay),
                    Some(events_tx),
                    spec.clone(),
                )
                .await
        };
        let turn = match turn {
            Ok(turn) => turn,
            Err(err) => return failed(&err),
        };
        let wait = turn.wait_bounded(spec);
        tokio::pin!(wait);
        let late = || Asked {
            status: Err(StatusError::Failed("it did not answer in time".to_string())),
            ran: true,
        };
        // The runs queued ahead of it are not its own: its wait counts
        // from its start (with a bound on the queue, should its start
        // never be seen).
        let queued = tokio::time::sleep(STATUS_QUEUE_WAIT);
        tokio::pin!(queued);
        let answered = tokio::select! {
            answered = &mut wait => Some(answered),
            started = &mut started_rx => match started {
                Ok(()) => None,
                // Its events ended with no start: its end is near.
                Err(_) => match tokio::time::timeout_at(queued.deadline(), &mut wait).await {
                    Ok(answered) => Some(answered),
                    Err(_) => return late(),
                },
            },
            () = &mut queued => return late(),
        };
        let ran = match &answered {
            None | Some(Ok(_)) => true,
            Some(Err(_)) => started_rx.try_recv().is_ok(),
        };
        let answered = match answered {
            Some(answered) => answered,
            None => match tokio::time::timeout(self.checkpoints.status_wait(), &mut wait).await {
                Ok(answered) => answered,
                Err(_) => return late(),
            },
        };
        let status = match answered {
            Ok(result) => {
                let (_, result) = result.into_parts();
                let text = result.result().text().trim().to_string();
                if text.is_empty() {
                    Err(StatusError::Failed("its answer was empty".to_string()))
                } else {
                    Ok(text)
                }
            }
            Err(err) => match err.failure() {
                BoundedTurnFailure::Cancelled { .. } => Err(StatusError::Cancelled),
                other => Err(StatusError::Failed(other.to_string())),
            },
        };
        Asked { status, ran }
    }

    /// A helper's run reached its limit: its checkpoint starts, off the
    /// caller's task (one at a time per helper). A fork's first run is no
    /// checkpoint: the engine retired the fork, and the user is told so.
    pub(crate) fn helper_at_limit(self: &Arc<Self>, reached: LimitReached) {
        if reached.fork_retired {
            let label = reached.tag.label().to_string();
            let line = fork_retired_line(&label, reached.steps);
            match self.agent_running_as(&reached.tag.owner) {
                Some(agent) => {
                    self.audit_run(&agent, None, "checkpoint_verdict", line.clone());
                    self.notice(&agent, true, line);
                }
                None => {
                    tracing::info!(helper = %reached.key, %line, "a fork retired at its limit; its agent is gone");
                }
            }
            return;
        }
        let subject = Subject::Helper(reached.key.clone());
        let Some(begun) = self.checkpoints.begin(&subject) else {
            tracing::debug!(helper = %reached.key, "a checkpoint of the helper is under way already");
            return;
        };
        let agents = Arc::clone(self);
        let id = begun.id;
        let task = tokio::spawn(async move {
            let key = reached.key.clone();
            agents.helper_checkpoint(reached, begun).await;
            let subject = Subject::Helper(key.clone());
            agents.checkpoints.end(&subject, id);
            // A helper that ended needs no streak kept.
            if !agents.core.registry.endings().is_live(&key) {
                agents.checkpoints.forget(&subject);
            }
        });
        self.checkpoints.running(&subject, id, task.abort_handle());
    }

    /// A helper's checkpoint, start to end: the user's line goes to the
    /// clients of the agent it works for; a stop is told to its parent
    /// ([`crate::mobs::endings::HelperEndings::checkpoint_stopped`]), and
    /// the helper stays seated either way.
    async fn helper_checkpoint(&self, reached: LimitReached, begun: Begun) {
        let Begun { id, mut cancelled } = begun;
        let LimitReached {
            key,
            tag,
            steps,
            continued,
            ..
        } = reached;
        let subject = Subject::Helper(key.clone());
        let endings = self.core.registry.endings();
        let label = tag.label().to_string();
        let agent = self.agent_running_as(&tag.owner);
        if let Some(agent) = &agent {
            self.audit_run(
                agent,
                None,
                "checkpoint",
                format!("helper {label} after {steps} steps; it is asked for its status"),
            );
        }
        let Asked { status, ran } = tokio::select! {
            asked = self.ask_status(&key.mob, &key.member, status_request(steps)) => asked,
            () = until_cancelled(&mut cancelled) => Asked { status: Err(StatusError::Cancelled), ran: false },
        };
        // Stopped by the user meanwhile: its parent was told so.
        if !endings.is_live(&key) || self.core.lifecycle.is_terminating() {
            return;
        }
        // The runs an input queued ahead of the status request started are
        // the checkpoint's too.
        let steps = steps + endings.checkpoint_extra_steps(&key);
        let (outcome, status) = match status {
            Err(StatusError::Cancelled) => (Outcome::Cancelled, String::new()),
            Err(StatusError::Failed(why)) => (
                Outcome::Stopped(format!("its status could not be read: {}", plain(&why))),
                String::new(),
            ),
            Ok(status) => {
                let cap = int_in_force(&CHECKPOINT_CONTINUES, &self.core.settings.layers());
                let streak = self.checkpoints.streak_at(&subject, continued);
                let outcome = self
                    .review(
                        Reviewed::Helper(&tag.owner),
                        &status,
                        steps,
                        streak,
                        cap,
                        &mut cancelled,
                    )
                    .await;
                (outcome, status)
            }
        };
        if self.core.lifecycle.is_terminating() {
            return;
        }
        let line = Line {
            helper: Some(&label),
            steps,
        };
        // A verdict that finds the helper gone applies nothing, and says so.
        if !endings.is_live(&key) {
            let text = line.ended_meanwhile(&outcome);
            match &agent {
                Some(agent) => {
                    self.audit_run(agent, None, "checkpoint_verdict", text.clone());
                    self.notice(agent, true, text);
                }
                None => {
                    tracing::info!(helper = %key, verdict = %text, "a helper's checkpoint; its agent is gone");
                }
            }
            return;
        }
        endings.checkpoint_decided(&key, ran);
        match &outcome {
            Outcome::Continuing(_) => self.checkpoints.continued(&subject),
            Outcome::Stopped(_) | Outcome::Capped(_) => {
                endings.checkpoint_stopped(&key, steps, outcome.reason(), status);
                self.checkpoints.reset(&subject);
            }
            Outcome::Cancelled => {}
        }
        match &agent {
            Some(agent) => self.decided(agent, &tag.owner, &line, &outcome),
            None => {
                tracing::info!(helper = %key, verdict = %line.text(&outcome), "a helper's checkpoint; its agent is gone");
            }
        }
        self.checkpoints.end(&subject, id);
        if let Outcome::Continuing(_) = outcome
            && let Err(err) = steer_member(
                &self.core,
                &key.mob,
                key.member.clone(),
                CONTINUE_INSTRUCTION.to_string(),
            )
            .await
        {
            tracing::warn!(helper = %key, error = %err, "the helper was not told to go on");
            endings.checkpoint_stopped(
                &key,
                steps,
                format!("it could not be told to go on: {err}"),
                String::new(),
            );
        }
    }
}
