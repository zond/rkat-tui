//! MCP servers read from the JSON files other coding tools keep them in.
//!
//! Two settings name the files (both of the user's own layers only, a
//! project's `.rkat/tui.toml` may set neither):
//!
//! - `mcp.files`: files the user lists, each one the user's own (no trust
//!   question). A file inside the workspace is skipped (the project's file
//!   would count as the user's): `mcp.project_files` reads those.
//! - `mcp.project_files`: the project's `.mcp.json`, `.cursor/mcp.json` and
//!   `.vscode/mcp.json` ([`PROJECT_FILES`], in that order). They run
//!   commands the project chose, so each is a project input
//!   ([`super::project_trust::ProjectInputs`]): read once, judged on those
//!   bytes, and its servers start only while `/trust` holds its digest (or
//!   under `--trust-project`).
//!
//! A file's format is told from its content, not its name: a top-level
//! `mcpServers` object (Claude Code, Cursor and most others) or a top-level
//! `servers` object (VS Code). A file that also holds a `projects` object
//! with an entry for the workspace's absolute path holding `mcpServers`
//! (the shape of `~/.claude.json`) gives those too, after its top-level
//! ones. Nothing else of a file is read, kept or shown: the reader skips
//! every other key unparsed ([`entries_from`]).
//!
//! Each entry becomes the server an `mcp.toml` `[[servers]]` entry gives
//! ([`convert`]: stdio `command`, `args`, `env`, `cwd`; HTTP `url`,
//! `headers`), checked as the engine checks one (its working directory).
//! The transport is `type` (`stdio`; `http` or `streamable-http`; `sse`,
//! which the engine speaks), or, without one, `command` (stdio) or `url`
//! (streamable HTTP). An entry the engine cannot run, or that needs what
//! rkat-tui does not do (a `ws` server, a `headersHelper` command, an
//! `envFile`, OAuth client settings, a sandbox, an `${input:…}` prompt),
//! is left out with a notice naming the server and why.
//!
//! Variables are expanded from the daemon's environment in `command`,
//! `args`, `env`, `cwd`, `url` and `headers` ([`expand`]): Claude Code's
//! `${VAR}` and `${VAR:-default}`, and the editors' `${env:VAR}`,
//! `${userHome}`, `${workspaceFolder}`, `${workspaceFolderBasename}`,
//! `${pathSeparator}` and `${/}`. A variable that is not set (with no
//! default) leaves its server out with a notice naming the field and the
//! variable, never a value.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use meerkat_core::McpServerConfig;
use meerkat_core::mcp_config::{McpTransportConfig, is_env_var_name};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value};

use super::project_trust::{ProjectInputs, ProjectMcp, Refused};
use crate::daemon::protocol::McpSource;

/// The project's MCP files `mcp.project_files` reads, workspace-relative,
/// in the order their servers take a shared name.
pub const PROJECT_FILES: [&str; 3] = [".mcp.json", ".cursor/mcp.json", ".vscode/mcp.json"];

/// The project's MCP files of `workspace` ([`PROJECT_FILES`]).
#[must_use]
pub fn project_files(workspace: &Path) -> [PathBuf; 3] {
    PROJECT_FILES.map(|file| workspace.join(file))
}

/// Variables whose values Claude Code never sends to a remote MCP server
/// (it reads them as empty in a `url` or `headers`): the provider's keys.
/// [`Context::llm_keys`] adds every other LLM key this daemon knows of.
const PROVIDER_KEYS: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// What the expansion reads: the workspace, the user's home and the
/// daemon's environment.
pub struct Context<'a> {
    pub workspace: &'a Path,
    /// `${userHome}` (`None`: a file that names it leaves its server out).
    pub home: Option<&'a Path>,
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The names of the variables holding this daemon's LLM keys: the
    /// built-in providers' as the engine names them
    /// ([`super::credentials::builtin_key_variables`]) and every
    /// configured endpoint's `api_key_env` in force. Names, never values:
    /// a remote field (`url`, `headers`) naming one leaves its server out,
    /// whatever file it came from; a stdio field may (a local server
    /// inherits the daemon's whole environment anyway).
    pub llm_keys: &'a [String],
    /// `mcp.oauth_servers`: the imported HTTP/SSE servers marked for an
    /// OAuth login, as `oauth_account_selection = "unverified"` marks an
    /// `mcp.toml` entry ([`mark_for_oauth`]).
    pub oauth_servers: &'a [String],
}

/// Mark `server` for an OAuth login as `mcp.toml`'s
/// `oauth_account_selection = "unverified"` does: whether it was marked
/// (an HTTP or SSE server); a stdio server has no login and stays as it
/// is. An existing mark is kept.
pub fn mark_for_oauth(server: &mut McpServerConfig) -> bool {
    let McpTransportConfig::Http(http) = &mut server.transport else {
        return false;
    };
    if http.oauth_account.is_none() && http.oauth_account_selection.is_none() {
        http.oauth_account_selection =
            Some(meerkat_core::mcp_config::McpOAuthAccountSelection::Unverified);
    }
    true
}

/// Why a whole file gives no server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRefusal {
    /// It is not JSON: where and what kind of error (never its text).
    NotJson { line: usize, column: usize },
    /// Neither `mcpServers` nor `servers` is an object at its top.
    NoServers,
}

impl fmt::Display for FileRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotJson { line, column } => write!(
                f,
                "it does not read as a JSON object (line {line}, column {column}); an MCP file is one, with a top-level `mcpServers` or `servers` object"
            ),
            Self::NoServers => f.write_str(
                "it has no top-level `mcpServers` object (Claude Code, Cursor) or `servers` object (VS Code), which are what is read",
            ),
        }
    }
}

/// One server entry of a file, as written.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub value: Value,
}

/// The keys of a file's top that are read; everything else is skipped
/// unparsed.
#[derive(Default)]
struct Doc {
    mcp_servers: Option<Value>,
    servers: Option<Value>,
    /// The `mcpServers` of the workspace's entry in `projects`.
    project: Option<Value>,
}

/// The visitor of a file's top object, keeping only [`Doc`]'s keys.
struct DocVisitor<'a> {
    workspace: &'a str,
}

impl<'de> Visitor<'de> for DocVisitor<'_> {
    type Value = Doc;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Doc, A::Error> {
        let mut doc = Doc::default();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "mcpServers" => doc.mcp_servers = Some(map.next_value()?),
                "servers" => doc.servers = Some(map.next_value()?),
                "projects" => {
                    doc.project = map.next_value_seed(ProjectsSeed {
                        workspace: self.workspace,
                    })?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(doc)
    }
}

/// `projects`: only the workspace's entry is read, and of it only
/// `mcpServers`; anything that is not an object reads as none.
struct ProjectsSeed<'a> {
    workspace: &'a str,
}

impl<'de> DeserializeSeed<'de> for ProjectsSeed<'_> {
    type Value = Option<Value>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ProjectsSeed<'_> {
    type Value = Option<Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == self.workspace {
                found = map.next_value_seed(OneKeySeed("mcpServers"))?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}

/// One key of an object, everything else skipped; anything that is not an
/// object reads as none.
struct OneKeySeed(&'static str);

impl<'de> DeserializeSeed<'de> for OneKeySeed {
    type Value = Option<Value>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for OneKeySeed {
    type Value = Option<Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == self.0 {
                found = Some(map.next_value()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}

/// The server entries of a whole file read through `deserializer` (the
/// rest of the input must be blank), for the workspace `workspace`: the
/// top-level `mcpServers` (or `servers`), then the workspace's entry of
/// `projects`. Nothing else is parsed.
fn entries_from<'de, R>(
    mut deserializer: serde_json::Deserializer<R>,
    workspace: &Path,
) -> Result<Vec<Entry>, FileRefusal>
where
    R: serde_json::de::Read<'de>,
{
    let not_json = |err: serde_json::Error| FileRefusal::NotJson {
        line: err.line(),
        column: err.column(),
    };
    let workspace = workspace.to_string_lossy();
    let doc = serde::Deserializer::deserialize_map(
        &mut deserializer,
        DocVisitor {
            workspace: &workspace,
        },
    )
    .map_err(not_json)?;
    deserializer.end().map_err(not_json)?;
    let object = |value: Option<Value>| match value {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    };
    let top = object(doc.mcp_servers).or_else(|| object(doc.servers));
    let project = object(doc.project);
    if top.is_none() && project.is_none() {
        return Err(FileRefusal::NoServers);
    }
    let listed = |map: Map<String, Value>| {
        map.into_iter()
            .map(|(name, value)| Entry { name, value })
            .collect::<Vec<_>>()
    };
    let mut entries = top.map(listed).unwrap_or_default();
    entries.extend(project.map(listed).unwrap_or_default());
    Ok(entries)
}

/// The server entries of a file's `bytes` ([`entries_from`]).
///
/// # Errors
///
/// [`FileRefusal`] when it is not JSON or has no servers object.
pub fn entries(bytes: &[u8], workspace: &Path) -> Result<Vec<Entry>, FileRefusal> {
    entries_from(serde_json::Deserializer::from_slice(bytes), workspace)
}

/// The server entries of the file at `path`, read as a stream (a large
/// `~/.claude.json` is never held whole). `Err` with what to say.
fn read_entries(path: &Path, workspace: &Path) -> Result<Vec<Entry>, String> {
    let file = std::fs::File::open(path).map_err(|err| format!("it cannot be read ({err})"))?;
    entries_from(
        serde_json::Deserializer::from_reader(std::io::BufReader::new(file)),
        workspace,
    )
    .map_err(|why| why.to_string())
}

/// The transport an entry asks for.
enum Transport {
    Stdio,
    Http,
    Sse,
}

/// A string field's text (`None`: absent).
fn text_field(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("its `{key}` is not a string")),
    }
}

/// A map field (`env`, `headers`) as strings: numbers and booleans as
/// written, `null` refused (rkat-tui cannot unset an inherited variable).
fn map_field(obj: &Map<String, Value>, key: &str) -> Result<HashMap<String, String>, String> {
    let Some(value) = obj.get(key) else {
        return Ok(HashMap::new());
    };
    let Value::Object(map) = value else {
        return Err(format!("its `{key}` is not an object"));
    };
    map.iter()
        .map(|(name, value)| {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => number.to_string(),
                Value::Bool(flag) => flag.to_string(),
                Value::Null => {
                    return Err(format!(
                        "its `{key}.{name}` is null, which rkat-tui cannot do (it does not unset a variable); remove it or give a value"
                    ));
                }
                _ => return Err(format!("its `{key}.{name}` is not a string")),
            };
            Ok((name.clone(), text))
        })
        .collect()
}

/// `args`: strings (a number as written).
fn args_field(obj: &Map<String, Value>) -> Result<Vec<String>, String> {
    let Some(value) = obj.get("args") else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err("its `args` is not a list".to_string());
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::String(text) => Ok(text.clone()),
            Value::Number(number) => Ok(number.to_string()),
            _ => Err(format!("its `args[{index}]` is not a string")),
        })
        .collect()
}

/// Why an entry asking for what rkat-tui does not do is left out.
fn unsupported(obj: &Map<String, Value>) -> Option<&'static str> {
    if obj.contains_key("headersHelper") {
        return Some(
            "it has a `headersHelper` command, which rkat-tui does not run; give the headers in `headers` (with `${VAR}` from the environment) or add the server to ~/.rkat/mcp.toml",
        );
    }
    if obj.contains_key("envFile") {
        return Some(
            "it has an `envFile`, which rkat-tui does not read; give the variables in `env` (with `${VAR}` from the environment)",
        );
    }
    if obj.contains_key("oauth") || obj.contains_key("auth") {
        return Some(
            "it has OAuth client settings, which rkat-tui cannot carry over; add the server to ~/.rkat/mcp.toml marked for OAuth (oauth_account_selection) and log in with /mcp login",
        );
    }
    if obj
        .get("sandboxEnabled")
        .is_some_and(|v| v != &Value::Bool(false))
        || obj.contains_key("sandbox")
    {
        return Some(
            "it asks to run in its editor's sandbox, which rkat-tui does not provide (a local server runs with your privileges); add it to ~/.rkat/mcp.toml if it may run unsandboxed",
        );
    }
    None
}

/// The server `entry` describes, expanded with `context` (`None`: as
/// written, for a file that is not trusted and so never expanded).
///
/// # Errors
///
/// Why it is left out, naming fields and variables, never a value.
pub fn convert(entry: &Entry, context: Option<&Context<'_>>) -> Result<McpServerConfig, String> {
    let Value::Object(obj) = &entry.value else {
        return Err("its entry is not an object".to_string());
    };
    if entry.name.trim().is_empty() {
        return Err("its name is empty".to_string());
    }
    if let Some(why) = unsupported(obj) {
        return Err(why.to_string());
    }
    let has_command = obj.contains_key("command");
    let has_url = obj.contains_key("url");
    let transport = match text_field(obj, "type")?.as_deref() {
        Some("stdio") => Transport::Stdio,
        Some("http" | "streamable-http" | "streamableHttp") => Transport::Http,
        Some("sse") => Transport::Sse,
        Some("ws") => {
            return Err(
                "it is a WebSocket (`ws`) server, which the engine does not speak (stdio, streamable HTTP and SSE only)"
                    .to_string(),
            );
        }
        Some(other) => {
            return Err(format!(
                "its type `{}` is not one rkat-tui knows (stdio, http, sse)",
                crate::text::prefix(other, 40)
            ));
        }
        None if has_command && !has_url => Transport::Stdio,
        None if has_url && !has_command => Transport::Http,
        None if has_url => {
            return Err(
                "it has both `command` and `url` and no `type` to say which it is".to_string(),
            );
        }
        None => return Err("it has neither `command` nor `url`".to_string()),
    };
    let expand_one = |text: &str, field: &str, remote: bool| match context {
        Some(context) => expand(text, field, remote, context),
        None => Ok(text.to_string()),
    };
    let expand_map = |map: HashMap<String, String>, field: &str, remote: bool| {
        let mut sorted: Vec<(String, String)> = map.into_iter().collect();
        sorted.sort();
        sorted
            .into_iter()
            .map(|(key, value)| {
                expand_one(&value, &format!("{field}.{key}"), remote).map(|value| (key, value))
            })
            .collect::<Result<HashMap<_, _>, _>>()
    };
    let server = match transport {
        Transport::Stdio => {
            let Some(command) = text_field(obj, "command")? else {
                return Err("it is a stdio server with no `command`".to_string());
            };
            let command = expand_one(&command, "command", false)?;
            let args = args_field(obj)?
                .iter()
                .enumerate()
                .map(|(index, arg)| expand_one(arg, &format!("args[{index}]"), false))
                .collect::<Result<Vec<_>, _>>()?;
            let env = expand_map(map_field(obj, "env")?, "env", false)?;
            let mut server = McpServerConfig::stdio(entry.name.clone(), command, args, env);
            if let Some(cwd) = text_field(obj, "cwd")? {
                let cwd = expand_one(&cwd, "cwd", false)?;
                if let McpTransportConfig::Stdio(stdio) = &mut server.transport {
                    stdio.cwd = Some(cwd);
                }
            }
            server
        }
        Transport::Http | Transport::Sse => {
            let Some(url) = text_field(obj, "url")? else {
                return Err("it is an HTTP server with no `url`".to_string());
            };
            let url = expand_one(&url, "url", true)?;
            let headers = expand_map(map_field(obj, "headers")?, "headers", true)?;
            if matches!(transport, Transport::Sse) {
                McpServerConfig::sse(entry.name.clone(), url, headers)
            } else {
                McpServerConfig::streamable_http(entry.name.clone(), url, headers)
            }
        }
    };
    // Checked as an `mcp.toml` server is, once expanded (a definition
    // shown as written may name its directory with a variable).
    if context.is_some() {
        server.validate_access().map_err(|err| err.to_string())?;
        server.validate_cwd().map_err(|err| err.to_string())?;
    }
    Ok(server)
}

/// `text` (the field `field`, `remote` for a `url` or header) with its
/// variables expanded from `context`.
///
/// # Errors
///
/// Why not, naming the field and the variable, never a value.
pub fn expand(
    text: &str,
    field: &str,
    remote: bool,
    context: &Context<'_>,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return Err(format!("its `{field}` has a `${{` with no closing `}}`"));
        };
        let inner = &after[..end];
        out.push_str(&variable(inner, field, remote, context)?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The value of the variable `inner` (what is between `${` and `}`).
fn variable(
    inner: &str,
    field: &str,
    remote: bool,
    context: &Context<'_>,
) -> Result<String, String> {
    let lookup = |name: &str| -> Result<Option<String>, String> {
        if remote
            && (PROVIDER_KEYS.contains(&name) || context.llm_keys.iter().any(|key| key == name))
        {
            return Err(format!(
                "its `{field}` names `{name}`, an LLM provider key rkat-tui never sends to an MCP server; the server needs a credential of its own (put it in another variable)"
            ));
        }
        Ok((context.env)(name))
    };
    let unset = |name: &str| {
        format!(
            "its `{field}` names the environment variable `{name}`, which is not set; set it where the daemon starts, or give a default (`${{{name}:-…}}`)"
        )
    };
    match inner {
        "userHome" => {
            return context
                .home
                .map(|home| home.display().to_string())
                .ok_or_else(|| {
                    format!("its `{field}` names `${{userHome}}`, and there is no home directory")
                });
        }
        "workspaceFolder" => return Ok(context.workspace.display().to_string()),
        "workspaceFolderBasename" => {
            return Ok(context
                .workspace
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default());
        }
        "pathSeparator" | "/" => return Ok(std::path::MAIN_SEPARATOR.to_string()),
        _ => {}
    }
    if let Some(name) = inner.strip_prefix("env:") {
        if !is_env_var_name(name) {
            return Err(format!(
                "its `{field}` has `${{env:…}}` with no variable name"
            ));
        }
        return lookup(name)?.ok_or_else(|| unset(name));
    }
    if inner.starts_with("input:") {
        return Err(format!(
            "its `{field}` asks for an input (`${{input:…}}`), which rkat-tui cannot prompt for; put the value in the daemon's environment and write `${{env:NAME}}`"
        ));
    }
    if let Some((name, default)) = inner.split_once(":-")
        && is_env_var_name(name)
    {
        // Set to the empty string counts as set (as Claude Code reads it).
        return Ok(lookup(name)?.unwrap_or_else(|| default.to_string()));
    }
    if is_env_var_name(inner) {
        return lookup(inner)?.ok_or_else(|| unset(inner));
    }
    let shown = if inner.len() <= 40
        && inner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_:.-".contains(c))
    {
        format!("`${{{inner}}}`")
    } else {
        "a `${…}`".to_string()
    };
    Err(format!(
        "its `{field}` has {shown}, which is not a variable rkat-tui expands (`${{VAR}}`, `${{VAR:-default}}`, `${{env:VAR}}`, `${{userHome}}`, `${{workspaceFolder}}`)"
    ))
}

/// What the imports add to the MCP set, and what to say about them.
#[derive(Debug, Default)]
pub struct Imports {
    /// The servers that start, each with its file, highest precedence first.
    pub servers: Vec<(McpServerConfig, McpSource)>,
    /// The servers of an untrusted project file, which do not start.
    pub refused: Vec<Refused>,
    /// Those servers as written (`/mcp` lists them).
    pub untrusted: Vec<(McpServerConfig, McpSource)>,
    /// Start-up notices: files skipped, servers left out, project servers
    /// that start.
    pub notices: Vec<String>,
}

/// Whether `path` lies in `workspace`, as written or once resolved.
fn inside(path: &Path, workspace: &Path) -> bool {
    if path.starts_with(workspace) {
        return true;
    }
    let canonical_ws = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    std::fs::canonicalize(path).is_ok_and(|resolved| resolved.starts_with(&canonical_ws))
}

impl Imports {
    /// Take the entries of `file` (its source `source`): each converted
    /// alone, a name taken already (by an earlier entry or `taken`) left
    /// out with a notice.
    fn take(
        &mut self,
        entries: Vec<Entry>,
        source: &McpSource,
        context: &Context<'_>,
        taken: &mut BTreeSet<String>,
    ) {
        for entry in entries {
            if taken.contains(&entry.name) {
                self.notices.push(format!(
                    "MCP server `{}` of {} is left out: a server of that name comes from a source that wins over it",
                    entry.name,
                    source.words()
                ));
                continue;
            }
            match convert(&entry, Some(context)) {
                Ok(mut server) => {
                    if context.oauth_servers.contains(&entry.name) && !mark_for_oauth(&mut server) {
                        self.notices.push(format!(
                            "mcp.oauth_servers names `{}` of {}, a local (stdio) server: it has no login, so the entry is ignored; remove it from mcp.oauth_servers",
                            entry.name,
                            source.words()
                        ));
                    }
                    taken.insert(entry.name);
                    self.servers.push((server, source.clone()));
                }
                Err(why) => self.notices.push(format!(
                    "MCP server `{}` of {} is left out: {why}",
                    entry.name,
                    source.words()
                )),
            }
        }
    }
}

/// The `*.json` files directly in the shared MCP directory `dir`, in
/// file-name order (none when it is missing or unreadable: a default
/// location, not one the user named). A symlinked directory or file is
/// followed, as `<config dir>/skills/` is.
#[must_use]
pub fn shared_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json") && path.is_file())
        .collect();
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    files
}

impl Imports {
    /// Take the user's file `file` (`prefix` names its setting in a
    /// notice); `own_place`: a default location of the user's (the shared
    /// directory), which is not refused for lying in the workspace.
    fn take_file(
        &mut self,
        file: &Path,
        prefix: &str,
        own_place: bool,
        context: &Context<'_>,
        taken: &mut BTreeSet<String>,
    ) {
        let skipped = |why: &str| {
            format!(
                "{prefix}: {} is skipped ({why}); no server of it starts",
                file.display()
            )
        };
        if !own_place && inside(file, context.workspace) {
            self.notices.push(skipped(
                "it is inside this workspace, so it is the project's, not yours; mcp.project_files reads the project's .mcp.json, .cursor/mcp.json and .vscode/mcp.json while you trust them",
            ));
            return;
        }
        match std::fs::metadata(file) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.notices.push(skipped("it does not exist"));
                return;
            }
            Err(err) => {
                self.notices
                    .push(skipped(&format!("it cannot be read ({err})")));
                return;
            }
            Ok(meta) if !meta.is_file() => {
                self.notices.push(skipped("it is not a regular file"));
                return;
            }
            Ok(_) => {}
        }
        let source = McpSource::File {
            path: file.to_path_buf(),
        };
        match read_entries(file, context.workspace) {
            Ok(entries) => self.take(entries, &source, context, taken),
            Err(why) => self.notices.push(skipped(&why)),
        }
    }
}

/// The servers of the user's `files` (`mcp.files`), then of the `*.json`
/// files of the shared MCP directory `shared` (`mcp.shared`,
/// [`shared_files`]), then, while `inputs` has `mcp.project_files` on, of
/// the project's [`PROJECT_FILES`] as trusted; `taken`: the names the MCP
/// set has already (the four sources that win).
#[must_use]
pub fn import(
    files: &[PathBuf],
    shared: Option<&Path>,
    inputs: &ProjectInputs,
    context: &Context<'_>,
    taken: &BTreeSet<String>,
) -> Imports {
    let mut imports = Imports::default();
    let mut taken = taken.clone();
    for file in files {
        imports.take_file(file, "mcp.files", false, context, &mut taken);
    }
    for file in shared.map(shared_files).unwrap_or_default() {
        imports.take_file(&file, "mcp.shared", true, context, &mut taken);
    }
    if inputs.mcp_project_files_on() {
        imports.take_project_files(inputs, context, &mut taken);
    }
    for name in context.oauth_servers {
        if !imports
            .servers
            .iter()
            .any(|(server, _)| &server.name == name)
        {
            imports.notices.push(format!(
                "mcp.oauth_servers names `{name}`, which no imported MCP server has (a server of mcp.files, mcp.shared or a trusted project file of mcp.project_files): it is ignored; mark a server of an mcp.toml in its own entry"
            ));
        }
    }
    imports
}

impl Imports {
    /// The project's [`PROJECT_FILES`] as `inputs` judges them: a trusted
    /// file's servers start, an untrusted one's are named.
    fn take_project_files(
        &mut self,
        inputs: &ProjectInputs,
        context: &Context<'_>,
        taken: &mut BTreeSet<String>,
    ) {
        let imports = self;
        let mut started = Vec::new();
        for file in project_files(context.workspace) {
            let relative = file
                .strip_prefix(context.workspace)
                .unwrap_or(&file)
                .to_path_buf();
            let source = McpSource::ProjectFile { path: relative };
            match inputs.read_judged(&file) {
                ProjectMcp::Trusted(None) => {}
                ProjectMcp::Trusted(Some(bytes)) => match entries(&bytes, context.workspace) {
                    Ok(entries) => {
                        let before = imports.servers.len();
                        imports.take(entries, &source, context, taken);
                        started.extend(
                            imports.servers[before..]
                                .iter()
                                .map(|(server, _)| server.name.clone()),
                        );
                    }
                    Err(why) => imports.notices.push(format!(
                        "the project's {} is skipped ({why}); no server of it starts",
                        file.display()
                    )),
                },
                ProjectMcp::Untrusted => {
                    // Read as written, never expanded, to name what does not
                    // start; a file that cannot be read is said by its path.
                    let bytes = inputs.read_unjudged(&file);
                    let entries = bytes
                        .and_then(|bytes| entries(&bytes, context.workspace).ok())
                        .unwrap_or_default();
                    if entries.is_empty() {
                        imports.refused.push(Refused {
                            file: file.clone(),
                            what: "its MCP servers".to_string(),
                        });
                    }
                    for entry in entries {
                        imports
                            .refused
                            .push(Refused::mcp_server(&file, &entry.name));
                        if let Ok(server) = convert(&entry, None) {
                            imports.untrusted.push((server, source.clone()));
                        }
                    }
                }
            }
        }
        if !started.is_empty() {
            imports.notices.push(format!(
            "MCP servers from the project's .mcp.json, .cursor/mcp.json or .vscode/mcp.json start with your privileges: {}",
            started.join(", ")
        ));
        }
    }
}

#[cfg(test)]
#[path = "mcp_import_tests.rs"]
mod tests;
