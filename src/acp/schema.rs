//! The Agent Client Protocol (v1) messages this agent answers or sends,
//! and nothing else: `initialize`, `authenticate` (refused),
//! `session/new`, `session/prompt` with its content blocks, the
//! `session/update` variants it emits, `session/request_permission` and its
//! outcomes, `session/cancel` and `$/cancel_request`.
//!
//! Field names and spellings are the protocol's v1 documentation's
//! (camelCase fields; snake_case tags), cross-checked against the
//! reference schema. On input, unknown fields are ignored (`_meta`
//! included); what the agent sends carries only the fields it sets.
//!
//! Written here rather than taken from the official SDK: its schema crate
//! turns on `serde_json`'s `preserve_order` for the whole build, which
//! would change the key order of every JSON object the engine builds
//! (`docs/evidence.md`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The protocol version this agent speaks.
pub const PROTOCOL_VERSION: u16 = 1;

/// The method names.
pub mod method {
    pub const INITIALIZE: &str = "initialize";
    pub const AUTHENTICATE: &str = "authenticate";
    pub const SESSION_NEW: &str = "session/new";
    pub const SESSION_PROMPT: &str = "session/prompt";
    pub const SESSION_CANCEL: &str = "session/cancel";
    pub const SESSION_UPDATE: &str = "session/update";
    pub const REQUEST_PERMISSION: &str = "session/request_permission";
    pub const CANCEL_REQUEST: &str = "$/cancel_request";
}

/// `initialize`'s parameters: what this agent reads of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeRequest {
    /// The latest version the client speaks.
    pub protocol_version: u16,
    /// What the client offers (read for the log only: the agent uses
    /// none of the client's services).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_capabilities: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_info: Option<Implementation>,
}

/// A program's name and version (`clientInfo`, `agentInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Implementation {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub version: String,
}

/// `initialize`'s result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    pub protocol_version: u16,
    pub agent_capabilities: AgentCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_info: Option<Implementation>,
    /// Always empty here (the model keys are the daemon's).
    #[serde(default)]
    pub auth_methods: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    #[serde(default)]
    pub load_session: bool,
    #[serde(default)]
    pub prompt_capabilities: PromptCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_capabilities: Option<McpCapabilities>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCapabilities {
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub embedded_context: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCapabilities {
    #[serde(default)]
    pub http: bool,
    #[serde(default)]
    pub sse: bool,
}

/// `authenticate`'s parameters (always refused: no method is offered).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticateRequest {
    pub method_id: String,
}

/// `session/new`'s parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionRequest {
    pub cwd: PathBuf,
    /// The editor's MCP servers: ignored (they would run unreviewed).
    #[serde(default, deserialize_with = "null_as_default")]
    pub mcp_servers: Vec<Value>,
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub additional_directories: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<Value>,
}

/// `null` read as the type's default.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// `session/new`'s result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResponse {
    pub session_id: String,
}

/// `session/prompt`'s parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptRequest {
    pub session_id: String,
    pub prompt: Vec<ContentBlock>,
}

/// `session/prompt`'s result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResponse {
    pub stop_reason: StopReason,
}

/// Why a prompt turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

/// A piece of content (`type`-tagged). The kinds this agent does not take
/// are read so they can be refused by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        #[serde(default)]
        data: String,
        #[serde(rename = "mimeType", default)]
        mime_type: String,
    },
    Audio {
        #[serde(default)]
        data: String,
        #[serde(rename = "mimeType", default)]
        mime_type: String,
    },
    ResourceLink {
        uri: String,
        name: String,
        #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
    Resource {
        resource: EmbeddedResource,
    },
    /// A kind this version does not know.
    #[serde(other)]
    Unknown,
}

impl ContentBlock {
    /// A text block.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }
}

/// An embedded resource's contents: text, or a binary blob.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EmbeddedResource {
    Text {
        uri: String,
        text: String,
        #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
    Blob {
        uri: String,
        blob: String,
        #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
}

/// `session/cancel`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelNotification {
    pub session_id: String,
}

/// `$/cancel_request`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelRequestNotification {
    pub request_id: Value,
}

/// `session/update`'s parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNotification {
    pub session_id: String,
    pub update: SessionUpdate,
}

/// The updates this agent emits (`sessionUpdate`-tagged).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub enum SessionUpdate {
    AgentMessageChunk(ContentChunk),
    AgentThoughtChunk(ContentChunk),
    ToolCall(ToolCall),
    ToolCallUpdate(ToolCallUpdate),
}

/// A streamed piece of a message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentChunk {
    pub content: ContentBlock,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// A tool call, as first reported.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub tool_call_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolCallStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<ToolCallContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<ToolCallLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
}

/// A change to a reported tool call: only the fields set change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate {
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolCallStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ToolCallContent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolCallLocation>>,
}

impl ToolCallUpdate {
    /// An update of call `id` changing nothing yet.
    #[must_use]
    pub fn of(id: impl Into<String>) -> Self {
        Self {
            tool_call_id: id.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

/// What a tool call produced (only plain content is sent here).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolCallContent {
    Content { content: ContentBlock },
}

impl ToolCallContent {
    /// A text block of content.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Content {
            content: ContentBlock::text(text),
        }
    }
}

/// A file a tool call works on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallLocation {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// `session/request_permission`'s parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionRequest {
    pub session_id: String,
    pub tool_call: ToolCallUpdate,
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: PermissionOptionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

/// `session/request_permission`'s result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestPermissionResponse {
    pub outcome: RequestPermissionOutcome,
}

/// The editor's answer: cancelled, or the option chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RequestPermissionOutcome {
    Cancelled,
    Selected {
        #[serde(rename = "optionId")]
        option_id: String,
    },
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::json;

    /// `json` reads as `T` and writes back exactly as it was.
    fn round_trips<T: Serialize + DeserializeOwned>(json: &Value) {
        let read: T = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(&serde_json::to_value(&read).unwrap(), json);
    }

    /// A dependency that turns on `serde_json`'s `preserve_order` must not
    /// be added: every JSON object the engine builds (request bodies, tool
    /// schemas, anything from a `HashMap`) would change its key order, and
    /// with it provider prompt caches and hashes over JSON. This fails the
    /// day one does.
    #[test]
    fn json_objects_keep_sorted_keys() {
        let mut object = serde_json::Map::new();
        object.insert("zeta".into(), json!(1));
        object.insert("alpha".into(), json!(2));
        object.insert("mid".into(), json!(3));
        assert_eq!(
            Value::Object(object).to_string(),
            r#"{"alpha":2,"mid":3,"zeta":1}"#
        );
        let parsed: Value = serde_json::from_str(r#"{"b":1,"a":2}"#).unwrap();
        assert_eq!(parsed.to_string(), r#"{"a":2,"b":1}"#);
    }

    /// The documentation's `initialize` exchange (its request and its
    /// response, the latter without the fields this agent never sends).
    #[test]
    fn initialize_round_trips_the_documented_examples() {
        round_trips::<InitializeRequest>(&json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "auth": {"terminal": true},
                "fs": {"readTextFile": true, "writeTextFile": true},
                "terminal": true
            },
            "clientInfo": {"name": "my-client", "title": "My Client", "version": "1.0.0"}
        }));
        round_trips::<InitializeResponse>(&json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": {"image": true, "audio": true, "embeddedContext": true},
                "mcpCapabilities": {"http": true, "sse": true}
            },
            "agentInfo": {"name": "my-agent", "title": "My Agent", "version": "1.0.0"},
            "authMethods": []
        }));
        // Unknown fields and `_meta` are ignored on input.
        let read: InitializeRequest = serde_json::from_value(json!({
            "protocolVersion": 1, "_meta": {"x": 1}, "somethingNew": true
        }))
        .unwrap();
        assert_eq!(read.protocol_version, 1);
        // A version that is no u16 does not read.
        for bad in [json!("1"), json!(-1), json!(1.5), json!(65536)] {
            assert!(
                serde_json::from_value::<InitializeRequest>(json!({"protocolVersion": bad}))
                    .is_err()
            );
        }
    }

    #[test]
    fn session_setup_round_trips_the_documented_examples() {
        round_trips::<NewSessionRequest>(&json!({
            "cwd": "/home/user/project",
            "mcpServers": [{"name": "filesystem", "command": "/path/to/mcp-server", "args": ["--stdio"], "env": []}]
        }));
        round_trips::<NewSessionResponse>(&json!({"sessionId": "sess_abc123def456"}));
        let null: NewSessionRequest =
            serde_json::from_value(json!({"cwd": "/w", "mcpServers": null})).unwrap();
        assert!(null.mcp_servers.is_empty());
        round_trips::<AuthenticateRequest>(&json!({"methodId": "agent"}));
    }

    #[test]
    fn a_prompt_and_its_content_round_trip_the_documented_examples() {
        round_trips::<PromptRequest>(&json!({
            "sessionId": "sess_abc123def456",
            "prompt": [
                {"type": "text", "text": "Can you analyze this code for potential issues?"},
                {"type": "resource", "resource": {
                    "uri": "file:///home/user/project/main.py",
                    "mimeType": "text/x-python",
                    "text": "def process_data(items):\n    for item in items:\n        print(item)"
                }}
            ]
        }));
        round_trips::<ContentBlock>(
            &json!({"type": "resource_link", "uri": "file:///a/b.rs", "name": "b.rs"}),
        );
        round_trips::<ContentBlock>(
            &json!({"type": "image", "data": "AAAA", "mimeType": "image/png"}),
        );
        round_trips::<ContentBlock>(
            &json!({"type": "resource", "resource": {"uri": "file:///x", "blob": "AAAA"}}),
        );
        let unknown: ContentBlock =
            serde_json::from_value(json!({"type": "hologram", "x": 1})).unwrap();
        assert_eq!(unknown, ContentBlock::Unknown);
        round_trips::<PromptResponse>(&json!({"stopReason": "end_turn"}));
        for reason in ["max_tokens", "max_turn_requests", "refusal", "cancelled"] {
            round_trips::<PromptResponse>(&json!({"stopReason": reason}));
        }
        round_trips::<CancelNotification>(&json!({"sessionId": "sess_abc123def456"}));
        round_trips::<CancelRequestNotification>(&json!({"requestId": 2}));
    }

    #[test]
    fn updates_round_trip_the_documented_examples() {
        round_trips::<SessionNotification>(&json!({
            "sessionId": "sess_abc123def456",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": "msg_agent_c42b9",
                "content": {"type": "text", "text": "I'll analyze your code for potential issues. Let me examine it..."}
            }
        }));
        round_trips::<SessionUpdate>(&json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "hmm"}
        }));
        round_trips::<SessionUpdate>(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_001",
            "title": "Reading configuration file",
            "name": "read_file",
            "kind": "read",
            "status": "pending"
        }));
        round_trips::<SessionUpdate>(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_001",
            "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": "Found 3 configuration files..."}}]
        }));
        round_trips::<ToolCallLocation>(
            &json!({"path": "/home/user/project/src/main.py", "line": 42}),
        );
    }

    #[test]
    fn a_permission_question_and_its_answers_round_trip_the_documented_examples() {
        round_trips::<RequestPermissionRequest>(&json!({
            "sessionId": "sess_abc123def456",
            "toolCall": {"toolCallId": "call_001"},
            "options": [
                {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"}
            ]
        }));
        round_trips::<RequestPermissionResponse>(
            &json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}),
        );
        round_trips::<RequestPermissionResponse>(&json!({"outcome": {"outcome": "cancelled"}}));
        for kind in ["allow_always", "reject_always"] {
            round_trips::<PermissionOption>(&json!({"optionId": "x", "name": "X", "kind": kind}));
        }
    }
}
