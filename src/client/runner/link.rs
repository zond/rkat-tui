//! The connection: connecting (and starting the daemon), the attach's
//! catch-up, losing and re-making the link, the notifications it carries,
//! the helper mobs it follows and the agent's current session.

use super::commands::others_notice;
use super::switch::{AgentSwitch, replay_to_end};
use super::*;
use crate::client::catchup::Cursor;
use crate::client::launch::Launch;

/// Where the events shown stand: the mark of the last one shown, and the
/// daemon they came from (the cursor names it, see
/// [`super::super::catchup::daemon_id`]: a restarted daemon numbers its
/// events in a new space).
#[derive(Default)]
pub(super) struct Seen {
    pub(super) mark: Option<Mark>,
    pub(super) daemon_id: Option<String>,
}

impl Seen {
    /// The cursor to save or attach with, once anything was shown.
    fn cursor(&self) -> Option<Cursor> {
        self.mark
            .as_ref()
            .map(|mark| mark.cursor(self.daemon_id.as_deref()))
    }
}

impl Runner {
    /// Try the failed connect again, as the first one (a daemon may be
    /// started).
    pub(super) fn retry(&mut self) {
        let tries = match self.conn {
            Conn::Retrying { tries, .. } => tries,
            _ => 0,
        };
        self.show(LinkState::Connecting);
        self.connect(true, tries);
    }

    /// `/daemon start`: connect again after the connect failed for good
    /// (or the daemon was stopped), starting the daemon when this client
    /// may; attached or connecting, there is nothing to do.
    pub(super) fn daemon_start(&mut self) {
        if let Some(link) = self.conn.link() {
            self.notice(
                NoticeLevel::Info,
                format!(
                    "already attached to the daemon at {}",
                    link.endpoint.address
                ),
            );
            return;
        }
        if matches!(self.conn, Conn::Connecting { .. }) {
            self.notice(NoticeLevel::Info, "already connecting to the daemon");
            return;
        }
        self.notice(NoticeLevel::Info, "connecting to the workspace's daemon");
        self.show(LinkState::Connecting);
        self.connect(true, 0);
    }

    /// A connect failed with `reason`: try again after a backoff while
    /// retries are left (none for an agent the daemon no longer has),
    /// else say so for good.
    pub(super) fn connect_failed(
        &mut self,
        tries: u32,
        reason: String,
        log: Option<PathBuf>,
        retry: bool,
    ) {
        let retry_at = (retry && tries < START_RETRIES)
            .then(|| Instant::now() + START_RETRY_FIRST * 2u32.pow(tries));
        self.conn = match retry_at {
            Some(at) => Conn::Retrying {
                at,
                tries: tries + 1,
            },
            None => Conn::Failed,
        };
        if retry_at.is_none() {
            self.notice(
                NoticeLevel::Error,
                format!(
                    "cannot attach to the workspace daemon: {reason}; /daemon start tries again"
                ),
            );
        } else {
            tracing::warn!(%reason, retries = tries + 1, "attach failed, retrying");
        }
        self.show(LinkState::Failed {
            reason,
            log,
            retry_at: retry_at.map(Instant::into_std),
        });
    }

    /// Start connecting in the background: `first` (the first connect, a
    /// retry of it, a `/daemon start`) with start-on-demand, otherwise as a
    /// reconnect with backoff; `tries` connects failed before this one.
    pub(super) fn connect(&mut self, first: bool, tries: u32) {
        let files = self.config.endpoint_files.clone();
        // The agent's saved cursor is read once it is known (at attach).
        let saved = self.seen.cursor();
        let attach = Attach {
            agent: match &self.agent {
                _ if self.switches.agent == AgentSwitch::New => AgentChoice::New,
                Some(name) => AgentChoice::Agent { name: name.clone() },
                None => self.config.agent.clone(),
            },
            cursor: (self.switches.agent == AgentSwitch::None).then(|| self.config.cursor.clone()),
            start_token: self.config.start_token.clone(),
        };
        let plan = ConnectPlan {
            address: self.config.address.clone(),
            files,
            spawn: self.config.spawn.clone(),
            first,
            saved,
            attach,
            ui_tx: self.ui_tx.clone(),
        };
        let task = tokio::spawn(plan.run());
        self.conn = Conn::Connecting { task, tries };
    }

    pub(super) fn connected(
        &mut self,
        joined: Result<Result<Established, ClientError>, tokio::task::JoinError>,
    ) {
        let tries = match self.conn {
            Conn::Connecting { tries, .. } => tries,
            _ => 0,
        };
        let established = match joined {
            Ok(Ok(established)) => established,
            Ok(Err(err)) => {
                let (reason, log) = failure(&err);
                self.connect_failed(tries, reason, log, !gone(&err));
                return;
            }
            Err(err) => {
                tracing::warn!(error = %err, "the connect task failed");
                self.connect_failed(tries, format!("the connect task failed: {err}"), None, true);
                return;
            }
        };
        let Established {
            link,
            mark,
            reset,
            identity,
            usage,
            queued,
        } = established;
        let address = link.endpoint.address;
        let agent = link.connection.agent().to_string();
        let switched_agent = std::mem::take(&mut self.switches.agent) != AgentSwitch::None;
        let seated = link.connection.seated();
        self.agent = Some(agent.clone());
        self.send(Msg::Status(StatusUpdate::Agent(Some(agent.clone()))));
        let daemon_id = super::super::catchup::daemon_id(&link.endpoint.token);
        // A daemon this client has not shown yet (the first attach, or one
        // that restarted): what its start-up had to say.
        let new_daemon = self.seen.daemon_id.as_deref() != Some(daemon_id.as_str());
        self.seen.daemon_id = Some(daemon_id);
        let session = link.session.to_string();
        let fresh = self.seen.mark.is_none();
        // A render from the start replaces what was shown; a resumed
        // stream goes on from the mark the cursor was saved from.
        if reset.is_some()
            || self
                .seen
                .mark
                .as_ref()
                .is_none_or(|current| current.session_id() != mark.session_id())
        {
            self.seen.mark = Some(mark);
        }
        self.send(Msg::Status(StatusUpdate::Session(session.clone())));
        if let Some(identity) = identity {
            self.helpers.followers.set_default_model(&identity.model);
            self.show_model(
                identity.endpoint_name(),
                WireDialect::parse(&identity.provider),
                &identity.model,
            );
        }
        let daemon_build = link.connection.daemon_build().map(str::to_string);
        // The helpers of this conversation: what was shown before a
        // reconnect stays shown.
        if fresh || self.helpers.followers.owner() != Some(&link.session) {
            self.helpers.followers.reset(link.session.clone());
        } else {
            self.helpers.followers.streams_lost();
        }
        self.helpers.orphans.clear();
        self.conn = Conn::Up {
            link,
            leaving: None,
        };
        self.reports.epoch += 1;
        // The render replaces everything shown, so what this attach says
        // comes after it.
        let rendered = reset.is_some();
        if let Some(blocks) = reset {
            self.send(Msg::ResetTranscript(blocks));
        }
        // Shown while the daemon started, and replaced with the render.
        if let Some(offer) = self.config.scope.offer.take()
            && rendered
        {
            self.notice(NoticeLevel::Info, offer);
        }
        self.say_attached(&agent, address, seated, fresh, switched_agent);
        if new_daemon && daemon_build.as_deref() != Some(crate::BUILD) {
            self.notice(
                NoticeLevel::Warn,
                format!(
                    "the daemon runs build {}, this rkat-tui is build {}: /daemon stop and attach again to run this build",
                    daemon_build.as_deref().unwrap_or("unknown"),
                    crate::BUILD
                ),
            );
        }
        self.show(LinkState::Attached {
            address: address.to_string(),
            daemon_build,
        });
        self.seed_usage(usage, queued);
        // The mobs there are now; the daemon pushes the ones to come.
        self.list_mobs();
        // The endpoints it has (fixed for its life: a daemon started
        // again is attached again, and asked again).
        self.list_endpoints();
        self.refresh_tasks();
        if new_daemon {
            self.startup_notices();
        }
        // Every attach: what the agent was denied while nobody was with it.
        self.missed_notices();
        if fresh && !switched_agent {
            self.other_agents();
            self.start_at(&session);
        }
    }

    /// Say what the attach did: switched agents, the first attach (what
    /// the daemon is, which agent), or a reattach.
    fn say_attached(
        &self,
        agent: &str,
        address: std::net::SocketAddr,
        seated: bool,
        fresh: bool,
        switched_agent: bool,
    ) {
        if switched_agent {
            let new = if seated { "a new agent, " } else { "agent " };
            self.notice(
                NoticeLevel::Info,
                format!("switched to {new}{agent}; the agent you left keeps running"),
            );
        } else if fresh {
            self.notice(NoticeLevel::Info, ATTACH_NOTICE);
            self.notice(
                NoticeLevel::Info,
                if seated {
                    format!("working with agent {agent} (seated for this rkat-tui)")
                } else {
                    format!("working with agent {agent}")
                },
            );
        } else {
            self.notice(
                NoticeLevel::Info,
                format!("reattached to the daemon at {address}"),
            );
        }
    }

    /// The gauge and the counters as the attach read them, around the live
    /// notifications `queued` before the usage answer.
    fn seed_usage(&mut self, usage: Option<protocol::Usage>, queued: Vec<Notification>) {
        // The gauge, as a switch seeds it: the daemon's reading of the last
        // model call (the replay since the cursor may hold no turn end).
        if let Some(context) = usage.as_ref().and_then(|usage| usage.context) {
            self.send(Msg::Status(StatusUpdate::Context {
                used: Some(context.tokens),
                approx: context.approx,
            }));
        }
        // What the live stream delivered before the usage answer: its turns
        // are in the totals.
        for note in queued {
            self.on_notification(note);
        }
        // The counters are the session's totals; after the
        // replay and the live events queued before the usage read, whose
        // turns they already hold. Live turn ends after this add to them,
        // and the daemon pushes its later totals by model (`rkat/cost`).
        if let Some(usage) = usage {
            self.send(Msg::Status(StatusUpdate::Tokens {
                input: usage.input_tokens,
                output: usage.output_tokens,
            }));
            self.send(Msg::Status(StatusUpdate::CostTotals(usage.cost)));
        }
    }

    /// The first attach's `-c`, `--resume` or picker.
    fn start_at(&mut self, session: &str) {
        match std::mem::replace(&mut self.config.start, super::super::StartAt::Current) {
            super::super::StartAt::Current => {}
            super::super::StartAt::Pick => self.show_resume_picker(),
            // The daemon bound this client to the agent that owns the
            // conversation (seated again on it when it had quit): a
            // switch is needed only when that agent moved on since.
            super::super::StartAt::Resume(reference) if session.starts_with(reference.trim()) => {}
            super::super::StartAt::Resume(reference) => self.resume_session(reference),
        }
    }

    /// The start-up notice naming the other agents working here
    /// (`rkat/status`), when there are any.
    pub(super) fn other_agents(&self) {
        let Some(mine) = self.connection().map(|c| c.agent().to_string()) else {
            return;
        };
        let new = self.config.agent == AgentChoice::New;
        self.ask_if_attached::<protocol::method::Status>(protocol::Empty {}, move |read| {
            read.ok()
                .and_then(|status| others_notice(&status.agents, &mine, new))
                .map(|text| (NoticeLevel::Info, text))
                .into_iter()
                .collect()
        });
    }

    /// Show what this client's agent was told, or denied in turns no user
    /// started, while no client was attached (`rkat/missed`).
    pub(super) fn missed_notices(&self) {
        self.ask_if_attached::<protocol::method::Missed>(protocol::Empty {}, |read| match read {
            Ok(read) => read
                .notices
                .into_iter()
                .map(|notice| (NoticeLevel::of_warning(notice.warn), notice.text))
                .collect(),
            Err(err) => {
                tracing::debug!(error = %err, "cannot read what the agent was denied unattended");
                Vec::new()
            }
        });
    }

    /// Show the daemon's start-up notices (`rkat/notices`).
    pub(super) fn startup_notices(&self) {
        self.ask_if_attached::<protocol::method::Notices>(protocol::Empty {}, |read| match read {
            Ok(read) => read
                .notices
                .into_iter()
                .map(|notice| (NoticeLevel::of_warning(notice.warn), notice.text))
                .collect(),
            Err(err) => {
                tracing::debug!(error = %err, "cannot read the daemon's start-up notices");
                Vec::new()
            }
        });
    }

    pub(super) fn push_mode(&self, status: ModeStatus) {
        self.send(Msg::Status(StatusUpdate::Mode {
            mode: status.mode,
            paused: status.paused,
            denials: status.denials,
        }));
    }

    /// The connection is gone: re-make it (unless the daemon was told to
    /// stop). A running turn goes on in the daemon; the catch-up shows it.
    pub(super) fn lost(&mut self) {
        let leaving = match std::mem::replace(&mut self.conn, Conn::Idle) {
            Conn::Up { leaving, .. } => leaving,
            _ => None,
        };
        self.save_cursor();
        self.helpers.connection_lost();
        self.switches.pushed = None;
        self.switches.running = false;
        // What is still pending shows again after the reattach.
        for id in self.approvals.clear() {
            self.send(Msg::EscalationResolved(id));
        }
        if leaving == Some(Leaving::Rehome) {
            // The re-home stopped this daemon; it reattaches when done.
            self.conn = Conn::Rehoming;
            return;
        }
        if leaving == Some(Leaving::Stop) {
            self.conn = Conn::Stopped;
            self.show(LinkState::Stopped);
            self.notice(
                NoticeLevel::Info,
                "the daemon has shut down; /quit to leave",
            );
            if self.turn.is_open() {
                self.turn.record(Err(TurnFailure::Interrupted));
                self.finish_turn();
            }
            return;
        }
        self.show(LinkState::Reconnecting);
        self.connect(false, 0);
    }

    /// Drop the link and everything shown from it (a re-home or an agent
    /// switch makes a new one).
    pub(super) fn unlink(&mut self) {
        self.save_cursor();
        self.conn = Conn::Idle;
        self.helpers.connection_lost();
        self.switches.pushed = None;
        for id in self.approvals.clear() {
            self.send(Msg::EscalationResolved(id));
        }
    }

    pub(super) fn on_notification(&mut self, note: Notification) {
        if self.conn.link().is_none() {
            return;
        }
        if let Some(push) = Push::decode(note) {
            self.on_push(push);
        }
    }

    fn on_push(&mut self, push: Push) {
        let Some(link) = self.conn.link() else {
            return;
        };
        match push {
            Push::Decision(notice) => {
                let session = link.session.clone();
                if let Some(change) = self.approvals.notice(&session, *notice) {
                    for msg in change.messages() {
                        self.send(msg);
                    }
                }
            }
            Push::DecisionEnded(ended) => {
                if let Some(change) = self.approvals.decision_ended(&ended) {
                    for msg in change.messages() {
                        self.send(msg);
                    }
                }
            }
            // Another agent's call (its helpers' are its session's).
            Push::Approval(protocol::ApprovalNote::Decision { session_id, .. })
                if session_id != link.session => {}
            Push::Approval(approval) => {
                for msg in super::super::approvals::note_messages(approval) {
                    self.send(msg);
                }
            }
            // Another agent's change.
            Push::FileDiff(diff) if diff.agent != link.connection.agent() => {}
            Push::FileDiff(diff) => self.send(Msg::Diff {
                tool_use_id: diff.tool_use_id,
                path: diff.path,
                unified: diff.unified,
                added: diff.added,
                removed: diff.removed,
            }),
            Push::Triggered(fired)
                if fired.agent == link.connection.agent() && fired.session_id == link.session =>
            {
                self.send(Msg::Triggered {
                    cause: fired.cause,
                    label: fired.label,
                    prompt: fired.prompt,
                    summary: fired.summary,
                });
            }
            Push::Cost(totals) if totals.session_id == link.session => {
                self.send(Msg::Status(StatusUpdate::CostTotals(totals.cost)));
                // The gauge is the daemon's reading of the last model call
                // (after a compaction its estimate).
                if let Some(context) = totals.context {
                    self.send(Msg::Status(StatusUpdate::Context {
                        used: Some(context.tokens),
                        approx: context.approx,
                    }));
                }
            }
            Push::Switched(moved) if moved.agent == link.connection.agent() => {
                if moved.session_id == link.session {
                    self.switches.pushed = None;
                } else if self.switches.running {
                    // Shown once the switch under way ends.
                    self.switches.pushed = Some(moved.session_id);
                } else {
                    self.adopt_switch(moved.session_id, Shown::Others, None);
                }
            }
            // The agent was reloaded after a storage failure: its stream
            // ended with the old registration; open it again. (A send
            // of this client's own that the reload turned back gets no
            // such note: its answer reopens it, `send_after_reload`.)
            Push::Reloaded(reloaded)
                if reloaded.agent == link.connection.agent()
                    && reloaded.session_id == link.session =>
            {
                if self.switches.running {
                    self.switches.reloaded = true;
                } else {
                    let session = link.session.clone();
                    self.rerender(session, Shown::Reloaded);
                }
            }
            Push::Mode(status) => self.push_mode(status),
            Push::Setting(note) => {
                if let Some(notice) = note.notice {
                    self.notice(NoticeLevel::Info, notice);
                }
                self.send(Msg::Setting {
                    key: note.key,
                    value: note.value,
                });
            }
            // Another agent's `show_file`.
            Push::ShowFile(note) if note.agent != link.connection.agent() => {}
            // Any agent's: the UI reads only the one its run's turn names.
            Push::EmptyReply(note) => self.send(Msg::EmptyReply(note)),
            // The daemon repairs a compaction refused for want of a
            // runtime placement (`daemon::placement`): its reseat ends the
            // agent's stream, which is opened again without a word; or
            // the user is told the compaction was not saved.
            Push::CompactionRefused(note)
                if note.agent == link.connection.agent() && note.session_id == link.session =>
            {
                let session = link.session.clone();
                match note.now {
                    protocol::CompactionRefusal::Repairing => self.switches.repairing = true,
                    protocol::CompactionRefusal::Done => {
                        if std::mem::take(&mut self.switches.repairing) {
                            self.rerender(session, Shown::Repaired);
                        }
                    }
                    protocol::CompactionRefusal::NotSaved { over_window } => {
                        if std::mem::take(&mut self.switches.repairing) {
                            self.switches.not_saved = Some(over_window);
                            self.rerender(session, Shown::Repaired);
                        } else {
                            self.send(Msg::CompactionNotSaved { over_window });
                        }
                    }
                }
            }
            Push::ShowFile(note) => self.send(Msg::ShowFile {
                id: note.id,
                display: note.display,
                line: note.line.and_then(|line| usize::try_from(line).ok()),
            }),
            Push::Idle(note)
                if note.agent == link.connection.agent() && note.session_id == link.session =>
            {
                self.idle_reported(note);
            }
            Push::Running(note)
                if note.agent == link.connection.agent() && note.session_id == link.session =>
            {
                self.run_noted(note.run_id);
            }
            // Of every client's messages: this client knows its own.
            Push::GivenBack(change) if change.agent == link.connection.agent() => {
                self.given_back(change);
            }
            Push::AgentNotice(notice) if notice.agent == link.connection.agent() => {
                self.notice(NoticeLevel::of_warning(notice.warn), notice.text);
            }
            Push::McpAuth(note) => self.notice(NoticeLevel::Warn, note.text),
            Push::HelperEnded(ended)
                if ended.agent == link.connection.agent() && ended.session_id == link.session =>
            {
                self.send(Msg::HelperEnded {
                    path: ended.path,
                    ending: ended.ending,
                    how: ended.how,
                    told: ended.told,
                });
            }
            Push::Seated(seated)
                if seated.agent == link.connection.agent() && seated.session_id == link.session =>
            {
                self.seated_helpers(&seated.helpers);
            }
            Push::Triggered(_)
            | Push::Cost(_)
            | Push::Switched(_)
            | Push::Reloaded(_)
            | Push::Idle(_)
            | Push::Running(_)
            | Push::GivenBack(_)
            | Push::AgentNotice(_)
            | Push::HelperEnded(_)
            | Push::Seated(_)
            | Push::CompactionRefused(_) => {}
            Push::Mob(protocol::MobNote {
                mob_id,
                change: protocol::MobChange::Hosts,
            }) => {
                self.helpers.known_mobs.insert(mob_id.to_string());
                self.open_known_mobs();
            }
            Push::Mob(protocol::MobNote {
                mob_id,
                change: protocol::MobChange::Destroyed,
            }) => {
                self.helpers.known_mobs.remove(mob_id.as_str());
            }
            Push::Stream {
                stream,
                event,
                epoch,
            } if stream == link.stream => match serde_json::from_value(event) {
                Ok(envelope) => self.on_event(envelope, epoch.as_deref()),
                Err(err) => tracing::warn!(error = %err, "a stream event this version cannot read"),
            },
            Push::Stream { stream, event, .. } => match serde_json::from_value(event) {
                Ok(attributed) => self.on_mob_event(stream, attributed),
                Err(err) => tracing::debug!(error = %err, "not an attributed event"),
            },
            // The daemon's compaction repair seats the agent again: its
            // stream is opened again when the repair is over.
            Push::StreamEnd(stream) if stream == link.stream && self.switches.repairing => {}
            // The conversation's own stream: the daemon seated the agent
            // again on it (a model switch rebuilt its agent).
            Push::StreamEnd(stream) if stream == link.stream && !self.switches.running => {
                let session = link.session.clone();
                self.rerender(session, Shown::Reseated);
            }
            Push::StreamEnd(stream) => self.helpers.followers.ended(&stream),
        }
    }

    /// An event of a mob's stream: a helper's, or one of a stream whose
    /// open has not answered yet.
    fn on_mob_event(&mut self, stream: String, attributed: meerkat_mob::AttributedEvent) {
        if let Some(by) = self.helpers.followers.helper_of(&stream, &attributed) {
            self.helpers
                .followers
                .convening(&attributed.envelope.payload, Some(&by));
        }
        if self.helpers.followers.owns(&stream) {
            let actions = self.helpers.followers.event(&stream, attributed);
            self.follow(actions);
            // A helper's session or a council may make a mob this agent's.
            self.open_known_mobs();
        } else {
            self.helpers.orphans.hold(stream, attributed);
        }
    }

    /// Carry out what the followers ask.
    pub(super) fn follow(&self, actions: Vec<FollowerAction>) {
        for action in actions {
            match action {
                FollowerAction::Ui(msg) => self.send(msg),
                FollowerAction::Backfill {
                    helper,
                    session,
                    after,
                } => {
                    let Some(connection) = self.connection() else {
                        continue;
                    };
                    let reports = self.reporter();
                    tokio::spawn(async move {
                        let events =
                            bounded(CALL_TIMEOUT, replay_to_end(&connection, &session, after))
                                .await
                                .ok()
                                .map(|(events, _)| events)
                                .unwrap_or_default();
                        reports.send(Report::Backfilled { helper, events });
                    });
                }
                FollowerAction::Snapshot { helper, session } => {
                    let Some(connection) = self.connection() else {
                        continue;
                    };
                    let reports = self.reporter();
                    tokio::spawn(async move {
                        if let Ok((model, provider)) =
                            bounded(CALL_TIMEOUT, remote::identity(&connection, &session)).await
                        {
                            // The name the user knows: a self-hosted
                            // endpoint's alias without its endpoint.
                            let (model, _) = crate::endpoints::from_engine(&model, &provider);
                            reports.send(Report::HelperModel { helper, model });
                        }
                    });
                }
            }
        }
    }

    /// List the daemon's mobs once (an attach, another conversation): the
    /// daemon pushes the ones that host helpers later ([`protocol::MOB`]).
    pub(super) fn list_mobs(&self) {
        let Some(connection) = self.connection() else {
            return;
        };
        let reports = self.reporter();
        tokio::spawn(async move {
            let mobs = bounded(CALL_TIMEOUT, remote::mobs(&connection))
                .await
                .unwrap_or_default();
            reports.send(Report::Mobs(mobs));
        });
    }

    /// Ask the daemon which LLM endpoints it has (`rkat/endpoints`): the
    /// pickers, completion and bare ids follow its answer
    /// ([`Self::daemon_endpoints`]).
    pub(super) fn list_endpoints(&self) {
        let Some(connection) = self.connection() else {
            return;
        };
        let reports = self.reporter();
        tokio::spawn(async move {
            let listed = bounded(
                CALL_TIMEOUT,
                remote::call::<protocol::method::Endpoints>(&connection, &protocol::Empty {}),
            )
            .await
            .map_err(|err| err.to_string());
            reports.send(Report::Endpoints(listed));
        });
    }

    /// The daemon's endpoints: what this client lists from now on, each
    /// its own of the name where it has one (its key lists the models),
    /// else keyless; the UI completes `/model` with their names. An
    /// unanswered read keeps this process's own and says so.
    pub(super) fn daemon_endpoints(&mut self, listed: Result<protocol::EndpointList, String>) {
        let list = match listed {
            Ok(list) => list,
            Err(why) => {
                self.notice(
                    NoticeLevel::Warn,
                    format!(
                        "the daemon's endpoints could not be read ({why}): /model lists this rkat-tui's own; attach again to read them"
                    ),
                );
                self.models.listed = Some(self.config.endpoints.clone());
                self.run_until_listed();
                return;
            }
        };
        let theirs = list
            .endpoints
            .into_iter()
            .filter_map(crate::endpoints::Endpoint::from_daemon)
            .collect();
        let listed = self.config.endpoints.following(theirs);
        self.send(Msg::DaemonEndpoints(listed.names()));
        self.bench.set_endpoints(listed.clone());
        self.models.listed = Some(listed);
        self.run_until_listed();
    }

    /// Run what waited for the daemon's endpoints, in order.
    fn run_until_listed(&mut self) {
        for effect in std::mem::take(&mut self.models.until_listed) {
            self.handle_effect(effect);
        }
    }

    /// The daemon listed the helpers seated for this conversation now
    /// (`paths`, each by its labels): the UI's live helpers are these,
    /// and the followers follow them.
    pub(super) fn seated_helpers(&mut self, paths: &[Vec<String>]) {
        let labels: Vec<String> = paths
            .iter()
            .filter_map(|path| path.last().cloned())
            .collect();
        let actions = self
            .helpers
            .followers
            .seated(labels.iter().map(String::as_str));
        self.send(Msg::SeatedHelpers(labels));
        self.follow(actions);
    }

    /// Open every known mob that is this agent's and not open yet.
    pub(super) fn open_known_mobs(&mut self) {
        let mobs: Vec<String> = self
            .helpers
            .known_mobs
            .iter()
            .filter(|mob| self.helpers.followers.should_open(mob))
            .cloned()
            .collect();
        for mob in mobs {
            self.open_mob(mob);
        }
    }

    /// The daemon moved the agent to another conversation while a switch
    /// of this client's ran: show it now, unless the switch ended there.
    pub(super) fn follow_pushed_session(&mut self) {
        let Some(session) = self.switches.pushed.take() else {
            return;
        };
        if self.conn.link().is_some_and(|link| link.session != session) {
            self.adopt_switch(session, Shown::Others, None);
        }
    }

    /// Open `mob`'s mob-wide stream and read its members' sessions.
    pub(super) fn open_mob(&self, mob: String) {
        let Some(connection) = self.connection() else {
            return;
        };
        let reports = self.reporter();
        // The workspace's mob seats every agent's helpers: the daemon says
        // which are this conversation's.
        let owner = (mob == crate::daemon::MOB_ID)
            .then(|| self.conn.link().map(|link| link.session.clone()))
            .flatten();
        tokio::spawn(async move {
            let opened = bounded(CALL_TIMEOUT, async {
                let stream = remote::open_mob_stream(&connection, &mob).await?;
                let seated = match &owner {
                    Some(owner) => Some(remote::seated_helpers(&connection, owner).await?),
                    None => None,
                };
                let mut members = Vec::new();
                for label in remote::members(&connection, &mob).await.unwrap_or_default() {
                    let session = remote::member_session(&connection, &mob, &label).await.ok();
                    members.push((label, session));
                }
                Ok::<_, ClientError>(super::OpenedMob {
                    stream,
                    members,
                    seated,
                })
            })
            .await
            .map_err(|err| err.to_string());
            reports.send(Report::MobOpened { mob, opened });
        });
    }

    pub(super) fn save_cursor(&self) {
        if let Some(agent) = &self.agent
            && self
                .seen
                .mark
                .as_ref()
                .is_some_and(|mark| mark.sequence() > 0)
            && let Some(cursor) = self.seen.cursor()
        {
            self.config.cursor.for_agent(agent).save(&cursor);
        }
    }
}

/// The endpoint the first connect attaches to: a live one, or (auto mode)
/// the one a started daemon writes.
pub(super) async fn first_endpoint(
    files: &[PathBuf],
    spawn: Option<&SpawnPlan>,
    start_token: Option<&str>,
    ui_tx: &mpsc::UnboundedSender<Msg>,
) -> Result<Endpoint, ClientError> {
    let mode = if spawn.is_some() {
        AttachMode::Auto
    } else {
        AttachMode::Existing
    };
    let decision = launch::decide(launch::probe_any(files).await, mode);
    match (decision, spawn) {
        (Decision::Attach(endpoint), plan) => {
            // A daemon that runs already keeps its own command line: this
            // run's settings never reach it.
            if let Some(text) = plan.and_then(|plan| launch::unapplied_warning(&plan.argv)) {
                let _ = ui_tx.send(Msg::Notice {
                    level: NoticeLevel::Warn,
                    text,
                });
            }
            Ok(endpoint)
        }
        (Decision::Start, Some(plan)) => {
            let _ = ui_tx.send(Msg::Status(StatusUpdate::Connection(LinkState::Starting)));
            let mut warn = warn_notice(ui_tx);
            let mut started = launch::start(plan, files, start_token, Launch::Detached, &mut warn)?;
            let _ = ui_tx.send(Msg::Notice {
                level: NoticeLevel::Info,
                text: format!(
                    "started rkat-tui-mob (pid {}{}; output in {})",
                    started.pid,
                    started.scope_words(),
                    plan.log.display()
                ),
            });
            launch::wait(
                &mut started,
                plan,
                files,
                start_token,
                Launch::Detached,
                launch::START_TIMEOUT,
                &mut warn,
            )
            .await
        }
        (Decision::Start | Decision::Refuse, _) => Err(ClientError::NoDaemon {
            file: files.first().cloned().unwrap_or_default(),
        }),
    }
}

/// Start the daemon again after it died (its endpoint file is stale) and
/// wait for its endpoint.
pub(super) async fn restart(
    files: &[PathBuf],
    plan: &SpawnPlan,
    ui_tx: &mpsc::UnboundedSender<Msg>,
) -> Result<Endpoint, ClientError> {
    let _ = ui_tx.send(Msg::Status(StatusUpdate::Connection(LinkState::Starting)));
    // No start token: a daemon that died lost what it knew about its
    // clients, so the restarted one has no owner and `/quit` asks.
    let mut warn = warn_notice(ui_tx);
    let mut started = launch::start(plan, files, None, Launch::Detached, &mut warn)?;
    let _ = ui_tx.send(Msg::Notice {
        level: NoticeLevel::Warn,
        text: format!(
            "the daemon died (its endpoint file is stale); restarted rkat-tui-mob (pid {}{}; output in {})",
            started.pid,
            started.scope_words(),
            plan.log.display()
        ),
    });
    launch::wait(
        &mut started,
        plan,
        files,
        None,
        Launch::Detached,
        launch::START_TIMEOUT,
        &mut warn,
    )
    .await
}

/// What a start has to warn of, as a warning in the transcript.
fn warn_notice(ui_tx: &mpsc::UnboundedSender<Msg>) -> impl FnMut(String) + Send + '_ {
    move |text| {
        let _ = ui_tx.send(Msg::Notice {
            level: NoticeLevel::Warn,
            text,
        });
    }
}

/// How a connect attaches: the agent it asks for, where the agent's
/// saved cursor is (`None`: render its conversation from the start), and
/// the start token it presents.
#[derive(Debug, Clone)]
pub(super) struct Attach {
    agent: AgentChoice,
    cursor: Option<CursorFile>,
    start_token: Option<String>,
}

/// One connect: where, and whether it is the first (which may start the
/// daemon and is not retried here: the runner's own retries back off and
/// say so).
pub(super) struct ConnectPlan {
    /// The daemon's address when reached by address (`--attach=HOST:PORT`).
    address: Option<Endpoint>,
    /// The endpoint files of the workspace's daemon, otherwise.
    files: Vec<PathBuf>,
    /// How to start the daemon (auto mode).
    spawn: Option<SpawnPlan>,
    first: bool,
    saved: Option<Cursor>,
    attach: Attach,
    ui_tx: mpsc::UnboundedSender<Msg>,
}

impl ConnectPlan {
    /// Attach, trying again with backoff after a failure that may pass (a
    /// reconnect); the first connect and a refusal that will not pass
    /// ([`gone`]) end at their first failure.
    async fn run(self) -> Result<Established, ClientError> {
        let mut wait = BACKOFF_FIRST;
        let mut restarted: Option<Instant> = None;
        loop {
            match self.attempt(&mut restarted).await {
                Ok(established) => return Ok(established),
                Err(err) if self.first || gone(&err) => return Err(err),
                Err(err) => tracing::debug!(error = %err, "reconnect failed"),
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(BACKOFF_MAX);
        }
    }

    /// One try: the address again; the first connect's endpoint (started
    /// when none is live, in auto mode); or a live endpoint, else (auto
    /// mode) the daemon started again when it died and left its endpoint
    /// file, at most every [`RESTART_EVERY`]. A daemon that shut down
    /// removed its file and is waited for.
    async fn attempt(&self, restarted: &mut Option<Instant>) -> Result<Established, ClientError> {
        let saved = self.saved.as_ref();
        if let Some(endpoint) = &self.address {
            return establish(endpoint.clone(), saved, &self.attach).await;
        }
        if self.first {
            let endpoint = first_endpoint(
                &self.files,
                self.spawn.as_ref(),
                self.attach.start_token.as_deref(),
                &self.ui_tx,
            )
            .await?;
            return establish(endpoint, saved, &self.attach).await;
        }
        let none = || ClientError::NoDaemon {
            file: self.files.first().cloned().unwrap_or_default(),
        };
        match launch::probe_any(&self.files).await {
            launch::Liveness::Live(endpoint) => establish(endpoint, saved, &self.attach).await,
            launch::Liveness::Stale(_)
                if restarted.is_none_or(|at| at.elapsed() >= RESTART_EVERY) =>
            {
                let Some(plan) = &self.spawn else {
                    return Err(none());
                };
                *restarted = Some(Instant::now());
                match restart(&self.files, plan, &self.ui_tx).await {
                    Ok(endpoint) => establish(endpoint, saved, &self.attach).await,
                    Err(err) => {
                        let _ = self.ui_tx.send(Msg::Notice {
                            level: NoticeLevel::Error,
                            text: format!("the daemon could not be restarted: {err}"),
                        });
                        Err(none())
                    }
                }
            }
            launch::Liveness::Stale(_) | launch::Liveness::Absent => Err(none()),
        }
    }
}

/// What the status bar says of a failed connect: the reason and the
/// daemon's log, when there is one to read.
pub(super) fn failure(err: &ClientError) -> (String, Option<PathBuf>) {
    match err {
        ClientError::DaemonExited { status, said, log } => {
            let said = said
                .as_deref()
                .and_then(|said| said.lines().last())
                .map_or_else(String::new, |line| format!(": {line}"));
            (format!("daemon exited ({status}){said}"), Some(log.clone()))
        }
        ClientError::NeverCameUp { waited, log } => (
            format!("daemon did not come up within {}s", waited.as_secs()),
            Some(log.clone()),
        ),
        ClientError::NoDaemon { .. } => ("no daemon answers".to_string(), None),
        other => (other.to_string(), None),
    }
}

/// Whether a failed attach will fail again: the daemon refused to bind
/// this client to its agent (it is no longer live).
pub(super) fn gone(err: &ClientError) -> bool {
    matches!(err, ClientError::Refused { code, .. } if *code == protocol::NO_AGENT)
}

/// Attach (bound to the agent `attach` asks for), find the agent's
/// session and open its stream: resumed from `saved` or the agent's saved
/// cursor when it names this daemon's stream of the session (the events
/// since come on the stream), else live after rendering the conversation
/// from its start.
pub(super) async fn establish(
    endpoint: Endpoint,
    saved: Option<&Cursor>,
    attach: &Attach,
) -> Result<Established, ClientError> {
    let (connection, mut notifications) = Connection::attach_to(
        &endpoint,
        ATTACH_TIMEOUT,
        attach.start_token.as_deref(),
        false,
        Some(attach.agent.clone()),
    )
    .await?;
    // An agent seated for this client (a new one, or one seated again on
    // its conversation) has a new event stream: its conversation is
    // rendered from the start, whatever an earlier client saved.
    let from_file = match saved {
        _ if connection.seated() => None,
        Some(_) => None,
        None => attach
            .cursor
            .as_ref()
            .and_then(|cursor| cursor.for_agent(connection.agent()).load()),
    };
    let saved = if connection.seated() {
        None
    } else {
        saved.or(from_file.as_ref())
    };
    tokio::time::timeout(CALL_TIMEOUT, async {
        connection
            .call(protocol::engine::INITIALIZE, serde_json::json!({}))
            .await?;
        let session = connection
            .session()
            .cloned()
            .ok_or(ClientError::NoSession)?;
        let id = session.to_string();
        let resume = saved.and_then(|cursor| {
            cursor.resumable(&id, &super::super::catchup::daemon_id(&endpoint.token))
        });
        let (stream, mark, reset) = match resume {
            Some((epoch, seq)) => {
                let stream = remote::open_stream(&connection, Some((&epoch, seq))).await?;
                (stream, Mark::resume(&id, saved), None)
            }
            None => {
                // Live first, so nothing falls between the stream and the
                // render; the mark drops what both deliver. The snapshot's
                // cursor is where the render ends.
                let stream = remote::open_stream(&connection, None).await?;
                let latest = remote::snapshot(&connection, &session).await?.latest;
                let messages = remote::transcript(&connection, &session).await?;
                (
                    stream,
                    Mark::rendered(&id, latest),
                    Some(crate::ui::transcript::blocks_from_messages(&messages)),
                )
            }
        };
        let identity = match remote::identity(&connection, &session).await {
            Ok((model, provider)) => {
                let endpoint = remote::session_endpoint(&connection, &session)
                    .await
                    .ok()
                    .flatten();
                Some(SessionModel {
                    model,
                    provider,
                    endpoint,
                })
            }
            Err(_) => None,
        };
        let usage = remote::usage(&connection, &session).await.ok();
        // Every notification read before the usage answer: a turn that
        // ended before the usage read is in the totals; its live end must
        // not be added on top.
        let mut queued = Vec::new();
        while let Ok(note) = notifications.try_recv() {
            queued.push(note);
        }
        Ok(Established {
            link: Link {
                connection: Arc::new(connection),
                notifications,
                stream,
                session,
                endpoint,
            },
            mark,
            reset,
            identity,
            usage,
            queued,
        })
    })
    .await
    .map_err(|_| ClientError::Timeout("reading the agent's state"))?
}
