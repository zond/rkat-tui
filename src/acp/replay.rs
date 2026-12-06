//! A stored conversation replayed to the editor (`session/load`): its
//! committed messages (`rkat/transcript`) as the `session/update`s a live
//! turn would have sent, one message at a time, so the session sends them
//! under the backlog's bound ([`super::rpc::Backlog`]) without holding a
//! second copy of the history.
//!
//! What is replayed is what the TUI's restored transcript shows of the
//! same messages, read with the same pure helpers
//! ([`crate::daemon::composed`], [`crate::bootstrap::skills::call::typed`],
//! [`crate::mentions::split_attachments`]): the user's typed words (a
//! skill call as typed, attached files left out, held helper notes and
//! the daemon's own notes not at all), the agent's text and reasoning, and
//! each tool call through the live translation ([`super::translate`]),
//! paired with its stored result as its final status (a call without one
//! ends `failed`). Compactions, peer messages and helpers' notes are not
//! replayed (the editor shows no compaction or helper yet). Every text is
//! cleaned of control and bidirectional characters and bounded
//! ([`MAX_TEXT_CHARS`]; a tool's result as live,
//! [`super::translate::MAX_RESULT_CHARS`]).

use std::path::Path;

use meerkat_core::{AgentEvent, AssistantBlock, Message, TranscriptUserRole};

use super::schema::{ContentBlock, ContentChunk, SessionUpdate, ToolCallStatus};
use super::translate::{Translator, bounded_to};

/// Most characters of one replayed message's text.
pub const MAX_TEXT_CHARS: usize = 64 * 1024;

/// The replay's state over one conversation's messages.
#[derive(Debug)]
pub struct Replay<'a> {
    workspace: &'a Path,
    translator: Translator,
    /// The reply to `/compact`'s own prompt is not replayed either.
    compact_reply: bool,
}

fn chunk(text: &str) -> ContentChunk {
    ContentChunk {
        content: ContentBlock::text(bounded_to(text, MAX_TEXT_CHARS)),
        message_id: None,
    }
}

/// What the user typed of a stored user message (`None`: nothing of it is
/// the user's to replay).
#[must_use]
pub fn typed_words(text: &str) -> Option<String> {
    if crate::daemon::agents::endings::note_summary(text).is_some()
        || crate::daemon::composed::composed_input(text).is_some()
    {
        return None;
    }
    let text = crate::daemon::composed::before_waited(text).unwrap_or(text);
    let text = crate::daemon::composed::split_direct_notes(text).map_or(text, |(words, _)| words);
    let words = crate::daemon::composed::split_held(text).map_or(text, |(_, words)| words);
    // The attachments go after the message (a skill call's too).
    let words = crate::mentions::split_attachments(words).0.trim_end();
    let words = crate::bootstrap::skills::call::typed(words).unwrap_or_else(|| words.to_string());
    (!words.trim().is_empty()).then_some(words)
}

impl<'a> Replay<'a> {
    #[must_use]
    pub fn new(workspace: &'a Path) -> Self {
        Self {
            workspace,
            translator: Translator::default(),
            compact_reply: false,
        }
    }

    /// The updates `message` replays as.
    pub fn message(&mut self, message: &Message) -> Vec<SessionUpdate> {
        let mut out = Vec::new();
        match message {
            Message::User(user) if user.transcript_role == TranscriptUserRole::Conversational => {
                let text = user.text_content();
                self.compact_reply = text == crate::daemon::composed::COMPACT_PROMPT;
                if let Some(words) = typed_words(&text) {
                    out.push(SessionUpdate::UserMessageChunk(chunk(&words)));
                }
            }
            Message::BlockAssistant(_) if self.compact_reply => self.compact_reply = false,
            Message::BlockAssistant(assistant) => {
                for block in &assistant.blocks {
                    match block {
                        AssistantBlock::Text { text, .. } if !text.trim().is_empty() => {
                            out.push(SessionUpdate::AgentMessageChunk(chunk(text)));
                        }
                        AssistantBlock::Reasoning { text, .. } if !text.trim().is_empty() => {
                            out.push(SessionUpdate::AgentThoughtChunk(chunk(text)));
                        }
                        AssistantBlock::ToolUse { id, name, args, .. } => {
                            let args = serde_json::from_str(args.get())
                                .unwrap_or_else(|_| serde_json::Value::String(args.get().into()));
                            out.push(self.translator.introduce(
                                id,
                                name,
                                &args,
                                self.workspace,
                                ToolCallStatus::Pending,
                            ));
                            // No question comes for a replayed write.
                            drop(self.translator.take_write(id));
                        }
                        _ => {}
                    }
                }
            }
            Message::ToolResults { results, .. } => {
                for result in results {
                    let Some(name) = self
                        .translator
                        .name_of(&result.tool_use_id)
                        .map(str::to_string)
                    else {
                        continue;
                    };
                    let event = AgentEvent::ToolResultReceived {
                        id: result.tool_use_id.clone(),
                        name,
                        content: vec![meerkat_core::ContentBlock::Text {
                            text: result.text_content(),
                        }],
                        is_error: result.is_error,
                    };
                    out.extend(self.translator.event(&event, self.workspace));
                    // Its final status was replayed: nothing more of it.
                    self.translator.forget(&result.tool_use_id);
                }
            }
            _ => {}
        }
        out
    }

    /// How many calls the replay remembers (those waiting for a result).
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn remembered(&self) -> usize {
        self.translator.remembered()
    }

    /// The final updates of the calls no stored result answered.
    pub fn finish(&mut self) -> Vec<SessionUpdate> {
        self.translator
            .unfinished("no result of this call was stored (its run was stopped)")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn wire(updates: &[SessionUpdate]) -> Vec<Value> {
        updates
            .iter()
            .map(|u| serde_json::to_value(u).unwrap())
            .collect()
    }

    fn user(text: &str) -> Message {
        Message::User(meerkat_core::UserMessage::text(text.to_string()))
    }

    fn assistant(blocks: Vec<AssistantBlock>) -> Message {
        Message::BlockAssistant(meerkat_core::BlockAssistantMessage::new(
            blocks,
            meerkat_core::StopReason::EndTurn,
        ))
    }

    fn text(text: &str) -> AssistantBlock {
        AssistantBlock::Text {
            text: text.into(),
            meta: None,
        }
    }

    fn call(id: &str, name: &str, args: &Value) -> AssistantBlock {
        AssistantBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            args: serde_json::value::RawValue::from_string(args.to_string()).unwrap(),
            meta: None,
        }
    }

    /// A user's words, the agent's text and thinking, and a tool call with
    /// its stored result replay in order; a call without a result ends
    /// failed; the daemon's notes and `/compact`'s exchange are left out.
    #[test]
    fn a_conversation_replays_as_its_live_updates() {
        let ws = Path::new("/ws");
        let mut replay = Replay::new(ws);
        let edit = call(
            "c1",
            "edit_file",
            &json!({"path": "a.txt", "old_string": "a", "new_string": "b"}),
        );
        let results = Message::tool_results(vec![meerkat_core::ToolResult::new(
            "c1".to_string(),
            "edited".to_string(),
            false,
        )]);
        let mut out = Vec::new();
        for message in [
            user("fix \u{202e}it"),
            assistant(vec![
                AssistantBlock::Reasoning {
                    text: "hmm".into(),
                    meta: None,
                },
                text("on it"),
                edit,
            ]),
            results,
            user(crate::approval::mode::PLAN_ON_NOTE),
            user(crate::daemon::composed::COMPACT_PROMPT),
            assistant(vec![text("compacted")]),
        ] {
            out.extend(replay.message(&message));
        }
        // A call whose result was replayed is forgotten.
        assert_eq!(replay.remembered(), 0);
        out.extend(replay.finish());
        let wire = wire(&out);
        let kinds: Vec<&str> = wire
            .iter()
            .map(|u| u["sessionUpdate"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "user_message_chunk",
                "agent_thought_chunk",
                "agent_message_chunk",
                "tool_call",
                "tool_call_update"
            ],
            "{wire:#?}"
        );
        assert_eq!(wire[0]["content"]["text"], "fix \u{fffd}it");
        assert_eq!(wire[3]["content"][0]["type"], "diff", "{}", wire[3]);
        assert_eq!(wire[4]["status"], "completed");
        assert_eq!(wire[4]["content"][1]["content"]["text"], "edited");
    }

    /// A skill call replays as typed; attached files are left out; a call
    /// whose result was never stored ends failed.
    #[test]
    fn typed_words_are_what_the_user_typed() {
        let skill = crate::bootstrap::skills::call::message("review", None, "src");
        assert_eq!(typed_words(&skill).as_deref(), Some("/review src"));
        assert_eq!(
            typed_words("look\n\n<file path=\"a.rs\">\nx\n</file>").as_deref(),
            Some("look")
        );
        assert_eq!(typed_words("  "), None);
        let mut replay = Replay::new(Path::new("/ws"));
        replay.message(&assistant(vec![call(
            "c9",
            "shell",
            &json!({"command": "ls"}),
        )]));
        // A replayed write keeps no content for a question that never
        // comes.
        replay.message(&assistant(vec![call(
            "w9",
            "write_file",
            &json!({"path": "a.txt", "content": "x".repeat(1000)}),
        )]));
        assert_eq!(replay.translator.take_write("w9"), None);
        let ended = wire(&replay.finish());
        assert_eq!(ended[0]["status"], "failed");
    }
}
