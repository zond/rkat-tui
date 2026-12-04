//! Images in the side pane's file tabs: which graphics the terminal
//! draws (asked once at start, [`start_picker`]), and the decoding and
//! fitting of one image off the UI thread ([`decode`]).
//!
//! The terminal is asked only when `ui.images` is `auto`, the side pane is
//! on at start (it is the only user), stdin and stdout are a terminal that
//! can answer (not `TERM=dumb` or `linux`, not under `NO_COLOR`) and it is
//! not tmux (inside tmux the pane draws half-blocks). The query is our
//! own ([`query_terminal`]): written after the alternate screen is entered
//! and before mouse capture and the event stream, read one byte at a time
//! from the tty on the calling thread, under a hard total deadline
//! ([`QUERY_TIMEOUT`]), and stopped at the answer to the device-attributes
//! request sent last (so nothing after it is taken from the input). Keys
//! typed during that second at start may be lost. Its answers are read by
//! a pure parser ([`parse_answers`]).
//!
//! Only Kitty graphics (its Unicode placeholders: the image lives in
//! ordinary cells, which ratatui's diff overwrites when anything else is
//! drawn there, so it is cleared exactly when its cells are) and
//! half-block characters are drawn. Sixel and iTerm2 images are painted
//! outside the cell grid: cells ratatui skips under them keep their
//! pixels when the pane changes, so they are never used.
//!
//! A decode is bounded before it starts: the header's pixel count
//! ([`MAX_PIXELS`]) and the decoder's allocation ([`MAX_DECODE_BYTES`]);
//! a GIF shows its first frame. The image is fitted into the tab's cells
//! (never enlarged) and encoded for the protocol once per (content, cell
//! size, screen epoch); drawing it is then cheap.

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use ratatui::layout::Size;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{FontSize, Resize};

use crate::config::ImagesMode;
use crate::daemon::protocol::ImageFormat;

/// The most pixels an image may have to be decoded.
pub const MAX_PIXELS: u64 = 32_000_000;

/// The most the decoder may allocate for one image (an 8-bit RGBA image
/// at [`MAX_PIXELS`] fits; a 16-bit one does not).
pub const MAX_DECODE_BYTES: u64 = 192 * 1024 * 1024;

/// The start-up query's hard total deadline.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(1);

/// The Kitty graphics query (image id 31, a 1×1 RGB image, query only),
/// answered `ESC _ G i=31;OK ESC \` by a terminal that draws Kitty
/// graphics.
const KITTY_QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

/// The cell size in pixels (`CSI 16 t`), answered `CSI 6 ; h ; w t`.
const CELL_QUERY: &[u8] = b"\x1b[16t";

/// Primary device attributes, which every terminal answers: sent last,
/// its answer (`CSI ? … c`) ends the query.
const SENTINEL: &[u8] = b"\x1b[c";

/// The graphics an image is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageProtocol {
    /// Half-block characters, two pixels a cell: any terminal with RGB
    /// colours.
    #[default]
    Halfblocks,
    /// Kitty graphics, through Unicode placeholder cells.
    Kitty,
}

/// What this client found out about the terminal's images at start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImageSupport {
    pub protocol: ImageProtocol,
    /// The terminal was asked this run.
    pub queried: bool,
    /// It could be asked (a terminal, not tmux, `TERM` and `NO_COLOR`
    /// allow it): when it was not, a restart with the side pane on under
    /// `auto` may draw better.
    pub askable: bool,
}

/// Which version of an image a decode is of: its bytes' hash, the cells
/// it is fitted into, whether it is drawn in half-blocks, and the screen
/// epoch (a Kitty image is transmitted again after the alternate screen
/// was left or the screen repainted whole).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub content: u64,
    pub cols: u16,
    pub rows: u16,
    pub halfblocks: bool,
    pub epoch: u64,
}

/// An image to decode and fit off the UI thread
/// ([`crate::ui::LocalEffect::DecodeImage`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageJob {
    /// The file tab it is for.
    pub tab: u64,
    pub key: ImageKey,
    pub format: ImageFormat,
    /// The file, base64 (as the daemon sent it), shared with the tab.
    pub base64: Arc<str>,
}

/// A decoded image, fitted and encoded for its protocol.
#[derive(Clone)]
pub struct Decoded {
    pub protocol: Arc<Protocol>,
    /// The image's own size in pixels.
    pub width: u32,
    pub height: u32,
}

impl std::fmt::Debug for Decoded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoded")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("cells", &self.protocol.size())
            .finish()
    }
}

/// Whether the terminal may be asked at start: `ui.images = auto`, the
/// side pane on, stdin and stdout a terminal, not tmux, and `TERM` /
/// `NO_COLOR` not saying it cannot answer.
#[must_use]
pub fn may_query(
    mode: ImagesMode,
    sidebar: bool,
    tty: bool,
    tmux: bool,
    term: Option<&str>,
    no_color: bool,
) -> bool {
    mode == ImagesMode::Auto
        && sidebar
        && tty
        && !tmux
        && !no_color
        && !matches!(term, Some("dumb" | "linux"))
}

/// Whether this is a terminal that answers Kitty's graphics query with OK
/// but does not draw Unicode placeholders (WezTerm, Konsole; the list is
/// ratatui-image's own): the pane's cells would show the placeholder
/// character, so it gets half-blocks. Told by the environment, which an
/// ssh session does not carry: `ui.images = halfblocks` is the way there.
#[must_use]
pub fn lacks_placeholders(wezterm: bool, konsole: bool, term_program: Option<&str>) -> bool {
    wezterm || konsole || term_program.is_some_and(|program| program.contains("WezTerm"))
}

/// What the terminal answered the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Answers {
    /// Kitty graphics: its OK came before the sentinel's answer.
    pub kitty: bool,
    /// The cell size in pixels, `(width, height)`, both non-zero.
    pub cell: Option<(u16, u16)>,
    /// The sentinel's answer arrived: nothing more is read.
    pub done: bool,
}

/// The answers in `bytes` (what the tty gave back so far), scanning
/// escape sequences up to the sentinel's answer: a Kitty `OK` for image 31
/// counts only before it; a cell-size report with a zero size is ignored;
/// anything else (typed keys, mouse reports, other answers) is skipped.
#[must_use]
pub fn parse_answers(bytes: &[u8]) -> Answers {
    let mut answers = Answers::default();
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) != Some(&0x1b) {
            i += 1;
            continue;
        }
        match bytes.get(i + 1) {
            // APC: up to ESC \.
            Some(b'_') => {
                let rest = bytes.get(i + 2..).unwrap_or_default();
                let Some(end) = rest.windows(2).position(|w| w == b"\x1b\\") else {
                    return answers;
                };
                let body = rest.get(..end).unwrap_or_default();
                if body.starts_with(b"Gi=31;")
                    && body.get(6..).is_some_and(|s| s.starts_with(b"OK"))
                {
                    answers.kitty = true;
                }
                i += 2 + end + 2;
            }
            // CSI: parameters, then a final byte in 0x40..=0x7e.
            Some(b'[') => {
                let rest = bytes.get(i + 2..).unwrap_or_default();
                let Some(end) = rest.iter().position(|b| (0x40..=0x7e).contains(b)) else {
                    return answers;
                };
                let params = rest.get(..end).unwrap_or_default();
                match rest.get(end) {
                    Some(b'c') if params.first() == Some(&b'?') => {
                        answers.done = true;
                        return answers;
                    }
                    Some(b't') => {
                        if let Some(cell) = cell_report(params) {
                            answers.cell = Some(cell);
                        }
                    }
                    _ => {}
                }
                i += 2 + end + 1;
            }
            None => return answers,
            Some(_) => i += 1,
        }
    }
    answers
}

/// `6;h;w` (a `CSI 16 t` answer's parameters) as `(w, h)`, both non-zero.
fn cell_report(params: &[u8]) -> Option<(u16, u16)> {
    let text = std::str::from_utf8(params).ok()?;
    let mut parts = text.split(';');
    if parts.next()? != "6" {
        return None;
    }
    let h = parts.next()?.parse::<u16>().ok()?;
    let w = parts.next()?.parse::<u16>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

/// The query's bytes: Kitty's, the cell size's when `ask_cell`, then the
/// sentinel.
#[must_use]
pub fn query_bytes(ask_cell: bool) -> Vec<u8> {
    let mut out = KITTY_QUERY.to_vec();
    if ask_cell {
        out.extend_from_slice(CELL_QUERY);
    }
    out.extend_from_slice(SENTINEL);
    out
}

/// Write the query to stdout and read the tty's answers, one byte at a
/// time, until the sentinel's answer or `deadline` in all (raw mode is on:
/// the UI loop entered it). Blocking: the caller runs it where a blocked
/// thread is allowed.
#[cfg(unix)]
fn query_terminal(ask_cell: bool, deadline: Duration) -> Answers {
    use std::io::Write as _;
    use std::os::fd::{AsFd as _, AsRawFd as _};
    let started = std::time::Instant::now();
    let mut out = std::io::stdout();
    if out
        .write_all(&query_bytes(ask_cell))
        .and_then(|()| out.flush())
        .is_err()
    {
        return Answers::default();
    }
    let stdin = std::io::stdin();
    let fd = stdin.as_fd();
    let mut got = Vec::new();
    loop {
        let left = deadline.saturating_sub(started.elapsed());
        let Ok(timeout) = nix::poll::PollTimeout::try_from(left) else {
            break;
        };
        if left.is_zero() {
            break;
        }
        let mut fds = [nix::poll::PollFd::new(fd, nix::poll::PollFlags::POLLIN)];
        match nix::poll::poll(&mut fds, timeout) {
            Ok(n) if n > 0 => {}
            _ => break,
        }
        // One byte: what follows the sentinel's answer stays for the
        // event stream.
        let mut byte = [0u8; 1];
        match nix::unistd::read(fd.as_raw_fd(), &mut byte) {
            Ok(1) => got.extend_from_slice(&byte),
            _ => break,
        }
        let answers = parse_answers(&got);
        if answers.done {
            return answers;
        }
    }
    parse_answers(&got)
}

/// A picker that draws Kitty graphics for cells of `cell` pixels
/// (`(width, height)`), built without asking the terminal (the query is
/// ours, [`query_terminal`]); the tests' Kitty picker too.
#[must_use]
#[expect(
    deprecated,
    reason = "ratatui-image 11 builds a picker of a known cell size only through `from_fontsize`; its replacement queries the terminal itself, which is what this module does not let it do"
)]
pub fn kitty_picker(cell: (u16, u16)) -> Picker {
    let mut picker = Picker::from_fontsize(FontSize::new(cell.0, cell.1));
    picker.set_protocol_type(ProtocolType::Kitty);
    picker
}

/// The picker for this run and what it says (the UI loop, once, right
/// after entering the alternate screen, before mouse capture and the
/// event stream): Kitty graphics when [`may_query`] and the terminal
/// answered OK with a usable cell size, else half-blocks.
#[must_use]
pub fn start_picker(mode: ImagesMode, sidebar: bool) -> (Picker, ImageSupport) {
    use std::io::IsTerminal as _;
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    // tmux by its variable, or as ratatui-image would find it (whose
    // picker would then wrap Kitty's sequences for tmux).
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    // A terminal known to answer Kitty's query without drawing its
    // placeholders is treated as tmux is: not asked, half-blocks.
    let tmux = set("TMUX")
        || Picker::halfblocks().tmux_detected()
        || lacks_placeholders(
            set("WEZTERM_EXECUTABLE"),
            set("KONSOLE_VERSION"),
            std::env::var("TERM_PROGRAM").ok().as_deref(),
        );
    let term = std::env::var("TERM").ok();
    let no_color =
        crate::config::settings::ThemeName::no_color(std::env::var_os("NO_COLOR").as_deref());
    let askable = may_query(ImagesMode::Auto, true, tty, tmux, term.as_deref(), no_color);
    if !(askable && may_query(mode, sidebar, tty, tmux, term.as_deref(), no_color)) {
        return (
            Picker::halfblocks(),
            ImageSupport {
                askable,
                ..ImageSupport::default()
            },
        );
    }
    // The cell size from the window size ioctl; asked of the terminal only
    // when that knows no pixels.
    let from_ioctl = ratatui::crossterm::terminal::window_size()
        .ok()
        .filter(|size| size.width > 0 && size.height > 0 && size.columns > 0 && size.rows > 0)
        .map(|size| (size.width / size.columns, size.height / size.rows))
        .filter(|(w, h)| *w > 0 && *h > 0);
    let answers = run_blocking(|| query_answers(from_ioctl.is_none()));
    let support = ImageSupport {
        protocol: ImageProtocol::Halfblocks,
        queried: true,
        askable,
    };
    match (answers.kitty, from_ioctl.or(answers.cell)) {
        (true, Some(cell)) => (
            kitty_picker(cell),
            ImageSupport {
                protocol: ImageProtocol::Kitty,
                ..support
            },
        ),
        _ => (Picker::halfblocks(), support),
    }
}

/// [`query_terminal`] where it exists.
fn query_answers(ask_cell: bool) -> Answers {
    #[cfg(unix)]
    {
        query_terminal(ask_cell, QUERY_TIMEOUT)
    }
    #[cfg(not(unix))]
    {
        let _ = ask_cell;
        Answers::default()
    }
}

/// `job` on this thread, told to the runtime when it is a worker of one
/// (it blocks for up to [`QUERY_TIMEOUT`]).
fn run_blocking<T>(job: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(job)
        }
        _ => job(),
    }
}

/// Decode `job`'s image with `picker` and fit it into its cells (blocking:
/// run it off the UI thread). Refused, in words: no base64, a header over
/// [`MAX_PIXELS`], a decode over [`MAX_DECODE_BYTES`] or that fails.
///
/// # Errors
///
/// Why the image cannot be shown.
pub fn decode(job: &ImageJob, picker: &Picker) -> Result<Decoded, String> {
    let bytes = crate::hex::base64_decode(&job.base64)
        .ok_or_else(|| "the daemon's answer was no image (bad base64)".to_string())?;
    let format = match job.format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        other => {
            return Err(format!(
                "the side pane does not draw {} images",
                other.name()
            ));
        }
    };
    let unreadable = |err: image::ImageError| match err {
        image::ImageError::Limits(_) => format!(
            "decoding it would take more than the {} MiB the side pane allows an image",
            MAX_DECODE_BYTES / (1024 * 1024)
        ),
        other => format!("not a readable {} image: {other}", job.format.name()),
    };
    let (width, height) = image::ImageReader::with_format(Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(unreadable)?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS {
        return Err(format!(
            "{width}×{height} pixels: more than the {} megapixels the side pane decodes",
            MAX_PIXELS / 1_000_000
        ));
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    // A GIF decodes to its first frame.
    let decoded = reader.decode().map_err(unreadable)?;
    let mut picker = picker.clone();
    if job.key.halfblocks {
        picker.set_protocol_type(ProtocolType::Halfblocks);
    }
    let protocol = picker
        .new_protocol(
            decoded,
            Size::new(job.key.cols.max(1), job.key.rows.max(1)),
            Resize::Fit(None),
        )
        .map_err(|err| format!("the image could not be drawn: {err}"))?;
    Ok(Decoded {
        protocol: Arc::new(protocol),
        width,
        height,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The terminal is asked only under `auto`, with the pane on, on a
    /// terminal that can answer, outside tmux.
    #[test]
    fn the_terminal_is_asked_only_when_it_can_and_the_pane_is_on() {
        let asks = |mode, sidebar, tty, tmux, term, no_color| {
            may_query(mode, sidebar, tty, tmux, Some(term), no_color)
        };
        assert!(asks(
            ImagesMode::Auto,
            true,
            true,
            false,
            "xterm-kitty",
            false
        ));
        assert!(!asks(ImagesMode::Auto, false, true, false, "xterm", false));
        assert!(!asks(
            ImagesMode::Halfblocks,
            true,
            true,
            false,
            "xterm",
            false
        ));
        assert!(!asks(ImagesMode::Off, true, true, false, "xterm", false));
        assert!(!asks(ImagesMode::Auto, true, false, false, "xterm", false));
        assert!(!asks(
            ImagesMode::Auto,
            true,
            true,
            true,
            "tmux-256color",
            false
        ));
        assert!(!asks(ImagesMode::Auto, true, true, false, "dumb", false));
        assert!(!asks(ImagesMode::Auto, true, true, false, "linux", false));
        assert!(!asks(ImagesMode::Auto, true, true, false, "xterm", true));
    }

    /// WezTerm and Konsole answer Kitty's query but draw no placeholders.
    #[test]
    fn a_terminal_without_placeholders_is_told_by_its_environment() {
        assert!(lacks_placeholders(true, false, None));
        assert!(lacks_placeholders(false, true, None));
        assert!(lacks_placeholders(false, false, Some("WezTerm")));
        assert!(!lacks_placeholders(false, false, Some("ghostty")));
        assert!(!lacks_placeholders(false, false, None));
    }

    const KITTY_OK: &[u8] = b"\x1b_Gi=31;OK\x1b\\";
    const DA1: &[u8] = b"\x1b[?62;22c";

    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    #[test]
    fn kitty_ok_then_the_sentinel_is_kitty() {
        let answers = parse_answers(&cat(&[KITTY_OK, DA1]));
        assert_eq!(
            answers,
            Answers {
                kitty: true,
                cell: None,
                done: true
            }
        );
    }

    #[test]
    fn the_sentinel_alone_is_no_kitty() {
        let answers = parse_answers(DA1);
        assert!(answers.done && !answers.kitty);
    }

    #[test]
    fn a_kitty_error_is_no_kitty() {
        let answers = parse_answers(&cat(&[b"\x1b_Gi=31;ENOTSUPPORTED:no\x1b\\", DA1]));
        assert!(answers.done && !answers.kitty);
    }

    /// Typed keys and mouse reports between the answers are skipped; an
    /// OK after the sentinel's answer does not count.
    #[test]
    fn garbage_between_the_answers_is_skipped() {
        let mouse: &[u8] = b"\x1b[<0;12;5M";
        let answers = parse_answers(&cat(&[b"ab", mouse, KITTY_OK, b"x\x1b[A", DA1]));
        assert!(answers.done && answers.kitty);
        let late = parse_answers(&cat(&[DA1, KITTY_OK]));
        assert!(late.done && !late.kitty);
    }

    #[test]
    fn nothing_at_all_is_not_done() {
        assert_eq!(parse_answers(b""), Answers::default());
        // Cut in the middle of an answer: not done either.
        assert!(!parse_answers(b"\x1b[?62;2").done);
    }

    #[test]
    fn the_cell_size_report_is_read_and_a_zero_one_ignored() {
        let answers = parse_answers(&cat(&[KITTY_OK, b"\x1b[6;20;10t", DA1]));
        assert_eq!(answers.cell, Some((10, 20)));
        assert_eq!(parse_answers(b"\x1b[6;0;10t\x1b[?1c").cell, None);
        assert_eq!(parse_answers(b"\x1b[6;20;0t\x1b[?1c").cell, None);
    }

    /// The query asks for the cell size only when told to, and ends with
    /// the sentinel.
    #[test]
    fn the_query_ends_with_the_sentinel() {
        assert!(query_bytes(false).ends_with(SENTINEL));
        assert!(
            !query_bytes(false)
                .windows(CELL_QUERY.len())
                .any(|w| w == CELL_QUERY)
        );
        assert!(
            query_bytes(true)
                .windows(CELL_QUERY.len())
                .any(|w| w == CELL_QUERY)
        );
    }
}
