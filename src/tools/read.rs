//! `read_file`: numbered, windowed file reads that record the file's mtime.

use super::{
    CallMeta, MAX_FILE_READ_BYTES, READ_FILE, ReadRefusal, Shared, ToolFailure, ToolOutcome,
    looks_binary, truncate_line,
};
use meerkat_core::ToolDef;
use serde::Deserialize;
use std::fmt::Write as _;

/// Default number of lines returned when `limit` is omitted.
pub(crate) const DEFAULT_LIMIT: usize = 2000;
/// Lines longer than this many characters are truncated.
pub(crate) const MAX_LINE_CHARS: usize = 2000;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadFileArgs {
    #[schemars(
        description = "Path to the file, absolute or relative to the project root. `~/` expands to the home directory."
    )]
    pub path: String,
    #[schemars(description = "1-based line number to start reading from (default 1).")]
    #[serde(default)]
    pub offset: Option<u64>,
    #[schemars(description = "Maximum number of lines to return (default 2000).")]
    #[serde(default)]
    pub limit: Option<u64>,
}

pub(crate) fn definition() -> ToolDef {
    ToolDef::new(
        READ_FILE,
        format!(
            "Read a text file. Output is numbered like `cat -n` (line number, tab, content). \
             Returns at most {DEFAULT_LIMIT} lines by default; use `offset`/`limit` to page \
             through larger files. Lines longer than {MAX_LINE_CHARS} characters are truncated. \
             Only the first {} MiB of a file are read, and only regular files. \
             A file must be read before it can be modified with write_file or edit_file.",
            MAX_FILE_READ_BYTES / (1024 * 1024)
        ),
        meerkat_tools::schema_for::<ReadFileArgs>(),
    )
}

fn to_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

pub(crate) fn run(shared: &Shared, call: CallMeta, args: ReadFileArgs) -> ToolOutcome {
    let resolved = shared.resolve(READ_FILE, &args.path)?;
    let display = shared.display(&resolved);

    // One open of the checked (canonical) path, judged by its handle: no
    // link followed at its end, no wait on a FIFO, the handle still at
    // that path ([`super::read_checked`]). The mtime is the handle's,
    // taken before the read: if the file changes meanwhile, the recorded
    // mtime is older than the content and later writes are refused.
    let (read, meta) = match super::read_checked(&resolved.abs, MAX_FILE_READ_BYTES) {
        Ok(read) => read,
        Err(ReadRefusal::NotRegular(kind)) if kind.is_dir() => {
            return Err(ToolFailure::recoverable(format!(
                "{display} is a directory; use glob (e.g. pattern `*` with path `{display}`) to list its contents"
            )));
        }
        Err(refusal) => return Err(refusal.into_failure("read", &display)),
    };
    let mtime = meta
        .modified()
        .map_err(|err| ToolFailure::io("read the modification time of", &display, &err))?;
    let bytes = read.bytes;
    if looks_binary(&bytes) {
        return Err(ToolFailure::recoverable(format!(
            "{display} is a binary file and read_file only reads text; inspect it with a \
             shell command instead (for example `file {display}` or `xxd {display} | head`)"
        )));
    }
    shared.record_read(call.session, resolved.abs, mtime);

    let text = String::from_utf8_lossy(&bytes);
    let mut out = render(
        &text,
        to_usize(args.offset.unwrap_or(1)).max(1),
        to_usize(args.limit.unwrap_or(DEFAULT_LIMIT as u64)).max(1),
    );
    if read.truncated {
        let _ = writeln!(
            out,
            "{FILE_TRUNCATED}: only the first {} MiB of {display} were read]",
            MAX_FILE_READ_BYTES / (1024 * 1024)
        );
    }
    Ok(out)
}

/// The whole answer for an empty file.
pub(crate) const EMPTY_FILE: &str = "(empty file)";
/// The note that the lines shown are not all of them: `… [showing lines
/// A-B of T; use offset=N to continue]`.
pub(crate) const SHOWING_LINES: &str = "… [showing lines ";
/// The note that only the start of a large file was read.
pub(crate) const FILE_TRUNCATED: &str = "… [file truncated";

/// Render `text` as numbered lines starting at 1-based `offset`.
fn render(text: &str, offset: usize, limit: usize) -> String {
    if text.is_empty() {
        return EMPTY_FILE.to_string();
    }
    let total = text.lines().count();
    if offset > total {
        return format!(
            "(file has {total} lines; offset {offset} is past the end: pass an offset from 1 \
             to {total})"
        );
    }
    let mut out = String::new();
    let mut last = offset;
    for (idx, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        let number = idx + 1;
        last = number;
        let _ = writeln!(out, "{number:>6}\t{}", truncate_line(line, MAX_LINE_CHARS));
    }
    if last < total {
        let _ = writeln!(
            out,
            "{SHOWING_LINES}{offset}-{last} of {total}; use offset={} to continue]",
            last + 1
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_lines_from_one() {
        assert_eq!(render("a\nb\n", 1, 10), "     1\ta\n     2\tb\n");
    }

    #[test]
    fn windows_and_notes_remaining() {
        let out = render("a\nb\nc\nd\n", 2, 2);
        assert!(out.starts_with("     2\tb\n     3\tc\n"));
        assert!(out.contains("showing lines 2-3 of 4; use offset=4"));
    }

    #[test]
    fn offset_past_end() {
        assert!(render("a\n", 5, 10).contains("past the end"));
    }

    #[test]
    fn empty_file() {
        assert_eq!(render("", 1, 10), "(empty file)");
    }
}
