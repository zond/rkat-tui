//! JSON-RPC 2.0 over the ACP line transport ([`super::wire`]).
//!
//! [`Rpc::next`] yields the editor's requests and notifications in the
//! order they came, after handling what needs no handler: a line that is
//! not JSON is answered `-32700` (`id: null`); a batch (an array, which
//! ACP does not use) or an object that is no valid message `-32600`; an
//! answer to one of this agent's requests goes to its waiter, and one to
//! an id it never sent is dropped with a line on standard error. Every
//! frame this side writes goes through one ordered channel ([`Peer`]) to
//! standard output, so a turn's updates always precede its answer.
//! [`Peer::request`] sends a request under a fresh numeric id;
//! [`Peer::withdraw`] asks the editor to cancel one (`$/cancel_request`).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// JSON-RPC's and ACP's error codes this agent answers with.
pub mod code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// ACP: the resource (a session) named does not exist.
    pub const RESOURCE_NOT_FOUND: i64 = -32002;
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    #[must_use]
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    #[must_use]
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(code::INVALID_PARAMS, message)
    }

    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(code::INTERNAL_ERROR, message)
    }

    /// `-32002` naming the session `id` (ACP's `session_not_found`).
    #[must_use]
    pub fn session_not_found(id: &str) -> Self {
        Self {
            code: code::RESOURCE_NOT_FOUND,
            message: format!("no session {id} in this agent"),
            data: Some(json!({ "sessionId": id })),
        }
    }

    fn to_json(&self) -> Value {
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(data) = &self.data {
            error["data"] = data.clone();
        }
        error
    }

    fn of(value: &Value) -> Self {
        Self {
            code: value.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            data: value.get("data").cloned(),
        }
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

/// What the editor sent that a handler takes.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A request: answer it with [`Peer::respond`] under its `id`.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

/// One line, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Incoming(Incoming),
    /// An answer to request `id` of this side's.
    Answer {
        id: Value,
        result: Result<Value, RpcError>,
    },
    /// Answer this at once (`id` is `null` when the line named none that
    /// can be used).
    Refuse {
        id: Value,
        error: RpcError,
    },
    /// A malformed notification, or an answer with no usable id: ignored.
    Ignore,
}

/// Whether `id` is one a request may carry (a string or a number).
fn usable_id(id: &Value) -> bool {
    id.is_string() || id.is_number()
}

/// What `line` is.
#[must_use]
pub fn read_frame(line: &str) -> Frame {
    let invalid = |id: Value, why: &str| Frame::Refuse {
        id,
        error: RpcError::new(code::INVALID_REQUEST, format!("Invalid request: {why}")),
    };
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(_) => {
            return Frame::Refuse {
                id: Value::Null,
                error: RpcError::new(code::PARSE_ERROR, "Parse error"),
            };
        }
    };
    let Value::Object(object) = value else {
        let why = if value.is_array() {
            "batches are not supported"
        } else {
            "a message is a JSON object"
        };
        return invalid(Value::Null, why);
    };
    let id = object.get("id").cloned();
    let version_ok = object.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
    match (object.get("method"), id) {
        (Some(Value::String(method)), Some(id)) => {
            if !usable_id(&id) {
                return invalid(Value::Null, "the id is neither a string nor a number");
            }
            if !version_ok {
                return invalid(id, "\"jsonrpc\" must be \"2.0\"");
            }
            Frame::Incoming(Incoming::Request {
                id,
                method: method.clone(),
                params: object.get("params").cloned().unwrap_or(Value::Null),
            })
        }
        (Some(Value::String(method)), None) if version_ok => {
            Frame::Incoming(Incoming::Notification {
                method: method.clone(),
                params: object.get("params").cloned().unwrap_or(Value::Null),
            })
        }
        (Some(Value::String(_)), None) => Frame::Ignore,
        (Some(_), id) => invalid(
            id.filter(usable_id).unwrap_or(Value::Null),
            "the method is not a string",
        ),
        (None, Some(id)) if object.contains_key("result") || object.contains_key("error") => {
            let result = match object.get("error") {
                Some(error) => Err(RpcError::of(error)),
                None => Ok(object.get("result").cloned().unwrap_or(Value::Null)),
            };
            Frame::Answer { id, result }
        }
        (None, id) => invalid(
            id.filter(usable_id).unwrap_or(Value::Null),
            "it has no method",
        ),
    }
}

type Waiters = Arc<Mutex<Option<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>>;

/// Bytes serialized and queued for the editor past which the sessions
/// stop taking the daemon's events for their updates, and a history's
/// replay waits, until the editor read them. This bounds what waits for
/// the editor here as written frames; the daemon's events the sessions
/// stop taking are not bounded by it (they wait, unserialized, in the
/// client transport's unbounded channel while a live turn goes on).
pub const MAX_BACKLOG_BYTES: usize = 8 * 1024 * 1024;

/// Tests (a `test-support` build only): the variable that sets a smaller
/// bound than [`MAX_BACKLOG_BYTES`], in bytes; with it set, every wait for
/// the editor is said on standard error ([`TEST_WAIT_LINE`]).
#[cfg(any(test, feature = "test-support"))]
pub const TEST_BACKLOG_ENV: &str = "RKAT_TUI_TEST_ACP_BACKLOG";

/// Tests: the start of the line a wait for the editor writes on standard
/// error, followed by the bytes queued then.
#[cfg(any(test, feature = "test-support"))]
pub const TEST_WAIT_LINE: &str = "rkat-tui-test: waiting for the editor with queued bytes";

/// What is queued for the editor and not written yet.
#[derive(Debug)]
pub struct Backlog {
    bytes: AtomicUsize,
    drained: tokio::sync::Notify,
    /// Nothing more is written: the writer ended (the editor's end is
    /// closed) or the editor's input ended.
    closed: std::sync::atomic::AtomicBool,
    /// [`MAX_BACKLOG_BYTES`], or a test's ([`TEST_BACKLOG_ENV`]).
    bound: usize,
    /// Tests: whether each wait is said on standard error.
    #[cfg(any(test, feature = "test-support"))]
    told: bool,
}

impl Default for Backlog {
    fn default() -> Self {
        #[cfg(any(test, feature = "test-support"))]
        let test_bound = std::env::var(TEST_BACKLOG_ENV)
            .ok()
            .and_then(|bytes| bytes.parse::<usize>().ok());
        #[cfg(any(test, feature = "test-support"))]
        let bound = test_bound.unwrap_or(MAX_BACKLOG_BYTES);
        #[cfg(not(any(test, feature = "test-support")))]
        let bound = MAX_BACKLOG_BYTES;
        Self {
            bytes: AtomicUsize::new(0),
            drained: tokio::sync::Notify::new(),
            closed: std::sync::atomic::AtomicBool::new(false),
            bound,
            #[cfg(any(test, feature = "test-support"))]
            told: test_bound.is_some(),
        }
    }
}

/// How a wait for the backlog ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drained {
    /// Under the bound: more may be queued.
    Room,
    /// Nothing more reaches the editor: stop producing for it.
    Closed,
}

impl Backlog {
    /// `n` bytes were written.
    pub fn written(&self, n: usize) {
        let before = self.bytes.fetch_sub(n, Ordering::AcqRel);
        if before.saturating_sub(n) < self.bound {
            self.drained.notify_waiters();
        }
    }

    /// Nothing more will be written: every waiter is released, and none
    /// waits from now on.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.drained.notify_waiters();
    }

    /// Whether nothing more will be written.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Whether the queue is over [`MAX_BACKLOG_BYTES`] (never once closed:
    /// nobody waits for a writer that is gone).
    #[must_use]
    pub fn over(&self) -> bool {
        !self.is_closed() && self.bytes.load(Ordering::Acquire) >= self.bound
    }

    /// Until the queue is under [`MAX_BACKLOG_BYTES`], or closed.
    pub async fn drained(&self) -> Drained {
        loop {
            let notified = self.drained.notified();
            if self.is_closed() {
                return Drained::Closed;
            }
            if !self.over() {
                return Drained::Room;
            }
            #[cfg(any(test, feature = "test-support"))]
            if self.told {
                eprintln!("{TEST_WAIT_LINE} {}", self.bytes.load(Ordering::Acquire));
            }
            notified.await;
        }
    }
}

/// The editor's end of the connection: where frames are written, and the
/// requests of this side waiting for an answer.
#[derive(Clone, Debug)]
pub struct Peer {
    out: mpsc::UnboundedSender<String>,
    waiters: Waiters,
    next: Arc<AtomicU64>,
    backlog: Arc<Backlog>,
}

/// Why a request of this side got no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("the editor answered with an error: {0}")]
    Answered(RpcError),
    #[error("the connection to the editor ended before its answer")]
    Closed,
}

impl std::error::Error for RpcError {}

impl Peer {
    fn write(&self, frame: &Value) {
        let line = frame.to_string();
        let len = line.len();
        // A closed connection takes nothing more; its end is handled where
        // it is read.
        // Counted before it is queued: the writer takes it off once written.
        self.backlog.bytes.fetch_add(len, Ordering::AcqRel);
        if self.out.send(line).is_err() {
            self.backlog.bytes.fetch_sub(len, Ordering::AcqRel);
        }
    }

    /// What is queued for the editor ([`Backlog`]).
    #[must_use]
    pub fn backlog(&self) -> Arc<Backlog> {
        Arc::clone(&self.backlog)
    }

    /// Send the notification `method`.
    pub fn notify(&self, method: &str, params: &impl Serialize) {
        match serde_json::to_value(params) {
            Ok(params) => {
                self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
            }
            Err(err) => tracing::error!(error = %err, method, "a notification did not serialize"),
        }
    }

    /// Answer request `id` with `result`.
    pub fn respond(&self, id: &Value, result: Result<Value, RpcError>) {
        let frame = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error.to_json()}),
        };
        self.write(&frame);
    }

    /// Answer request `id` with `result` serialized.
    pub fn respond_with(&self, id: &Value, result: Result<impl Serialize, RpcError>) {
        let result = result.and_then(|result| {
            serde_json::to_value(result).map_err(|err| RpcError::internal(err.to_string()))
        });
        self.respond(id, result);
    }

    /// Send the request `method`: its id, and where its answer comes.
    pub fn request(
        &self,
        method: &str,
        params: &impl Serialize,
    ) -> (u64, oneshot::Receiver<Result<Value, RpcError>>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let params = match serde_json::to_value(params) {
            Ok(params) => params,
            Err(err) => {
                let _ = tx.send(Err(RpcError::internal(err.to_string())));
                return (id, rx);
            }
        };
        match self.waiters.lock().as_mut() {
            Some(waiters) => {
                waiters.insert(id, tx);
            }
            // Closed: the receiver ends with the sender dropped.
            None => return (id, rx),
        }
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        (id, rx)
    }

    /// Ask the editor to cancel request `id` (`$/cancel_request`); its
    /// answer still comes.
    pub fn withdraw(&self, id: u64) {
        self.notify(
            super::schema::method::CANCEL_REQUEST,
            &super::schema::CancelRequestNotification {
                request_id: Value::from(id),
            },
        );
    }

    /// Fail every request waiting for an answer, and refuse new ones (the
    /// connection ended).
    fn close(&self) {
        self.waiters.lock().take();
    }

    /// Route an answer to its waiter; `false` for an id this side never
    /// sent (or one already answered).
    fn answered(&self, id: &Value, result: Result<Value, RpcError>) -> bool {
        let waiter = id
            .as_u64()
            .and_then(|id| self.waiters.lock().as_mut().and_then(|w| w.remove(&id)));
        match waiter {
            Some(waiter) => {
                let _ = waiter.send(result);
                true
            }
            None => false,
        }
    }
}

/// Wait for the answer `rx` of a request.
///
/// # Errors
///
/// [`RequestError`] for an error answer or a connection that ended.
pub async fn answer(rx: oneshot::Receiver<Result<Value, RpcError>>) -> Result<Value, RequestError> {
    match rx.await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(RequestError::Answered(error)),
        Err(_) => Err(RequestError::Closed),
    }
}

/// The connection's reading end.
pub struct Rpc {
    lines: std::pin::Pin<Box<dyn futures::Stream<Item = std::io::Result<String>> + Send>>,
    peer: Peer,
}

impl Rpc {
    /// The connection over the incoming `lines`, writing every frame to
    /// `out` in the order it is sent.
    pub fn new(
        lines: impl futures::Stream<Item = std::io::Result<String>> + Send + 'static,
        out: mpsc::UnboundedSender<String>,
    ) -> Self {
        Self {
            lines: Box::pin(lines),
            peer: Peer {
                out,
                waiters: Arc::new(Mutex::new(Some(HashMap::new()))),
                next: Arc::new(AtomicU64::new(1)),
                backlog: Arc::new(Backlog::default()),
            },
        }
    }

    /// Where to write.
    #[must_use]
    pub fn peer(&self) -> Peer {
        self.peer.clone()
    }

    /// The editor's next request or notification; `None` at the end of
    /// its input (`Err` for a read error), when every request of this side
    /// still waiting fails.
    ///
    /// # Errors
    ///
    /// The read error that ended the input.
    pub async fn next(&mut self) -> Result<Option<Incoming>, std::io::Error> {
        use futures::StreamExt as _;
        loop {
            let line = match self.lines.next().await {
                Some(Ok(line)) => line,
                Some(Err(err)) => {
                    self.peer.close();
                    return Err(err);
                }
                None => {
                    self.peer.close();
                    return Ok(None);
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            match read_frame(&line) {
                Frame::Incoming(incoming) => return Ok(Some(incoming)),
                Frame::Answer { id, result } => {
                    if !self.peer.answered(&id, result) {
                        eprintln!(
                            "rkat-tui: the editor answered request {id}, which this agent did not send (or was answered already); ignored"
                        );
                    }
                }
                Frame::Refuse { id, error } => self.peer.respond(&id, Err(error)),
                Frame::Ignore => {}
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// An `Rpc` over `input` (bytes, as standard input would give them),
    /// and what it writes.
    fn over(input: &'static [u8]) -> (Rpc, mpsc::UnboundedReceiver<String>) {
        let (out, written) = mpsc::unbounded_channel();
        let mut reader = std::io::BufReader::new(input);
        let mut lines = Vec::new();
        while let Some(line) =
            super::super::wire::read_frame(&mut reader, super::super::wire::MAX_FRAME_BYTES)
                .unwrap()
        {
            lines.push(Ok(line));
        }
        (Rpc::new(futures::stream::iter(lines), out), written)
    }

    fn written(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(line) = rx.try_recv() {
            out.push(serde_json::from_str(&line).unwrap());
        }
        out
    }

    /// Requests and notifications reach the handler in order; malformed
    /// JSON is `-32700` with a null id, a batch and a message without a
    /// method `-32600`; a notification without `jsonrpc` is ignored.
    #[tokio::test]
    async fn requests_reach_the_handler_and_malformed_lines_are_answered() {
        let (mut rpc, mut out) = over(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n\
              {not json\n\
              [{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"x\"}]\n\
              {\"jsonrpc\":\"2.0\",\"id\":3}\n\
              {\"id\":4,\"method\":\"x\"}\n\
              {\"id\":{\"a\":1},\"method\":\"x\",\"jsonrpc\":\"2.0\"}\n\
              {\"method\":\"session/cancel\",\"params\":{}}\n\
              \n\
              {\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"s\"}}\n",
        );
        assert_eq!(
            rpc.next().await.unwrap(),
            Some(Incoming::Request {
                id: json!(1),
                method: "initialize".into(),
                params: json!({"protocolVersion": 1}),
            })
        );
        assert_eq!(
            rpc.next().await.unwrap(),
            Some(Incoming::Notification {
                method: "session/cancel".into(),
                params: json!({"sessionId": "s"}),
            })
        );
        assert_eq!(rpc.next().await.unwrap(), None);
        let refusals = written(&mut out);
        let codes: Vec<(Value, i64)> = refusals
            .iter()
            .map(|f| (f["id"].clone(), f["error"]["code"].as_i64().unwrap()))
            .collect();
        assert_eq!(
            codes,
            [
                (Value::Null, code::PARSE_ERROR),
                (Value::Null, code::INVALID_REQUEST),
                (json!(3), code::INVALID_REQUEST),
                (json!(4), code::INVALID_REQUEST),
                (Value::Null, code::INVALID_REQUEST),
            ]
        );
        assert!(refusals.iter().all(|f| f["jsonrpc"] == "2.0"));
        // The parse error does not echo the line.
        assert!(!refusals[0].to_string().contains("not json"));
    }

    /// A request of this side gets its answer by id; an answer to an id
    /// never sent is dropped; withdrawing sends `$/cancel_request`; the
    /// input's end fails what still waits.
    #[tokio::test]
    async fn requests_of_this_side_are_answered_by_id_and_can_be_withdrawn() {
        let (mut rpc, mut out) = over(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"outcome\":{\"outcome\":\"cancelled\"}}}\n\
              {\"jsonrpc\":\"2.0\",\"id\":77,\"result\":{}}\n\
              {\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32800,\"message\":\"Request cancelled\"}}\n",
        );
        let peer = rpc.peer();
        let (first, first_rx) = peer.request("session/request_permission", &json!({"a": 1}));
        let (second, second_rx) = peer.request("session/request_permission", &json!({"b": 2}));
        let (third, third_rx) = peer.request("session/request_permission", &json!({"c": 3}));
        assert_eq!((first, second, third), (1, 2, 3));
        peer.withdraw(second);
        assert_eq!(rpc.next().await.unwrap(), None);
        assert_eq!(
            answer(first_rx).await.unwrap(),
            json!({"outcome": {"outcome": "cancelled"}})
        );
        assert!(matches!(
            answer(second_rx).await,
            Err(RequestError::Answered(RpcError { code: -32800, .. }))
        ));
        assert_eq!(answer(third_rx).await, Err(RequestError::Closed));
        let sent = written(&mut out);
        assert_eq!(sent[0]["method"], "session/request_permission");
        assert_eq!(sent[0]["id"], 1);
        assert_eq!(
            sent[3],
            json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": 2}})
        );
        // After the end, a request fails at once.
        let (_, late) = peer.request("x", &json!({}));
        assert_eq!(answer(late).await, Err(RequestError::Closed));
    }

    /// Answers carry the request's own id, a result or an error object
    /// with its code, message and data.
    #[test]
    fn answers_carry_the_request_id_and_the_error_object() {
        let (out, mut rx) = mpsc::unbounded_channel();
        let rpc = Rpc::new(futures::stream::empty(), out);
        let peer = rpc.peer();
        peer.respond(&json!("abc"), Ok(json!({"x": 1})));
        peer.respond(
            &json!(7),
            Err(RpcError::new(code::METHOD_NOT_FOUND, "Method not found")),
        );
        peer.respond(&json!(8), Err(RpcError::session_not_found("main-a")));
        peer.respond(&json!(9), Err(RpcError::invalid_params("bad")));
        peer.respond(&json!(10), Err(RpcError::internal("boom")));
        let sent = written(&mut rx);
        assert_eq!(
            sent[0],
            json!({"jsonrpc": "2.0", "id": "abc", "result": {"x": 1}})
        );
        assert_eq!(
            sent[1]["error"],
            json!({"code": -32601, "message": "Method not found"})
        );
        assert_eq!(sent[2]["error"]["code"], -32002);
        assert_eq!(sent[2]["error"]["data"], json!({"sessionId": "main-a"}));
        assert_eq!(sent[3]["error"]["code"], -32602);
        assert_eq!(sent[4]["error"]["code"], -32603);
    }
}
