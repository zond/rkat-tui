//! The engine's events as ACP `session/update`s: pure functions over the
//! agent's stream events (`AgentEvent`), with the little state they need
//! (which tool calls were reported, whether a message's text came in
//! deltas). Nothing here touches the TUI's model or drawing.
//!
//! | Engine event | ACP update |
//! |---|---|
//! | `text_delta` (`text_complete` when no delta came) | `agent_message_chunk` |
//! | `reasoning_delta` (`reasoning_complete` when no delta came) | `agent_thought_chunk` |
//! | `tool_call_requested` | `tool_call`, `pending`, with its title, kind, locations and raw input (an edit's change as a `diff`, [`super::diff`]) |
//! | `tool_execution_started` | `tool_call_update`, `in_progress` |
//! | `tool_result_received` | `tool_call_update`, `completed` or `failed`, the result's text (bounded) |
//! | `tool_execution_timed_out` | `tool_call_update`, `failed` |
//!
//! Every other event says nothing here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use meerkat_core::{AgentEvent, AssistantMessageId};
use serde_json::Value;

use super::schema::{
    ContentBlock, ContentChunk, SessionUpdate, ToolCall, ToolCallContent, ToolCallLocation,
    ToolCallStatus, ToolCallUpdate, ToolKind,
};

/// Most characters of a tool's result shown in its update.
pub const MAX_RESULT_CHARS: usize = 8000;

/// Most characters of a tool call's title.
pub const MAX_TITLE_CHARS: usize = 160;

/// Most bytes of a call's arguments sent as its raw input (larger ones are
/// left out: a whole file's new content is no title).
pub const MAX_RAW_INPUT_BYTES: usize = 16 * 1024;

/// The ACP kind of the tool `name`.
#[must_use]
pub fn kind_of(name: &str) -> ToolKind {
    match name {
        "read_file" | "show_file" | "view_image" | "skill_read" | "note_read" | "note_list" => {
            ToolKind::Read
        }
        "write_file" | "edit_file" => ToolKind::Edit,
        "glob" | "grep" | "web_search" | "memory_search" | "semantic_search" | "tool_search" => {
            ToolKind::Search
        }
        "shell" | "shell_job_start" => ToolKind::Execute,
        "web_fetch" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

/// `s` on one line and at most `max` characters (`…` after a cut), cleaned
/// of control and bidirectional characters ([`crate::text::sanitize`]).
#[must_use]
pub fn short(s: &str, max: usize) -> String {
    let line = crate::text::sanitize(&crate::text::one_line(s), 1);
    match crate::text::head_chars(&line, max.saturating_sub(1)) {
        (kept, true) => format!("{kept}…"),
        (kept, false) => kept.to_string(),
    }
}

fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// A call's title: a verb and what it acts on (`Read src/main.rs`, `Run
/// cargo test`), else the tool's name and its first string argument.
#[must_use]
pub fn title(name: &str, args: &Value) -> String {
    let within = |what: String, path: Option<&str>| match path {
        Some(path) => format!("{what} in {path}"),
        None => what,
    };
    let text = match name {
        "read_file" => {
            arg(args, "path").map(|path| match args.get("offset").and_then(Value::as_u64) {
                Some(line) if line > 1 => format!("Read {path} from line {line}"),
                _ => format!("Read {path}"),
            })
        }
        "write_file" => arg(args, "path").map(|path| format!("Write {path}")),
        "edit_file" => arg(args, "path").map(|path| format!("Edit {path}")),
        "glob" => arg(args, "pattern")
            .map(|pattern| within(format!("Find files {pattern}"), arg(args, "path"))),
        "grep" => arg(args, "pattern")
            .map(|pattern| within(format!("Search for {pattern}"), arg(args, "path"))),
        "shell" => arg(args, "command").map(|command| format!("Run {command}")),
        "web_fetch" => arg(args, "url").map(|url| format!("Fetch {url}")),
        "web_search" => arg(args, "query").map(|query| format!("Search the web for {query}")),
        _ => None,
    };
    let text = text.unwrap_or_else(|| {
        let first = args
            .as_object()
            .and_then(|object| object.values().find_map(Value::as_str));
        match first {
            Some(first) => format!("{name}: {first}"),
            None => name.to_string(),
        }
    });
    short(&text, MAX_TITLE_CHARS)
}

/// The files a call works on, absolute (relative paths against
/// `workspace`), with the line a read starts at. A path given with `~`
/// or not at all gives none.
#[must_use]
pub fn locations(name: &str, args: &Value, workspace: &Path) -> Vec<ToolCallLocation> {
    if !matches!(
        name,
        "read_file" | "write_file" | "edit_file" | "show_file" | "glob" | "grep"
    ) {
        return Vec::new();
    }
    let Some(path) = arg(args, "path").filter(|path| !path.is_empty() && !path.starts_with('~'))
    else {
        return Vec::new();
    };
    let path = PathBuf::from(path);
    let path = if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    };
    let line = match name {
        "read_file" => args.get("offset").and_then(Value::as_u64),
        "show_file" => args.get("line").and_then(Value::as_u64),
        _ => None,
    }
    .and_then(|line| u32::try_from(line).ok());
    vec![ToolCallLocation { path, line }]
}

/// `text` cut to [`MAX_RESULT_CHARS`], saying how much was left out, and
/// cleaned of control and bidirectional characters (its whitespace kept).
#[must_use]
pub fn bounded(text: &str) -> String {
    bounded_to(text, MAX_RESULT_CHARS)
}

/// `text` cut to `max` characters, saying how much was left out, and
/// cleaned of control and bidirectional characters (its whitespace kept).
#[must_use]
pub fn bounded_to(text: &str, max: usize) -> String {
    let (kept, cut) = crate::text::head_chars(text, max);
    let kept = crate::text::sanitize_file_text(kept);
    if cut {
        let left = text.chars().count() - max;
        format!("{kept}\n[… {left} more characters]")
    } else {
        kept
    }
}

/// `value` with every string in it (keys too) cleaned of control and
/// bidirectional characters, its whitespace kept.
#[must_use]
pub fn clean_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(crate::text::sanitize_file_text(text)),
        Value::Array(items) => Value::Array(items.iter().map(clean_value).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (crate::text::sanitize_file_text(key), clean_value(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A chunk of the agent's text or thinking, cleaned of control and
/// bidirectional characters (its whitespace kept; a delta never splits a
/// character, so each is cleaned on its own).
fn chunk(text: &str, message: Option<&AssistantMessageId>) -> ContentChunk {
    ContentChunk {
        content: ContentBlock::text(crate::text::sanitize_file_text(text)),
        message_id: message.map(ToString::to_string),
    }
}

/// An update setting call `id`'s status and, when given, its content.
fn status(
    id: &str,
    status: ToolCallStatus,
    content: Option<Vec<ToolCallContent>>,
) -> SessionUpdate {
    SessionUpdate::ToolCallUpdate(ToolCallUpdate {
        status: Some(status),
        content,
        ..ToolCallUpdate::of(id)
    })
}

/// What the translation knows of one tool call.
#[derive(Debug, Clone)]
struct Call {
    name: String,
    /// A final status was sent.
    done: bool,
    /// When it was reported, for the newest-first lookup by name.
    order: u64,
    /// The change it makes, shown first in its content
    /// ([`super::diff`]).
    diff: Vec<ToolCallContent>,
    /// What its content shows after the change (its question, its
    /// result): an update of the content sends both, since one replaces
    /// the whole content.
    tail: Vec<ToolCallContent>,
    /// The files it works on.
    locations: Vec<ToolCallLocation>,
    /// A write's file and new content, while its question may ask for
    /// the file's current content (up to [`super::diff::MAX_DIFF_BYTES`]).
    write: Option<(PathBuf, String)>,
    /// Its diff is the change the tool made: no preview replaces it.
    made: bool,
}

/// The translation's state over one agent's stream.
#[derive(Debug, Default)]
pub struct Translator {
    calls: HashMap<String, Call>,
    next: u64,
    /// Deltas of the message being written came (its `text_complete` then
    /// repeats them).
    text_streamed: bool,
    thought_streamed: bool,
}

impl Translator {
    /// Whether the call `id` was reported.
    #[must_use]
    pub fn knows(&self, id: &str) -> bool {
        self.calls.contains_key(id)
    }

    /// The newest call of the tool `name` that has no final status yet.
    #[must_use]
    pub fn open_call_named(&self, name: &str) -> Option<String> {
        self.calls
            .iter()
            .filter(|(_, call)| call.name == name && !call.done)
            .max_by_key(|(_, call)| call.order)
            .map(|(id, _)| id.clone())
    }

    /// A `tool_call` for call `id` of `name` (`args` unknown: `Null`),
    /// reported from now on.
    pub fn introduce(
        &mut self,
        id: &str,
        name: &str,
        args: &Value,
        workspace: &Path,
        status: ToolCallStatus,
    ) -> SessionUpdate {
        self.next += 1;
        let diff: Vec<ToolCallContent> = match name {
            "edit_file" => super::diff::of_edit(args, workspace).into_iter().collect(),
            _ => Vec::new(),
        };
        let write = (name == "write_file")
            .then(|| super::diff::write_target(args, workspace))
            .flatten()
            .filter(|(_, content)| content.len() <= super::diff::MAX_DIFF_BYTES)
            .map(|(path, content)| (path, content.to_string()));
        let located = locations(name, args, workspace);
        self.calls.insert(
            id.to_string(),
            Call {
                name: name.to_string(),
                done: false,
                order: self.next,
                diff: diff.clone(),
                tail: Vec::new(),
                locations: located.clone(),
                write,
                made: false,
            },
        );
        let raw = serde_json::to_string(args)
            .ok()
            .filter(|raw| raw.len() <= MAX_RAW_INPUT_BYTES && !args.is_null())
            .map(|_| clean_value(args));
        SessionUpdate::ToolCall(ToolCall {
            tool_call_id: id.to_string(),
            title: title(name, args),
            name: Some(name.to_string()),
            kind: Some(kind_of(name)),
            status: Some(status),
            content: diff,
            locations: located,
            raw_input: raw,
        })
    }

    /// The files call `id` works on, as reported.
    #[must_use]
    pub fn locations_of(&self, id: &str) -> Vec<ToolCallLocation> {
        self.calls
            .get(id)
            .map(|call| call.locations.clone())
            .unwrap_or_default()
    }

    /// The file and new content of write call `id` (once: its question
    /// reads the file's current content).
    pub fn take_write(&mut self, id: &str) -> Option<(PathBuf, String)> {
        self.calls.get_mut(id)?.write.take()
    }

    /// Call `id`'s whole content with `tail` after its change, which it
    /// shows from now on (`tail` alone for a call never reported).
    pub fn content(&mut self, id: &str, tail: Vec<ToolCallContent>) -> Vec<ToolCallContent> {
        match self.calls.get_mut(id) {
            Some(call) => {
                call.tail = tail;
                call.diff.iter().chain(&call.tail).cloned().collect()
            }
            None => tail,
        }
    }

    /// Call `id`'s change is `diff` now (a write's preview, or the change
    /// the tool reports it made), at `line` of `path` when known: the
    /// update showing it, with what the content showed after it. `None`
    /// for a call not reported (or forgotten), and for a preview (`made`
    /// unset) once the tool's own change was shown.
    pub fn set_diff(
        &mut self,
        id: &str,
        diff: Vec<ToolCallContent>,
        location: Option<ToolCallLocation>,
        made: bool,
    ) -> Option<SessionUpdate> {
        let call = self.calls.get_mut(id)?;
        // A preview that comes after the change the tool made is stale.
        if call.made && !made {
            return None;
        }
        call.made |= made;
        call.diff = diff;
        let content = call.diff.iter().chain(&call.tail).cloned().collect();
        Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            content: Some(content),
            locations: location.map(|location| vec![location]),
            ..ToolCallUpdate::of(id)
        }))
    }

    /// Forget call `id` (a replayed call whose result was replayed).
    pub fn forget(&mut self, id: &str) {
        self.calls.remove(id);
    }

    /// The name of call `id`, while it is remembered.
    #[must_use]
    pub fn name_of(&self, id: &str) -> Option<&str> {
        self.calls.get(id).map(|call| call.name.as_str())
    }

    fn finish(&mut self, id: &str, name: &str, workspace: &Path, out: &mut Vec<SessionUpdate>) {
        if !self.knows(id) {
            out.push(self.introduce(
                id,
                name,
                &Value::Null,
                workspace,
                ToolCallStatus::InProgress,
            ));
        }
        if let Some(call) = self.calls.get_mut(id) {
            call.done = true;
        }
    }

    /// The updates `event` makes (none for most events).
    pub fn event(&mut self, event: &AgentEvent, workspace: &Path) -> Vec<SessionUpdate> {
        let mut out = Vec::new();
        match event {
            AgentEvent::TurnStarted { .. } => {
                self.text_streamed = false;
                self.thought_streamed = false;
            }
            AgentEvent::TextDelta {
                delta,
                assistant_message_id,
            } if !delta.is_empty() => {
                self.text_streamed = true;
                out.push(SessionUpdate::AgentMessageChunk(chunk(
                    delta,
                    assistant_message_id.as_ref(),
                )));
            }
            AgentEvent::TextComplete {
                content,
                assistant_message_id,
            } => {
                if !std::mem::take(&mut self.text_streamed) && !content.is_empty() {
                    out.push(SessionUpdate::AgentMessageChunk(chunk(
                        content,
                        assistant_message_id.as_ref(),
                    )));
                }
            }
            AgentEvent::ReasoningDelta {
                delta,
                assistant_message_id,
            } if !delta.is_empty() => {
                self.thought_streamed = true;
                out.push(SessionUpdate::AgentThoughtChunk(chunk(
                    delta,
                    assistant_message_id.as_ref(),
                )));
            }
            AgentEvent::ReasoningComplete {
                content,
                assistant_message_id,
            } => {
                if !std::mem::take(&mut self.thought_streamed) && !content.is_empty() {
                    out.push(SessionUpdate::AgentThoughtChunk(chunk(
                        content,
                        assistant_message_id.as_ref(),
                    )));
                }
            }
            // A call its approval question introduced already is updated
            // with what its request says, never reported twice.
            AgentEvent::ToolCallRequested { id, name, args } if self.knows(id) => {
                let args = args.as_value();
                let locations = locations(name, args, workspace);
                let edit = (name == "edit_file")
                    .then(|| super::diff::of_edit(args, workspace))
                    .flatten();
                let content = match (edit, self.calls.get_mut(id.as_str())) {
                    (Some(edit), Some(call)) => {
                        call.diff = vec![edit];
                        Some(call.diff.iter().chain(&call.tail).cloned().collect())
                    }
                    _ => None,
                };
                if let Some(call) = self.calls.get_mut(id.as_str()) {
                    call.locations.clone_from(&locations);
                }
                out.push(SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                    title: Some(title(name, args)),
                    kind: Some(kind_of(name)),
                    content,
                    locations: (!locations.is_empty()).then_some(locations),
                    ..ToolCallUpdate::of(id.clone())
                }));
            }
            AgentEvent::ToolCallRequested { id, name, args } => {
                out.push(self.introduce(
                    id,
                    name,
                    args.as_value(),
                    workspace,
                    ToolCallStatus::Pending,
                ));
            }
            AgentEvent::ToolExecutionStarted { id, name } => {
                if self.knows(id) {
                    out.push(status(id, ToolCallStatus::InProgress, None));
                } else {
                    out.push(self.introduce(
                        id,
                        name,
                        &Value::Null,
                        workspace,
                        ToolCallStatus::InProgress,
                    ));
                }
            }
            AgentEvent::ToolResultReceived {
                id,
                name,
                content,
                is_error,
            } => {
                self.finish(id, name, workspace, &mut out);
                let text = meerkat_core::types::text_content(content);
                let final_status = if *is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                };
                let tail: Vec<ToolCallContent> = (!text.is_empty())
                    .then(|| ToolCallContent::text(bounded(&text)))
                    .into_iter()
                    .collect();
                let content = self.content(id, tail);
                out.push(status(
                    id,
                    final_status,
                    (!content.is_empty()).then_some(content),
                ));
            }
            AgentEvent::ToolExecutionTimedOut {
                id,
                name,
                timeout_ms,
            } => {
                self.finish(id, name, workspace, &mut out);
                let content = self.content(
                    id,
                    vec![ToolCallContent::text(format!(
                        "timed out after {} s",
                        timeout_ms / 1000
                    ))],
                );
                out.push(status(id, ToolCallStatus::Failed, Some(content)));
            }
            _ => {}
        }
        out
    }

    /// Close call `id` with `status` and `text` (a card of a question this
    /// side introduced: a helper's call, shown here only by its question);
    /// `None` when it was closed already or never reported.
    pub fn close(&mut self, id: &str, status: ToolCallStatus, text: &str) -> Option<SessionUpdate> {
        let call = self.calls.get_mut(id).filter(|call| !call.done)?;
        call.done = true;
        let content = self.content(id, vec![ToolCallContent::text(text)]);
        Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            status: Some(status),
            content: Some(content),
            ..ToolCallUpdate::of(id)
        }))
    }

    /// Forget every call (a turn ended: all are final then).
    pub fn reset(&mut self) {
        self.calls.clear();
        self.text_streamed = false;
        self.thought_streamed = false;
    }

    /// How many calls are remembered.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn remembered(&self) -> usize {
        self.calls.len()
    }

    /// Final updates for every call still without one (a turn that ended,
    /// or was cancelled, before their results): `failed`, saying why.
    pub fn unfinished(&mut self, why: &str) -> Vec<SessionUpdate> {
        let mut open: Vec<(u64, String)> = self
            .calls
            .iter_mut()
            .filter(|(_, call)| !call.done)
            .map(|(id, call)| {
                call.done = true;
                (call.order, id.clone())
            })
            .collect();
        open.sort();
        open.into_iter()
            .map(|(_, id)| {
                let content = self.content(&id, vec![ToolCallContent::text(why)]);
                status(&id, ToolCallStatus::Failed, Some(content))
            })
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(value: Value) -> meerkat_core::event::ToolCallArguments {
        meerkat_core::event::ToolCallArguments::from_value(value).unwrap()
    }

    fn wire(update: &SessionUpdate) -> Value {
        serde_json::to_value(update).unwrap()
    }

    #[test]
    fn tools_map_to_kinds_titles_and_locations() {
        let ws = Path::new("/ws");
        assert_eq!(kind_of("read_file"), ToolKind::Read);
        assert_eq!(kind_of("edit_file"), ToolKind::Edit);
        assert_eq!(kind_of("grep"), ToolKind::Search);
        assert_eq!(kind_of("shell"), ToolKind::Execute);
        assert_eq!(kind_of("web_fetch"), ToolKind::Fetch);
        assert_eq!(kind_of("assign"), ToolKind::Other);
        assert_eq!(
            title("read_file", &json!({"path": "src/a.rs", "offset": 40})),
            "Read src/a.rs from line 40"
        );
        assert_eq!(
            title("shell", &json!({"command": "cargo\n  test"})),
            "Run cargo test"
        );
        assert_eq!(
            title("grep", &json!({"pattern": "fn main", "path": "src"})),
            "Search for fn main in src"
        );
        assert_eq!(
            title("note_save", &json!({"name": "style"})),
            "note_save: style"
        );
        assert_eq!(title("compact_ready", &json!({})), "compact_ready");
        let long = title("shell", &json!({"command": "x".repeat(500)}));
        assert_eq!(long.chars().count(), MAX_TITLE_CHARS);
        assert!(long.ends_with('…'));
        let read = locations("read_file", &json!({"path": "src/a.rs", "offset": 40}), ws);
        assert_eq!(
            serde_json::to_value(&read).unwrap(),
            json!([{"path": "/ws/src/a.rs", "line": 40}])
        );
        let abs = locations("write_file", &json!({"path": "/elsewhere/b"}), ws);
        assert_eq!(
            serde_json::to_value(&abs).unwrap(),
            json!([{"path": "/elsewhere/b"}])
        );
        assert!(locations("write_file", &json!({"path": "~/x"}), ws).is_empty());
        assert!(locations("shell", &json!({"command": "ls"}), ws).is_empty());
    }

    #[test]
    fn a_long_result_is_bounded_and_says_so() {
        let text = "é".repeat(MAX_RESULT_CHARS + 25);
        let out = bounded(&text);
        assert!(out.ends_with("[… 25 more characters]"));
        assert_eq!(bounded("short"), "short");
    }

    /// Deltas stream as chunks; the complete text is not repeated after
    /// them, and stands alone when no delta came; reasoning is thought.
    #[test]
    fn text_and_reasoning_stream_once() {
        let mut t = Translator::default();
        let ws = Path::new("/ws");
        let ups = t.event(
            &AgentEvent::TextDelta {
                delta: "Hel".into(),
                assistant_message_id: None,
            },
            ws,
        );
        assert_eq!(
            wire(&ups[0]),
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hel"}})
        );
        assert!(
            t.event(
                &AgentEvent::TextComplete {
                    content: "Hello".into(),
                    assistant_message_id: None
                },
                ws
            )
            .is_empty()
        );
        let whole = t.event(
            &AgentEvent::TextComplete {
                content: "Whole".into(),
                assistant_message_id: None,
            },
            ws,
        );
        assert_eq!(wire(&whole[0])["content"]["text"], "Whole");
        let thought = t.event(
            &AgentEvent::ReasoningDelta {
                delta: "hmm".into(),
                assistant_message_id: None,
            },
            ws,
        );
        assert_eq!(wire(&thought[0])["sessionUpdate"], "agent_thought_chunk");
        assert!(
            t.event(
                &AgentEvent::ReasoningComplete {
                    content: "hmm".into(),
                    assistant_message_id: None
                },
                ws
            )
            .is_empty()
        );
    }

    /// A call goes pending, in progress, completed with its result; a
    /// failed one is failed; a call never requested is introduced; an
    /// open one at the turn's end fails.
    #[test]
    fn a_tool_call_goes_through_its_statuses() {
        let mut t = Translator::default();
        let ws = Path::new("/ws");
        let requested = t.event(
            &AgentEvent::ToolCallRequested {
                id: "c1".into(),
                name: "read_file".into(),
                args: args(json!({"path": "a.txt"})),
            },
            ws,
        );
        assert_eq!(
            wire(&requested[0]),
            json!({
                "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Read a.txt",
                "name": "read_file", "kind": "read", "status": "pending",
                "locations": [{"path": "/ws/a.txt"}], "rawInput": {"path": "a.txt"}
            })
        );
        assert!(t.knows("c1"));
        assert_eq!(t.open_call_named("read_file").as_deref(), Some("c1"));
        let started = t.event(
            &AgentEvent::ToolExecutionStarted {
                id: "c1".into(),
                name: "read_file".into(),
            },
            ws,
        );
        assert_eq!(
            wire(&started[0]),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "in_progress"})
        );
        let done = t.event(
            &AgentEvent::ToolResultReceived {
                id: "c1".into(),
                name: "read_file".into(),
                content: vec![meerkat_core::ContentBlock::Text {
                    text: "body".into(),
                }],
                is_error: false,
            },
            ws,
        );
        assert_eq!(
            wire(&done[0]),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "body"}}]
            })
        );
        assert_eq!(t.open_call_named("read_file"), None);
        let late = t.event(
            &AgentEvent::ToolResultReceived {
                id: "c2".into(),
                name: "shell".into(),
                content: vec![meerkat_core::ContentBlock::Text {
                    text: "denied".into(),
                }],
                is_error: true,
            },
            ws,
        );
        assert_eq!(wire(&late[0])["sessionUpdate"], "tool_call");
        assert_eq!(wire(&late[1])["status"], "failed");
        t.event(
            &AgentEvent::ToolCallRequested {
                id: "c3".into(),
                name: "shell".into(),
                args: args(json!({"command": "sleep 9"})),
            },
            ws,
        );
        let ended = t.unfinished("cancelled");
        assert_eq!(ended.len(), 1);
        assert_eq!(
            wire(&ended[0]),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "c3", "status": "failed",
                "content": [{"type": "content", "content": {"type": "text", "text": "cancelled"}}]
            })
        );
        assert!(t.unfinished("again").is_empty());
        let big = t.event(
            &AgentEvent::ToolCallRequested {
                id: "c4".into(),
                name: "write_file".into(),
                args: args(json!({"path": "b", "content": "x".repeat(MAX_RAW_INPUT_BYTES)})),
            },
            ws,
        );
        assert!(wire(&big[0]).get("rawInput").is_none());
    }

    /// The agent's text and thinking and a call's raw input reach the
    /// editor without control or bidirectional characters, their
    /// whitespace kept.
    #[test]
    fn deltas_and_raw_input_are_cleaned() {
        let mut t = Translator::default();
        let ws = Path::new("/ws");
        for event in [
            AgentEvent::TextDelta {
                delta: "a\u{202e}b\tc\n".into(),
                assistant_message_id: None,
            },
            AgentEvent::ReasoningDelta {
                delta: "x\u{1b}[2Jy".into(),
                assistant_message_id: None,
            },
        ] {
            let text = wire(&t.event(&event, ws)[0])["content"]["text"].clone();
            let text = text.as_str().unwrap();
            assert!(!text.contains(['\u{202e}', '\u{1b}']), "{text:?}");
        }
        let delta = t.event(
            &AgentEvent::TextDelta {
                delta: "a\tb\n".into(),
                assistant_message_id: None,
            },
            ws,
        );
        assert_eq!(wire(&delta[0])["content"]["text"], "a\tb\n");
        let call = t.event(
            &AgentEvent::ToolCallRequested {
                id: "s1".into(),
                name: "shell".into(),
                args: args(
                    json!({"command": "echo \u{2066}x\u{2069}", "env": [{"k\u{202e}": "v\u{1b}"}]}),
                ),
            },
            ws,
        );
        let raw = wire(&call[0])["rawInput"].to_string();
        for bad in ['\u{202e}', '\u{2066}', '\u{2069}', '\u{1b}'] {
            assert!(!raw.contains(bad), "{raw}");
        }
        assert!(!raw.contains("\\u001b"), "{raw}");
        assert!(raw.contains("echo \u{fffd}x\u{fffd}"), "{raw}");
    }

    /// An edit's call carries its change as a diff, which stays first in
    /// its content when its result comes; the tool's own diff replaces it
    /// with its line, keeping the result; a write's file and new content
    /// are held for its question once.
    #[test]
    fn a_calls_change_stays_first_in_its_content() {
        let mut t = Translator::default();
        let ws = Path::new("/ws");
        let requested = t.event(
            &AgentEvent::ToolCallRequested {
                id: "e1".into(),
                name: "edit_file".into(),
                args: args(json!({"path": "a.txt", "old_string": "a", "new_string": "b"})),
            },
            ws,
        );
        assert_eq!(wire(&requested[0])["content"][0]["type"], "diff");
        let done = t.event(
            &AgentEvent::ToolResultReceived {
                id: "e1".into(),
                name: "edit_file".into(),
                content: vec![meerkat_core::ContentBlock::Text {
                    text: "edited".into(),
                }],
                is_error: false,
            },
            ws,
        );
        let content = &wire(&done[0])["content"];
        assert_eq!(content[0]["type"], "diff");
        assert_eq!(content[1]["content"]["text"], "edited");
        let replaced = t
            .set_diff(
                "e1",
                vec![ToolCallContent::text("hunk")],
                Some(ToolCallLocation {
                    path: PathBuf::from("/ws/a.txt"),
                    line: Some(3),
                }),
                true,
            )
            .unwrap();
        let replaced = wire(&replaced);
        assert_eq!(replaced["content"][0]["content"]["text"], "hunk");
        assert_eq!(replaced["content"][1]["content"]["text"], "edited");
        // A preview that comes after the tool's own change is stale.
        assert!(
            t.set_diff("e1", vec![ToolCallContent::text("preview")], None, false)
                .is_none()
        );
        assert_eq!(replaced["locations"][0]["line"], 3);
        assert!(t.set_diff("unknown", Vec::new(), None, true).is_none());
        t.event(
            &AgentEvent::ToolCallRequested {
                id: "w1".into(),
                name: "write_file".into(),
                args: args(json!({"path": "b.txt", "content": "new"})),
            },
            ws,
        );
        assert_eq!(
            t.take_write("w1"),
            Some((PathBuf::from("/ws/b.txt"), "new".to_string()))
        );
        assert_eq!(t.take_write("w1"), None);
    }

    /// A call its question introduced is updated by its request, never
    /// reported a second time; a closed card stays closed; a turn's end
    /// forgets every call.
    #[test]
    fn a_call_introduced_by_its_question_is_updated_not_repeated() {
        let mut t = Translator::default();
        let ws = Path::new("/ws");
        let first = t.introduce(
            "w1",
            "write_file",
            &Value::Null,
            ws,
            ToolCallStatus::Pending,
        );
        assert_eq!(wire(&first)["sessionUpdate"], "tool_call");
        let requested = t.event(
            &AgentEvent::ToolCallRequested {
                id: "w1".into(),
                name: "write_file".into(),
                args: args(json!({"path": "a.txt", "content": "x"})),
            },
            ws,
        );
        assert_eq!(requested.len(), 1);
        assert_eq!(
            wire(&requested[0]),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "w1", "title": "Write a.txt",
                "kind": "edit", "locations": [{"path": "/ws/a.txt"}]
            })
        );
        let closed = t.close("w1", ToolCallStatus::Completed, "allowed").unwrap();
        assert_eq!(wire(&closed)["status"], "completed");
        assert!(t.close("w1", ToolCallStatus::Failed, "again").is_none());
        assert!(t.unfinished("ended").is_empty(), "a closed card is final");
        assert_eq!(t.remembered(), 1);
        t.reset();
        assert_eq!(t.remembered(), 0);
    }
}
