//! The ACP transport: newline-delimited JSON-RPC on this process's standard
//! input and output ([`super::rpc`] reads and writes the frames).
//!
//! Standard input is read on a thread of its own (not tokio's blocking
//! pool, whose reads would hold the runtime's shutdown open while the
//! editor keeps the pipe open), each line at most [`MAX_FRAME_BYTES`]: a
//! longer one is read to its end and dropped, and `[]` stands in its place,
//! which is answered with one invalid-request error (`-32600`, `id: null`)
//! instead of echoing megabytes back. Standard output carries nothing but
//! the frames [`writer`] writes; everything else this mode says goes to
//! standard error.

use std::io::{BufRead as _, Read as _};

use futures::Stream;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

/// The longest incoming line, in bytes (a prompt's text is bounded far
/// below this, [`super::prompt::MAX_PROMPT_BYTES`]).
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// How many read lines wait for the dispatch at most.
const INCOMING_LINES: usize = 4;

/// What an oversized line is replaced with: a JSON-RPC batch, which is
/// answered with one short invalid-request error.
pub const OVERSIZED: &str = "[]";

/// One line of `reader` without its line ending: `Ok(None)` at the end of
/// the input. A line longer than `max` bytes is read to its end and comes
/// back as [`OVERSIZED`]; bytes that are not UTF-8 are replaced (as the
/// protocol's reference reader does).
///
/// # Errors
///
/// A read error of `reader`.
pub fn read_frame(
    reader: &mut impl std::io::BufRead,
    max: usize,
) -> std::io::Result<Option<String>> {
    let mut line = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    let read = reader.by_ref().take(limit).read_until(b'\n', &mut line)?;
    if read == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') && line.len() > max {
        // Too long: skip the rest of it.
        let mut skipped = Vec::new();
        loop {
            skipped.clear();
            let more = reader
                .by_ref()
                .take(64 * 1024)
                .read_until(b'\n', &mut skipped)?;
            if more == 0 || skipped.last() == Some(&b'\n') {
                break;
            }
        }
        tracing::warn!(
            max,
            "an incoming line was longer than the limit and was dropped"
        );
        return Ok(Some(OVERSIZED.to_string()));
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    Ok(Some(String::from_utf8_lossy(&line).into_owned()))
}

/// The lines of `reader`, read on a thread of its own and ended by its end
/// of input (or a read error, which ends the connection).
pub fn incoming(
    reader: impl std::io::Read + Send + 'static,
) -> impl Stream<Item = std::io::Result<String>> + Send + 'static {
    // Bounded: a reader ahead of the dispatch waits (at most this many lines
    // of at most `MAX_FRAME_BYTES` are held).
    let (tx, rx) = mpsc::channel(INCOMING_LINES);
    let spawned = std::thread::Builder::new()
        .name("acp-stdin".to_string())
        .spawn(move || {
            let mut reader = std::io::BufReader::new(reader);
            loop {
                match read_frame(&mut reader, MAX_FRAME_BYTES) {
                    Ok(Some(line)) => {
                        if tx.blocking_send(Ok(line)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(err) => {
                        let _ = tx.blocking_send(Err(err));
                        return;
                    }
                }
            }
        });
    if let Err(err) = spawned {
        tracing::error!(error = %err, "cannot start the reader of standard input");
    }
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|line| (line, rx))
    })
}

/// Write every line `lines` yields to `out` with its newline, flushed,
/// until every sender is gone (or a write fails: the editor's end is
/// closed). However it ends, the backlog is closed then, so nothing waits
/// for a writer that is gone.
pub async fn writer(
    mut lines: mpsc::UnboundedReceiver<String>,
    mut out: impl tokio::io::AsyncWrite + Unpin,
    backlog: std::sync::Arc<super::rpc::Backlog>,
) {
    struct Closing(std::sync::Arc<super::rpc::Backlog>);
    impl Drop for Closing {
        fn drop(&mut self) {
            self.0.close();
        }
    }
    let _closing = Closing(std::sync::Arc::clone(&backlog));
    while let Some(line) = lines.recv().await {
        let len = line.len();
        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        if out.write_all(&bytes).await.is_err() || out.flush().await.is_err() {
            return;
        }
        backlog.written(len);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Lines come without their endings, `\r\n` included; invalid UTF-8 is
    /// replaced; a line over the limit is skipped whole and stands as
    /// [`OVERSIZED`], and the next line reads as it is.
    #[test]
    fn frames_are_lines_and_an_oversized_one_is_replaced() {
        let mut input = Vec::new();
        input.extend_from_slice(b"{\"a\":1}\r\n");
        input.extend_from_slice(&[b'x'; 100]);
        input.push(b'\n');
        input.extend_from_slice(b"ok \xff\n");
        input.extend_from_slice(b"last");
        let mut reader = std::io::BufReader::new(&input[..]);
        assert_eq!(
            read_frame(&mut reader, 50).unwrap().as_deref(),
            Some("{\"a\":1}")
        );
        assert_eq!(
            read_frame(&mut reader, 50).unwrap().as_deref(),
            Some(OVERSIZED)
        );
        assert_eq!(
            read_frame(&mut reader, 50).unwrap().as_deref(),
            Some("ok \u{fffd}")
        );
        assert_eq!(
            read_frame(&mut reader, 50).unwrap().as_deref(),
            Some("last")
        );
        assert_eq!(read_frame(&mut reader, 50).unwrap(), None);
        // Exactly at the limit is no oversized line.
        let exact = [b'y'; 50];
        let mut reader = std::io::BufReader::new(&exact[..]);
        assert_eq!(
            read_frame(&mut reader, 50).unwrap().map(|l| l.len()),
            Some(50)
        );
    }
}
