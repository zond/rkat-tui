//! A `/name args` that is no built-in command: looked up among the skills
//! a slash call can name when it is sent ([`skill_call`]), and the
//! `/` menu's skills arriving.
//!
//! The look-up asks the daemon (`rkat/skills`, read anew) rather than a
//! list held since some earlier moment, so a skill added or removed a
//! moment ago is judged as it is now. Lines sent while it is under way
//! wait for its answer and then go in the order they were typed, so a
//! message typed after a skill call never overtakes it.

use std::time::Instant;

use super::keys::SkillIndex;
use super::{App, Effect, NoticeLevel, commands};
use crate::bootstrap::skills::CallableSkill;
use crate::bootstrap::skills::call::{self as skill_call, Resolved};

/// A skill call under way and what was sent meanwhile.
#[derive(Debug, Default)]
pub(super) struct SkillCalls {
    /// The look-up under way: its generation, the name and the arguments.
    lookup: Option<(u64, String, String)>,
    /// Lines sent while it was under way, oldest first.
    waiting: Vec<String>,
}

impl App {
    /// Whether a sent line waits for a skill look-up: it is kept, and goes
    /// once the look-up is answered.
    pub(super) fn waits_for_skill_call(&mut self, raw: &str) -> bool {
        if self.skill_calls.lookup.is_none() {
            return false;
        }
        self.skill_calls.waiting.push(raw.to_string());
        true
    }

    /// `/name args`, no built-in command: look `name` up among the skills
    /// (when it can name one at all), else the unknown command's warning
    /// as before.
    pub(super) fn call_skill(&mut self, name: String, args: String, fx: &mut Vec<Effect>) {
        if !skill_call::could_name(&name) {
            self.unknown_command(&name);
            return;
        }
        self.completion.generation += 1;
        let generation = self.completion.generation;
        self.skill_calls.lookup = Some((generation, name, args));
        fx.push(Effect::ListSkills { generation });
    }

    fn unknown_command(&mut self, name: &str) {
        self.transcript.push_notice(
            NoticeLevel::Warn,
            commands::CommandError::Unknown(name.to_string()).to_string(),
        );
    }

    /// [`super::Msg::Skills`]: the answer of a skill call's look-up (the
    /// call goes, or is refused, then what waited for it), or of the `/`
    /// menu's.
    pub(super) fn skills_listed(
        &mut self,
        generation: u64,
        skills: Result<Vec<CallableSkill>, String>,
        now: Instant,
        fx: &mut Vec<Effect>,
    ) {
        if self.completion.skill_index == SkillIndex::Asking(generation) {
            self.completion.skill_index = SkillIndex::Ready(skills.clone().unwrap_or_default());
            // Rebuilt for the word under the cursor.
            self.completion.menu = None;
        }
        let Some((asked, name, args)) = self.skill_calls.lookup.take() else {
            return;
        };
        if asked != generation {
            self.skill_calls.lookup = Some((asked, name, args));
            return;
        }
        match skills {
            Ok(skills) => match skill_call::resolve(&skills, &name, &args) {
                Resolved::Call(message) => self.send_prompt(message, now, fx),
                Resolved::AgentOnly => {
                    self.transcript
                        .push_notice(NoticeLevel::Warn, skill_call::agent_only(&name));
                }
                Resolved::Unknown => self.unknown_command(&name),
            },
            Err(why) => {
                self.transcript.push_notice(
                    NoticeLevel::Warn,
                    format!(
                        "{} (the skills could not be listed: {why})",
                        commands::CommandError::Unknown(name.clone())
                    ),
                );
            }
        }
        self.scroll.bottom();
        for raw in std::mem::take(&mut self.skill_calls.waiting) {
            if self.skill_calls.lookup.is_some() {
                // Another skill call: the rest waits for its answer.
                self.skill_calls.waiting.push(raw);
            } else {
                self.submit_line(raw, now, fx);
            }
        }
    }

    /// The lines still waiting for a skill look-up (leaving: saved as
    /// unsent).
    pub(super) fn take_skill_waiting(&mut self) -> Vec<String> {
        self.skill_calls.lookup = None;
        std::mem::take(&mut self.skill_calls.waiting)
    }
}
