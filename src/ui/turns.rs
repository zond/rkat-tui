//! Turns and the messages typed during them: submitting, steering,
//! holding, recalling, the turn's end and what goes next, and the context
//! gauge.

use std::time::Instant;

use super::{
    App, Block, BlockId, COMPACT_REQUESTED, COMPACT_RUNNING, Command, CompactFailure, Effect,
    NoticeLevel, Pending, PendingId, PendingState, SteerFailure, TurnFailure, TurnSummary,
    commands, quote_short,
};

impl App {
    pub fn is_running(&self) -> bool {
        self.turn.is_running()
    }

    /// Whether a message the UI holds can be recalled without the runner.
    pub fn has_recallable(&self) -> bool {
        self.pending.newest_recallable().is_some()
    }

    /// Whether ↑ on an empty editor takes queued messages back: one the UI
    /// holds, one the runtime holds and the agent has not read (recalled
    /// through the runner), or a recall already on its way.
    pub fn can_take_back(&self) -> bool {
        self.has_recallable() || self.delivery.recalling() || self.has_admitted_recallable()
    }

    pub(super) fn submit(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        if self.input.text().trim().is_empty() {
            // Enter on an empty input with comments attached sends them
            // alone ([`super::comments`]).
            if !self.comments().is_empty() {
                let message = self.with_comments(String::new());
                self.send_prompt(message, now, fx);
            }
            return;
        }
        let raw = self.input.take();
        self.submitted.push(raw.clone());
        self.submit_line(raw, now, fx);
    }

    /// One sent line: a command, a skill call, a `!` command, a `#` note
    /// or a message. While a skill call is looked up it waits.
    pub(super) fn submit_line(&mut self, raw: String, now: Instant, fx: &mut Vec<Effect>) {
        if self.waits_for_skill_call(&raw) {
            return;
        }
        match commands::parse(&raw) {
            Some(Ok(cmd)) => self.run_command(cmd, now, fx),
            Some(Err(commands::CommandError::Unknown(name))) => {
                let args = commands::arguments(&raw).to_string();
                self.call_skill(name, args, fx);
            }
            Some(Err(err)) => {
                self.transcript
                    .push_notice(NoticeLevel::Warn, err.to_string());
            }
            None => {
                if let Some(command) = commands::parse_shell(&raw) {
                    let command = command.to_string();
                    self.shell_input(command, raw, now, fx);
                    return;
                }
                if let Some(text) = commands::parse_remember(&raw) {
                    self.run_command(Command::Remember(text), now, fx);
                    return;
                }
                let prompt = match raw.trim_start().strip_prefix("//") {
                    Some(rest) => format!("/{rest}"),
                    None => commands::unescape_hash(&raw)
                        .or_else(|| commands::unescape_bang(&raw))
                        .unwrap_or(raw),
                };
                // A message, and only a message, takes the comments on
                // selected text that wait ([`super::comments`]).
                let prompt = self.with_comments(prompt);
                self.send_prompt(prompt, now, fx);
            }
        }
    }

    /// A message as typed messages go: after a command held for the
    /// turn's end, steered into a running turn, held while a `!` command
    /// or a compaction's run goes, else a turn of its own.
    pub(super) fn send_prompt(&mut self, prompt: String, now: Instant, fx: &mut Vec<Effect>) {
        if self.has_held_command() {
            // A command waits for the turn's end: the message goes
            // after it.
            self.hold(prompt);
        } else if self.turn.is_running() {
            self.enqueue(prompt, fx);
        } else if self.shell_busy() || self.compaction.run_going() {
            self.hold(prompt);
        } else {
            self.start_turn(prompt, now, fx);
        }
    }

    /// [`Msg::Mentions`](crate::ui::Msg::Mentions): a dim `+ N file(s)` line naming what a prompt's
    /// `@` mentions attached as the runner sent it, and a warning per
    /// sealed path it mentioned, which was never read.
    pub(super) fn note_mentions(&mut self, attached: &[String], sealed: &[String]) {
        if !attached.is_empty() {
            let plural = crate::text::plural(attached.len());
            self.transcript.push_notice(
                NoticeLevel::Info,
                format!(
                    "+ {} file{plural} ({})",
                    attached.len(),
                    attached.join(", ")
                ),
            );
        }
        for path in sealed {
            self.transcript.push_notice(
                NoticeLevel::Warn,
                format!("@{path} is sealed: not attached"),
            );
        }
    }

    /// Start a turn with user content, shown as a user block.
    pub(super) fn start_turn(&mut self, prompt: String, now: Instant, fx: &mut Vec<Effect>) {
        self.begin_turn(prompt, true, now, fx);
    }

    pub(super) fn begin_turn(
        &mut self,
        prompt: String,
        user_block: bool,
        now: Instant,
        fx: &mut Vec<Effect>,
    ) {
        self.run_first_block = self.transcript.next_id();
        self.failures = super::failures::RunFailures::start(None, false);
        if user_block {
            self.transcript.push(Block::User {
                text: prompt.clone(),
            });
        }
        self.turn.start();
        self.status.running_since = Some(now);
        self.status.heard_at = Some(now);
        self.scroll.bottom();
        fx.push(Effect::StartTurn(prompt));
    }

    /// [`Msg::RemoteTurn`](crate::ui::Msg::RemoteTurn): a turn the daemon runs without this UI having
    /// started it; the UI is busy until its [`Msg::TurnFinished`](crate::ui::Msg::TurnFinished).
    /// While a turn runs it is another client's steer that joined it as a
    /// follow-up run: its text is shown.
    pub(super) fn remote_turn(&mut self, prompt: Option<String>, now: Instant) {
        // A detached job's outcome (a fork's report) starts a run of its
        // own: shown compact, not as the raw notice.
        let (prompt, outcome) = match prompt
            .as_deref()
            .and_then(crate::ui::transcript::outcome::JobOutcome::from_text)
        {
            Some(outcome) => (None, Some(outcome)),
            None => (prompt, None),
        };
        // Output that arrives, not the user's own move: a view scrolled up
        // stays where it is (`ScrollState`).
        if let Some(outcome) = &outcome {
            self.transcript.push_outcome(outcome);
        }
        let Some(super::turn_state::Joined { woken_by }) = self.turn.join() else {
            if let Some(text) = prompt {
                // A follow-up run of the turn: a helper's ending note is
                // its folded line, shown once with its announcement.
                self.transcript.remote_input(text);
            }
            return;
        };
        self.run_first_block = self.transcript.next_id();
        self.failures = super::failures::RunFailures::start(woken_by, true);
        if let Some(text) = prompt {
            // A run the daemon announced before it started is shown
            // labelled already; a helper's ending note is its folded line.
            self.transcript.remote_input(text);
        }
        self.status.running_since = Some(now);
        self.status.heard_at = Some(now);
    }

    /// Hold a message until the running `!` commands end.
    pub(super) fn hold(&mut self, text: String) {
        self.pending
            .add(&mut self.transcript, text, PendingState::Deferred);
        self.scroll.bottom();
    }

    /// Enter while a turn runs: queue the message and steer it into the turn.
    pub(super) fn enqueue(&mut self, text: String, fx: &mut Vec<Effect>) {
        let id = self
            .pending
            .add(&mut self.transcript, text.clone(), PendingState::Queued);
        self.scroll.bottom();
        fx.push(Effect::Steer { id, text });
    }

    /// `/compact now` answered: report the request (or why it failed).
    pub(super) fn compact_requested(
        &mut self,
        result: Result<(), CompactFailure>,
        now: Instant,
        fx: &mut Vec<Effect>,
    ) {
        // Session commands keep waiting while the compaction's run goes.
        self.compaction.answered();
        match result {
            Ok(()) if self.compaction.run_going() => {
                self.transcript
                    .push_notice(NoticeLevel::Info, COMPACT_RUNNING);
            }
            Ok(()) => {
                self.transcript
                    .push_notice(NoticeLevel::Info, COMPACT_REQUESTED);
            }
            Err(err) => {
                self.transcript
                    .push_notice(NoticeLevel::Error, format!("/compact failed: {err}"));
            }
        }
        // Commands held behind the request go once nothing runs.
        if !self.compaction.busy() && !self.turn.is_running() {
            self.run_held(now, fx);
        }
    }

    /// [`Msg::CompactionRun`](crate::ui::Msg::CompactionRun): the run that lets the idle agent
    /// compact began or ended; at its end what the user sent meanwhile goes.
    pub(super) fn compaction_run(&mut self, running: bool, now: Instant, fx: &mut Vec<Effect>) {
        self.compaction.run(running);
        if running {
            return;
        }
        self.status.compacting_since = None;
        // The agent went on with a run of its own (a helper's note queued
        // behind the compaction): what was held for the compaction is
        // steered into it, as a message typed now would be.
        if self.turn.is_running() && !self.has_held_command() && !self.shell_busy() {
            self.steer_held(fx);
            return;
        }
        if self.agent_busy() {
            return;
        }
        if self.has_held_command() && !self.delivery.has_next() {
            self.run_held(now, fx);
            return;
        }
        let held = self
            .pending
            .take_where(|p| p.state == PendingState::Deferred);
        if !held.is_empty() || self.delivery.has_next() {
            self.next_after_turn(held, false, true, now, fx);
        }
    }

    /// Steer every message the UI holds into the running turn, oldest
    /// first, each on its placeholder (queued, then delivering).
    pub(super) fn steer_held(&mut self, fx: &mut Vec<Effect>) {
        let held: Vec<(PendingId, String)> = self
            .pending
            .items()
            .iter()
            .filter(|p| p.state == PendingState::Deferred)
            .map(|p| (p.id, p.text.clone()))
            .collect();
        for (id, text) in held {
            self.pending
                .set_state(&mut self.transcript, id, PendingState::Queued);
            fx.push(Effect::Steer { id, text });
        }
    }

    /// Remove transcript blocks and forget the ones the app held (every
    /// other id stays valid).
    pub(super) fn drop_blocks(&mut self, blocks: impl IntoIterator<Item = BlockId>) {
        for block in blocks {
            if self.transcript.remove_block(block).is_some() {
                if self.panel_selected == Some(block) {
                    self.panel_selected = None;
                }
                if self
                    .helper_view
                    .as_ref()
                    .is_some_and(|view| view.header == block)
                {
                    self.helper_view = None;
                }
                if self.sidebar.helper == Some(block) {
                    self.sidebar.helper = None;
                }
            }
        }
    }

    /// Take pending items out of the queue and the transcript, returning their
    /// texts oldest first.
    pub(super) fn withdraw(&mut self, ids: &[PendingId]) -> Vec<String> {
        let taken = self.pending.take_where(|p| ids.contains(&p.id));
        for item in &taken {
            self.deferred.remove(&item.id);
        }
        self.drop_blocks(taken.iter().map(|p| p.block));
        taken.into_iter().map(|p| p.text).collect()
    }

    /// Put recalled texts (oldest first) before the editor contents.
    pub(super) fn prepend_to_editor(&mut self, texts: Vec<String>) {
        if texts.is_empty() {
            return;
        }
        // A skill call comes back as typed: sent again, it is looked up
        // again.
        let texts: Vec<String> = texts
            .into_iter()
            .map(|text| crate::bootstrap::skills::call::typed(&text).unwrap_or(text))
            .collect();
        let mut text = texts.join("\n");
        let current = self.input.text();
        if !text.is_empty() && !current.is_empty() {
            text.push('\n');
        }
        text.push_str(&current);
        self.input.clear();
        self.input.set_text(&text);
    }

    pub(super) fn steer_ack(
        &mut self,
        id: PendingId,
        result: Result<(), SteerFailure>,
        now: Instant,
        fx: &mut Vec<Effect>,
    ) {
        let Some(text) = self.pending.get(id).map(|p| p.text.clone()) else {
            return;
        };
        match result {
            Ok(()) => {
                self.pending
                    .set_state(&mut self.transcript, id, PendingState::Admitted);
            }
            // The turn ended before the message reached the runtime: hold it
            // for the turn's end (the runner's `TurnFinished` follows: it
            // refuses a steer only with no turn open and none on its way,
            // a held prompt's steers wait behind it there).
            Err(SteerFailure::NotRunning) if self.turn_or_shell() => {
                self.pending
                    .set_state(&mut self.transcript, id, PendingState::Deferred);
            }
            // Its end came first, as it does when the steer missed the
            // runner's turn: sent now as a prompt, which goes in at the
            // agent's next model request (a run that began meanwhile, a
            // helper's message say, takes it at its next step).
            Err(SteerFailure::NotRunning) => {
                self.pending.send_now(&mut self.transcript, id);
                self.begin_turn(text, false, now, fx);
            }
            Err(cause @ SteerFailure::Rejected(_)) => {
                let texts = self.withdraw(&[id]);
                self.prepend_to_editor(texts);
                self.transcript.push_notice(
                    NoticeLevel::Warn,
                    format!(
                        "couldn't send {}: {cause}; it is back in the editor",
                        quote_short(&text)
                    ),
                );
            }
            // Not back in the editor: sent again it could reach the agent
            // twice. The notice keeps its words.
            Err(SteerFailure::Unknown(why)) => {
                self.withdraw(&[id]);
                self.transcript.push_notice(
                    NoticeLevel::Warn,
                    format!(
                        "{} may have reached the agent: the daemon did not confirm it ({why}); check the transcript before sending it again",
                        quote_short(&text)
                    ),
                );
            }
        }
    }

    /// Messages handed to the runner (admitted, or not acknowledged yet)
    /// that no recall has found with the agent.
    pub(super) fn has_admitted_recallable(&self) -> bool {
        self.pending.items().iter().any(|p| {
            matches!(p.state, PendingState::Queued | PendingState::Admitted)
                && !self.delivery.reached(p.id)
        })
    }

    /// [`Msg::Recalled`](crate::ui::Msg::Recalled): the recalled messages and every held one go back
    /// to the editor (oldest first, before the draft); the admitted ones
    /// left already reached the agent.
    pub(super) fn recalled(&mut self, recalled: &[PendingId], errors: &[String]) {
        let back: Vec<PendingId> = self
            .pending
            .items()
            .iter()
            .filter(|p| recalled.contains(&p.id) || p.state.recallable())
            .map(|p| p.id)
            .collect();
        let texts = self.withdraw(&back);
        let returned = texts.len();
        self.prepend_to_editor(texts);
        let left: Vec<PendingId> = self
            .pending
            .items()
            .iter()
            .filter(|p| matches!(p.state, PendingState::Queued | PendingState::Admitted))
            .map(|p| p.id)
            .collect();
        let reached = left.len();
        self.delivery.recalled(left);
        let running = self.turn.is_running();
        if !errors.is_empty() {
            self.transcript.push_notice(
                NoticeLevel::Warn,
                format!("could not recall: {}", errors.join("; ")),
            );
        }
        let plural = crate::text::plural::<usize>;
        let text = match (returned, reached) {
            (0, 0) => return,
            (0, _) if running => {
                "your messages already reached the agent; Esc interrupts".to_string()
            }
            (0, _) => return,
            (n, 0) => format!("{n} message{} returned to the editor", plural(n)),
            (n, m) if running => format!(
                "{n} message{} returned to the editor; {m} already reached the agent (Esc interrupts)",
                plural(n)
            ),
            (n, _) => format!("{n} message{} returned to the editor", plural(n)),
        };
        self.transcript.push_notice(NoticeLevel::Info, text);
        self.scroll.bottom();
    }

    /// [`Msg::NotDelivered`](crate::ui::Msg::NotDelivered): the runtime
    /// ended the message `id` without writing it into a run; it returns to
    /// the editor (before the draft), as a recalled one does, with one
    /// notice saying so and why.
    pub(super) fn not_delivered(&mut self, id: PendingId, why: Option<&str>) {
        let Some(text) = self.pending.get(id).map(|p| p.text.clone()) else {
            return;
        };
        self.delivery.forget(&[id]);
        let texts = self.withdraw(&[id]);
        self.prepend_to_editor(texts);
        let why = why.map(|why| format!(" ({why})")).unwrap_or_default();
        self.transcript.push_notice(
            NoticeLevel::Warn,
            format!(
                "the agent did not take {}{why}; it is back in the editor",
                quote_short(&text)
            ),
        );
        self.scroll.bottom();
    }

    /// [`Msg::Unkept`](crate::ui::Msg::Unkept): a message shown delivered
    /// whose request the daemon's stop cut off returns to the editor
    /// (before the draft), with one notice saying so and why.
    pub(super) fn unkept(&mut self, text: String, why: &str) {
        let quoted = quote_short(&text);
        self.prepend_to_editor(vec![text]);
        self.transcript.push_notice(
            NoticeLevel::Warn,
            format!("the agent did not keep {quoted} ({why}); it is back in the editor"),
        );
        self.scroll.bottom();
    }

    /// [`Msg::Returned`](crate::ui::Msg::Returned): the interrupt took
    /// these messages back. During the turn they leave the queue and wait
    /// for its end, which puts them in the editor with the others and
    /// counts them in its one line; after it they go to the editor at once
    /// with a line of their own.
    pub(super) fn returned(&mut self, ids: &[PendingId]) {
        let mut taken: Vec<(PendingId, String)> = Vec::new();
        for id in ids {
            if let Some(text) = self.pending.get(*id).map(|p| p.text.clone()) {
                self.withdraw(&[*id]);
                taken.push((*id, text));
            }
        }
        self.delivery.forget(ids);
        if taken.is_empty() {
            return;
        }
        let Some(mut taken) = self.turn.take_back(taken) else {
            return;
        };
        taken.sort_by_key(|(id, _)| *id);
        let count = taken.len();
        self.prepend_to_editor(taken.into_iter().map(|(_, text)| text).collect());
        if let Some(text) = back_text(count) {
            self.transcript.push_notice(NoticeLevel::Info, text);
        }
        self.scroll.bottom();
    }

    /// ↑ on an empty editor with queued messages: while the runtime holds
    /// messages no recall has found with the agent (during a turn, or
    /// after one that ended before the agent read them), ask the runner to
    /// take them back (the answer also brings back the held ones, so the
    /// editor keeps their order); otherwise pull back the newest held one.
    /// While a recall is on its way, wait for it.
    pub(super) fn take_back_queued(&mut self, fx: &mut Vec<Effect>) {
        if self.delivery.recalling() {
            return;
        }
        if self.has_admitted_recallable() {
            self.delivery.ask_recall();
            fx.push(Effect::RecallQueued);
        } else {
            self.recall_newest();
        }
    }

    /// ↑ on an empty editor with held messages: pull back the newest one.
    pub(super) fn recall_newest(&mut self) {
        let Some(id) = self.pending.newest_recallable().map(|p| p.id) else {
            return;
        };
        let texts = self.withdraw(&[id]);
        self.prepend_to_editor(texts);
    }

    pub(super) fn turn_finished(
        &mut self,
        result: Result<TurnSummary, TurnFailure>,
        now: Instant,
        fx: &mut Vec<Effect>,
    ) {
        let run = self.turn.finish();
        self.delivery.turn_ended();
        self.status.running_since = None;
        self.status.model_since = None;
        self.status.classifying = false;
        self.status.classifying_since = None;
        self.status.open_tools.clear();
        // An unconfirmed interrupt goes on as an interrupted turn does (the
        // queue goes next; it waits behind a run that is still going).
        let interrupted = matches!(
            &result,
            Err(TurnFailure::Interrupted | TurnFailure::Unconfirmed)
        );
        let succeeded = result.is_ok();
        // The turn's answer: in plan mode, the plan under review.
        let plan = result.as_ref().ok().map(|summary| summary.text.clone());
        // An interrupt returns every message the agent did not read to the
        // editor, in the order typed: the ones it took back from the agent
        // and the ones the UI still held; nothing typed during the
        // interrupted turn starts a run by itself. After Ctrl-X Ctrl-S
        // (the run's `push`) they are sent instead, as the next run, before
        // the editor's text it took (the delivery's next), as the user
        // asked.
        let mut unsent = self.pending.take_unsent();
        let super::turn_state::Run {
            streamed_text,
            returned,
            push,
        } = run;
        let typed = self.delivery.has_next();
        let mut back = 0;
        let mut pushed = 0;
        if interrupted && !push {
            self.drop_blocks(unsent.iter().map(|p| p.block));
            let mut texts: Vec<(PendingId, String)> = returned;
            texts.extend(unsent.drain(..).map(|p| (p.id, p.text)));
            texts.sort_by_key(|(id, _)| *id);
            back = texts.len();
            self.prepend_to_editor(texts.into_iter().map(|(_, text)| text).collect());
        } else if !returned.is_empty() {
            // Sent now after Ctrl-X Ctrl-S, before the editor's text it
            // took; else (the run ended on its own as the interrupt came)
            // back in the editor.
            let mut returned = returned;
            returned.sort_by_key(|(id, _)| *id);
            let texts: Vec<String> = returned.into_iter().map(|(_, text)| text).collect();
            if push {
                pushed = texts.len();
                self.delivery.send_before(texts.join("\n\n"));
            } else {
                back = texts.len();
                self.prepend_to_editor(texts);
            }
        }
        let sending = (push && (pushed > 0 || typed)).then(|| sending_line(pushed, typed));
        match result {
            Ok(summary) => {
                if !streamed_text && !summary.text.is_empty() {
                    self.transcript.push(Block::Assistant { md: summary.text });
                }
            }
            // Said once: the run's end said it already ([`super::failures`]).
            Err(TurnFailure::Failed(_)) if self.failures.said => {}
            Err(err @ TurnFailure::Failed(_)) => {
                self.transcript
                    .push_notice(NoticeLevel::Error, format!("turn failed: {err}"));
            }
            Err(TurnFailure::Interrupted) => {
                let line = match &sending {
                    Some(sending) => format!("interrupted; {sending}"),
                    None => interrupted_line(back),
                };
                self.transcript.push_notice(NoticeLevel::Warn, line);
            }
            Err(TurnFailure::Unconfirmed) => {
                self.transcript.push_notice(
                    NoticeLevel::Warn,
                    format!(
                        "the daemon did not confirm the interrupt, not even after a hard cancel: the run may still be going and shows here again when it reports; what you send next waits behind it{}",
                        back_text(back)
                            .or_else(|| sending.clone())
                            .map(|text| format!("; {text}"))
                            .unwrap_or_default()
                    ),
                );
            }
        }
        if !interrupted && let Some(sending) = &sending {
            self.transcript.push_notice(
                NoticeLevel::Info,
                format!("the run had ended as you interrupted it; {sending}"),
            );
        }
        if !interrupted && let Some(text) = back_text(back) {
            self.transcript.push_notice(
                NoticeLevel::Info,
                format!("{text} (the run had ended as you interrupted it)"),
            );
        }
        // `!` commands typed during the turn run first; what would start the
        // next turn waits for them (a failed turn's messages still go back
        // to the editor). Commands held for the turn's end then go, in
        // order with the messages typed after them.
        if self.shell_busy() && (self.delivery.has_next() || succeeded || interrupted) {
            for item in unsent {
                self.pending.hold_again(&mut self.transcript, item);
            }
        } else if self.has_held_command() && !self.delivery.has_next() && (succeeded || interrupted)
        {
            for item in unsent {
                self.pending.hold_again(&mut self.transcript, item);
            }
            self.run_held(now, fx);
        } else {
            self.next_after_turn(unsent, interrupted, succeeded, now, fx);
            self.run_held(now, fx);
        }
        if self.shell.running.is_none() && !self.turn.is_running() {
            self.run_next_shell(now, fx);
        }
        self.offer_plan(plan.as_deref(), now);
        self.check_context();
    }

    /// After a turn: let the context gauge warn (warn mode; in auto mode
    /// the engine compacts on its own).
    pub(super) fn check_context(&mut self) {
        let Some(used) = self.status.context_used else {
            return;
        };
        if let Some(text) = self.gauge.after_turn(used, self.status.context_window) {
            self.transcript.push_notice(NoticeLevel::Warn, text);
        }
    }

    /// Decide what to send after a turn, in priority order: the Ctrl-X Ctrl-S
    /// prompt (with anything unsent), unsent messages back to the editor
    /// after a turn that ended without a result (failed, unknown, pending),
    /// unsent messages as a new turn (after a completed or an interrupted
    /// turn: Esc interrupts and the queue goes next, as in Claude Code).
    pub(super) fn next_after_turn(
        &mut self,
        unsent: Vec<Pending>,
        interrupted: bool,
        succeeded: bool,
        now: Instant,
        fx: &mut Vec<Effect>,
    ) {
        if let Some(next) = self.delivery.take_next() {
            let mut texts = self.unsent_as_user(unsent);
            self.transcript.push(Block::User { text: next.clone() });
            texts.push(next);
            self.begin_turn(texts.join("\n\n"), false, now, fx);
        } else if !succeeded && !interrupted {
            if !unsent.is_empty() {
                self.transcript.push_notice(
                    NoticeLevel::Warn,
                    format!(
                        "{} undelivered message(s) returned to the editor",
                        unsent.len()
                    ),
                );
            }
            self.drop_blocks(unsent.iter().map(|p| p.block));
            self.prepend_to_editor(unsent.into_iter().map(|p| p.text).collect());
        } else if !unsent.is_empty() {
            self.send_unsent(unsent, now, fx);
        }
    }

    /// Start one turn with unsent messages (joined by blank lines), showing
    /// them as user blocks in place.
    pub(super) fn send_unsent(&mut self, unsent: Vec<Pending>, now: Instant, fx: &mut Vec<Effect>) {
        let texts = self.unsent_as_user(unsent);
        self.begin_turn(texts.join("\n\n"), false, now, fx);
    }

    /// Show unsent messages as user blocks (they are about to be sent) and
    /// return their texts.
    pub(super) fn unsent_as_user(&mut self, unsent: Vec<Pending>) -> Vec<String> {
        unsent
            .into_iter()
            .map(|p| {
                self.transcript.replace_block(
                    p.block,
                    Block::User {
                        text: p.text.clone(),
                    },
                );
                p.text
            })
            .collect()
    }
}

/// The one line an interrupted turn ends with: the agent is idle, and how
/// many typed messages are back in the editor.
#[must_use]
pub fn interrupted_line(back: usize) -> String {
    match back_text(back) {
        Some(text) => format!("turn interrupted; the agent is idle, and {text}"),
        None => "turn interrupted; the agent is idle".to_string(),
    }
}

/// What Ctrl-X Ctrl-S sends as the next run, in words: `pushed` of the
/// user's waiting messages, and the editor's text when `typed`.
fn sending_line(pushed: usize, typed: bool) -> String {
    let waiting = match pushed {
        0 => None,
        1 => Some("your waiting message".to_string()),
        n => Some(format!("your {n} waiting messages")),
    };
    match (waiting, typed) {
        (Some(waiting), true) => format!("sending {waiting} and the new one now"),
        (Some(waiting), false) => format!("sending {waiting} now"),
        (None, _) => "sending your message now".to_string(),
    }
}

/// How many of the user's typed messages an interrupt put back in the
/// editor, in words (`None`: none).
fn back_text(back: usize) -> Option<String> {
    match back {
        0 => None,
        1 => Some("your typed message is back in the input".to_string()),
        n => Some(format!(
            "your {n} typed messages are back in the input, in the order you typed them"
        )),
    }
}
