//! Text wrapping and markdown rendering.
//!
//! Everything here produces pre-wrapped lines so that the transcript can compute
//! exact heights without asking ratatui to wrap. The markdown renderer is a single
//! linear pass over `pulldown-cmark` events: it is called on every update of a
//! streaming assistant block, so it never allocates per character beyond the
//! output and tolerates partial input (unclosed fences, emphasis, tables).

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::theme::Theme;

/// Number of spaces a tab expands to.
const TAB_WIDTH: usize = 4;

/// Markdown element styles: the plain ones as constants, the coloured
/// ones from a [`Theme`]'s roles.
pub mod style {
    use super::{HeadingLevel, Modifier, Style, Theme};

    /// Plain paragraph text.
    pub const TEXT: Style = Style::new();
    /// `#` headings.
    pub const fn h1(t: &Theme) -> Style {
        t.agent
            .add_modifier(Modifier::BOLD)
            .add_modifier(Modifier::UNDERLINED)
    }
    /// `##` headings.
    pub const fn h2(t: &Theme) -> Style {
        t.accent.add_modifier(Modifier::BOLD)
    }
    /// Level 3+ headings.
    pub const H3: Style = Style::new().add_modifier(Modifier::BOLD);
    /// `*emphasis*`.
    pub const EMPHASIS: Style = Style::new().add_modifier(Modifier::ITALIC);
    /// `**strong**`.
    pub const STRONG: Style = Style::new().add_modifier(Modifier::BOLD);
    /// `~~strikethrough~~`.
    pub const STRIKETHROUGH: Style = Style::new().add_modifier(Modifier::CROSSED_OUT);
    /// A code block's fences, the block-quote `│` bar and a rule.
    pub const fn faint(t: &Theme) -> Style {
        t.faint.add_modifier(Modifier::DIM)
    }
    /// Text inside a block quote (patched over the inline style).
    pub const QUOTE: Style = Style::new().add_modifier(Modifier::DIM);
    /// Link text.
    pub const fn link(t: &Theme) -> Style {
        t.link.add_modifier(Modifier::UNDERLINED)
    }
    /// The ` (url)` suffix after link text.
    pub const LINK_URL: Style = Style::new().add_modifier(Modifier::DIM);
    /// Table header row.
    pub const TABLE_HEADER: Style = Style::new().add_modifier(Modifier::BOLD);
    /// Table header separator.
    pub const TABLE_SEPARATOR: Style = Style::new().add_modifier(Modifier::DIM);

    /// The `terminal` theme's styles, as the tests compare them.
    #[cfg(test)]
    pub const H1: Style = h1(&crate::ui::theme::TERMINAL);
    #[cfg(test)]
    pub const H2: Style = h2(&crate::ui::theme::TERMINAL);
    #[cfg(test)]
    pub const INLINE_CODE: Style = crate::ui::theme::TERMINAL.code;
    #[cfg(test)]
    pub const CODE_BLOCK: Style = crate::ui::theme::TERMINAL.code_block;
    #[cfg(test)]
    pub const LINK: Style = link(&crate::ui::theme::TERMINAL);

    /// Style for a heading of `level`.
    pub const fn heading(level: HeadingLevel, t: &Theme) -> Style {
        match level {
            HeadingLevel::H1 => h1(t),
            HeadingLevel::H2 => h2(t),
            _ => H3,
        }
    }
}

/// Bullet glyphs by list nesting depth (cycled).
const BULLETS: [&str; 3] = ["• ", "◦ ", "▪ "];
/// The fence drawn around an indented code block, which has none.
const PLAIN_FENCE: &str = "```";
/// Block-quote prefix.
const QUOTE_BAR: &str = "│ ";
/// Column separator for tables.
const TABLE_SEP: &str = " │ ";

/// The parser's extensions, the same for drawing and for `/copy code`.
const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// What a rendered row is: where it may be drawn and how its text is
/// copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// Prose, a heading, a list, a quote, a table or a rule, drawn after
    /// its containers' prefix of `prefix` columns (a list item's marker,
    /// its indentation, quote bars). `wrapped`: the row goes on with the
    /// line of the row above (a soft wrap of one paragraph line).
    Text { prefix: usize, wrapped: bool },
    /// A code block's opening or closing fence: no prefix, drawn faint.
    Fence,
    /// A line of a code block: no prefix, nothing added. `wrapped`: the
    /// row goes on with the code line of the row above.
    Code { wrapped: bool },
}

impl RowKind {
    /// Whether the row belongs in the left column of its container
    /// (a code block's): nothing goes before it.
    #[must_use]
    pub const fn is_code(self) -> bool {
        matches!(self, Self::Fence | Self::Code { .. })
    }
}

/// One rendered row and what it is.
#[derive(Debug, Clone)]
pub struct MdRow {
    pub line: Line<'static>,
    pub kind: RowKind,
}

/// Render markdown into wrapped, styled lines at most `width` columns wide.
///
/// Paragraphs, headings and list items are word-wrapped (single newlines inside a
/// paragraph are kept as line breaks, which matches how models format chat output).
/// A code block is drawn as on a plain screen: its opening fence as written
/// (` ``` ` around an indented block), the code with nothing before it in
/// the left column (nested in a list or a quote too), over-long lines
/// broken at the width with the rest in the left column again, then the
/// closing fence once it is written. Partial markdown (as seen while
/// streaming) renders as well as it parses and never fails. Always returns
/// at least one line. The colours are theme `t`'s.
pub fn render_markdown_in(md: &str, width: u16, t: &Theme) -> Vec<Line<'static>> {
    render(md, width, width, t)
        .finish()
        .into_iter()
        .map(|row| row.line)
        .collect()
}

/// [`render_markdown_in`] with each row's kind, its prose `width` wide and
/// its code blocks `code_width` wide (the transcript draws prose behind
/// the answer's margin and code from its left edge).
#[must_use]
pub fn render_markdown_rows(md: &str, width: u16, code_width: u16, t: &Theme) -> Vec<MdRow> {
    render(md, width, code_width, t).finish()
}

/// Where the links (their text and their ` (url)`) and the inline code
/// spans of `md` go when it is rendered as [`render_markdown_rows`] does:
/// what a click on a rendered cell opens, found by its line and column,
/// never by its words.
#[must_use]
pub fn markdown_hits(md: &str, width: u16, code_width: u16, t: &Theme) -> Vec<LinkHit> {
    render(md, width, code_width, t).finish_with_hits().1
}

/// `md` through the renderer.
fn render(md: &str, width: u16, code_width: u16, t: &Theme) -> Renderer {
    let mut r = Renderer::new(usize::from(width), usize::from(code_width), t);
    for (event, range) in Parser::new_ext(md, OPTIONS).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let fenced = matches!(kind, CodeBlockKind::Fenced(_));
                r.start_code(fenced, md.get(range).unwrap_or_default());
            }
            event => r.event(event),
        }
    }
    r
}

/// A code block of an answer, as `/copy code` copies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeText {
    /// The language its fence names (the info string's first word).
    pub lang: Option<String>,
    /// Its text between the fences, as the agent wrote it.
    pub text: String,
}

/// The code blocks of `md`, in order, as the renderer's parser reads them.
#[must_use]
pub fn code_blocks(md: &str) -> Vec<CodeText> {
    let mut out = Vec::new();
    let mut open: Option<CodeText> = None;
    for event in Parser::new_ext(md, OPTIONS) {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().map(str::to_string)
                    }
                    CodeBlockKind::Indented => None,
                };
                open = Some(CodeText {
                    lang,
                    text: String::new(),
                });
            }
            Event::Text(text) => {
                if let Some(block) = open.as_mut() {
                    block.text.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => out.extend(open.take()),
            _ => {}
        }
    }
    out.extend(open);
    out
}

/// The opening fence of the fenced code block whose source is `src`, and
/// its closing fence once one is written; both as the agent wrote them.
fn fences(src: &str) -> (String, Option<String>) {
    let bare = |line: &str| {
        line.trim_start_matches([' ', '\t', '>'])
            .trim_end()
            .to_string()
    };
    let mut lines = src.lines();
    let open = bare(lines.next().unwrap_or_default());
    let mark = open.chars().next().unwrap_or('`');
    let len = open.chars().take_while(|c| *c == mark).count();
    let close = lines.next_back().map(bare).filter(|line| {
        line.chars().count() >= len && !line.is_empty() && line.chars().all(|c| c == mark)
    });
    (open, close)
}

/// [`render_markdown_in`] in the `terminal` theme.
#[cfg(test)]
pub fn render_markdown(md: &str, width: u16) -> Vec<Line<'static>> {
    render_markdown_in(md, width, &super::theme::TERMINAL)
}

/// A styled fragment of one word.
type Part = (String, Style);

/// Inline token awaiting wrapping.
#[derive(Debug)]
enum Tok {
    Word {
        parts: Vec<Part>,
        width: usize,
        /// The link (or inline code span) a part of it belongs to: an
        /// index into the renderer's targets.
        target: Option<usize>,
    },
    Space,
    Break,
}

/// Where a link's text (or its ` (url)`), or an inline code span, went
/// in the rendered lines: what a click there opens
/// ([`markdown_hits`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkHit {
    /// The rendered line.
    pub line: usize,
    /// Its first display column, and one past its last.
    pub from: usize,
    pub to: usize,
    /// The link's destination, or the code span's text.
    pub target: String,
}

/// Block-level container that contributes a line prefix.
#[derive(Debug)]
enum Container {
    Quote,
    List {
        next: Option<u64>,
    },
    Item {
        marker: String,
        width: usize,
        marker_pending: bool,
    },
}

#[derive(Debug, Default)]
struct TableState {
    rows: Vec<Vec<String>>,
    header_rows: usize,
    cell: Option<String>,
    in_head: bool,
}

/// A code block being read.
#[derive(Debug)]
struct OpenCode {
    text: String,
    /// Its opening fence as written.
    open: String,
    /// Its closing fence, once written.
    close: Option<String>,
}

#[derive(Debug)]
struct Renderer {
    width: usize,
    /// The width code blocks are drawn in (from the left column).
    code_width: usize,
    out: Vec<MdRow>,
    containers: Vec<Container>,
    toks: Vec<Tok>,
    word: Vec<Part>,
    word_width: usize,
    inline: Vec<Style>,
    links: Vec<(String, usize)>,
    code: Option<OpenCode>,
    table: Option<TableState>,
    /// Emit a blank separator line before the next output line, with the prefix
    /// of the first `n` containers.
    pending_blank: Option<usize>,
    /// The colours.
    theme: Theme,
    /// Every link's destination and inline code span's text, by index.
    targets: Vec<String>,
    /// The targets open now (the innermost last).
    active: Vec<usize>,
    /// The target of the word being built.
    word_target: Option<usize>,
    /// Where each target's words went.
    hits: Vec<LinkHit>,
}

impl Renderer {
    fn new(width: usize, code_width: usize, theme: &Theme) -> Self {
        Self {
            theme: *theme,
            width,
            code_width: code_width.max(1),
            out: Vec::new(),
            containers: Vec::new(),
            toks: Vec::new(),
            word: Vec::new(),
            word_width: 0,
            inline: Vec::new(),
            links: Vec::new(),
            code: None,
            table: None,
            pending_blank: None,
            targets: Vec::new(),
            active: Vec::new(),
            word_target: None,
            hits: Vec::new(),
        }
    }

    fn finish(self) -> Vec<MdRow> {
        self.finish_with_hits().0
    }

    /// The rows, and where the links and code spans went in them.
    fn finish_with_hits(mut self) -> (Vec<MdRow>, Vec<LinkHit>) {
        if let Some(code) = self.code.take() {
            self.emit_code(code);
        }
        self.flush_inline();
        self.flush_pending_markers();
        if self.out.is_empty() {
            self.out.push(MdRow {
                line: Line::default(),
                kind: RowKind::Text {
                    prefix: 0,
                    wrapped: false,
                },
            });
        }
        (self.out, self.hits)
    }

    /// A code block starts; `src` is its source, fences included.
    fn start_code(&mut self, fenced: bool, src: &str) {
        self.flush_inline();
        // An item whose first content is the block: its marker first, on
        // a line of its own (the block's rows take no prefix).
        if self.containers.iter().any(|c| {
            matches!(
                c,
                Container::Item {
                    marker_pending: true,
                    ..
                }
            )
        }) {
            self.emit_line(Vec::new());
        }
        let (open, close) = if fenced {
            fences(src)
        } else {
            (PLAIN_FENCE.to_string(), Some(PLAIN_FENCE.to_string()))
        };
        self.code = Some(OpenCode {
            text: String::new(),
            open,
            close,
        });
    }

    /// A new target `text` (a link's destination, a code span's text),
    /// open from now on.
    fn open_target(&mut self, text: String) {
        self.targets.push(text);
        self.active.push(self.targets.len() - 1);
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text),
            Event::Code(code) => self.inline_code(&code),
            Event::InlineMath(t) | Event::DisplayMath(t) | Event::InlineHtml(t) => self.text(&t),
            Event::Html(html) => {
                let html = html.strip_suffix('\n').unwrap_or(&html);
                self.text(html);
                self.toks.push(Tok::Break);
            }
            Event::FootnoteReference(label) => self.text(&format!("[^{label}]")),
            Event::SoftBreak | Event::HardBreak => {
                if let Some(cell) = self.table.as_mut().and_then(|t| t.cell.as_mut()) {
                    cell.push(' ');
                } else {
                    self.end_word();
                    self.toks.push(Tok::Break);
                }
            }
            Event::Rule => {
                self.flush_inline();
                let avail = self.avail();
                self.emit_line(vec![Span::styled(
                    "─".repeat(avail),
                    style::faint(&self.theme),
                )]);
                self.mark_blank();
            }
            Event::TaskListMarker(done) => self.text(if done { "[x] " } else { "[ ] " }),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.flush_inline(),
            Tag::Heading { level, .. } => {
                self.flush_inline();
                self.inline.push(style::heading(level, &self.theme));
            }
            Tag::BlockQuote(_) => {
                self.flush_inline();
                self.containers.push(Container::Quote);
            }
            // Code blocks start in [`Self::start_code`], with their source.
            Tag::List(start) => {
                self.flush_inline();
                self.containers.push(Container::List { next: start });
            }
            Tag::Item => {
                self.flush_inline();
                let depth = self
                    .containers
                    .iter()
                    .filter(|c| matches!(c, Container::List { .. }))
                    .count();
                let marker = match self.containers.last_mut() {
                    Some(Container::List { next: Some(n) }) => {
                        let m = format!("{n}. ");
                        *n = n.saturating_add(1);
                        m
                    }
                    _ => BULLETS[depth.saturating_sub(1) % BULLETS.len()].to_string(),
                };
                let width = display_width(&marker);
                self.containers.push(Container::Item {
                    marker,
                    width,
                    marker_pending: true,
                });
            }
            Tag::Table(_) => {
                self.flush_inline();
                self.table = Some(TableState::default());
            }
            Tag::TableHead => {
                if let Some(t) = self.table.as_mut() {
                    t.in_head = true;
                    t.rows.push(Vec::new());
                }
            }
            Tag::TableRow => {
                if let Some(t) = self.table.as_mut() {
                    t.rows.push(Vec::new());
                }
            }
            Tag::TableCell => {
                if let Some(t) = self.table.as_mut() {
                    t.cell = Some(String::new());
                }
            }
            Tag::Emphasis => self.inline.push(style::EMPHASIS),
            Tag::Strong => self.inline.push(style::STRONG),
            Tag::Strikethrough => self.inline.push(style::STRIKETHROUGH),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.inline.push(style::link(&self.theme));
                // The link's words start with the next character: a word
                // already begun before it is not the link's.
                self.end_word();
                let start = self.toks.len();
                self.open_target(dest_url.to_string());
                self.links.push((dest_url.into_string(), start));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => {
                self.flush_inline();
                self.mark_blank();
            }
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.inline.pop();
                self.mark_blank();
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.containers.pop();
                self.mark_blank();
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    self.emit_code(code);
                }
                self.mark_blank();
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.containers.pop();
                let nested = self
                    .containers
                    .iter()
                    .any(|c| matches!(c, Container::Item { .. }));
                if !nested {
                    self.mark_blank();
                }
            }
            TagEnd::Item => {
                self.flush_inline();
                self.flush_pending_markers();
                self.containers.pop();
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.emit_table(&t);
                }
                self.mark_blank();
            }
            TagEnd::TableHead => {
                if let Some(t) = self.table.as_mut() {
                    t.in_head = false;
                    t.header_rows = t.rows.len();
                }
            }
            TagEnd::TableCell => {
                if let Some(t) = self.table.as_mut()
                    && let Some(cell) = t.cell.take()
                {
                    let cell = cell.trim().to_string();
                    match t.rows.last_mut() {
                        Some(row) => row.push(cell),
                        None => t.rows.push(vec![cell]),
                    }
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.inline.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.inline.pop();
                // The link's own text ends here; its ` (url)` is the link's
                // too.
                self.end_word();
                if let Some((url, start)) = self.links.pop() {
                    self.link_suffix(&url, start);
                }
                self.end_word();
                self.active.pop();
            }
            _ => {}
        }
    }

    // ---- inline content -------------------------------------------------

    fn current_style(&self) -> Style {
        let mut s = self
            .inline
            .iter()
            .fold(style::TEXT, |acc, st| acc.patch(*st));
        if self
            .containers
            .iter()
            .any(|c| matches!(c, Container::Quote))
        {
            s = s.patch(style::QUOTE);
        }
        s
    }

    fn text(&mut self, text: &str) {
        if let Some(code) = self.code.as_mut() {
            code.text.push_str(text);
            return;
        }
        if let Some(cell) = self.table.as_mut().and_then(|t| t.cell.as_mut()) {
            cell.push_str(text);
            return;
        }
        let st = self.current_style();
        for ch in text.chars() {
            match ch {
                '\n' => {
                    self.end_word();
                    self.toks.push(Tok::Break);
                }
                c if c.is_whitespace() => {
                    self.end_word();
                    if !matches!(self.toks.last(), Some(Tok::Space)) {
                        self.toks.push(Tok::Space);
                    }
                }
                c => self.push_char(c, st),
            }
        }
    }

    fn inline_code(&mut self, code: &str) {
        if let Some(cell) = self.table.as_mut().and_then(|t| t.cell.as_mut()) {
            cell.push_str(code);
            return;
        }
        let st = self.current_style().patch(self.theme.code);
        // Its own target (a click on a path in it opens it), unless a
        // link around it is the target already.
        let own = self.active.is_empty();
        if own {
            self.end_word();
            self.open_target(code.to_string());
        }
        // Spaces inside a code span do not break lines.
        for ch in code.chars() {
            self.push_char(ch, st);
        }
        if own {
            self.end_word();
            self.active.pop();
        }
    }

    fn push_char(&mut self, ch: char, st: Style) {
        let ch = match ch {
            '\t' => ' ',
            c if c.is_control() || is_bidi_control(c) => '\u{fffd}',
            c => c,
        };
        self.word_width += ch.width().unwrap_or(0);
        if self.word_target.is_none() {
            self.word_target = self.active.last().copied();
        }
        match self.word.last_mut() {
            Some((s, last)) if *last == st => s.push(ch),
            _ => self.word.push((ch.to_string(), st)),
        }
    }

    fn end_word(&mut self) {
        if self.word.is_empty() {
            return;
        }
        self.toks.push(Tok::Word {
            parts: std::mem::take(&mut self.word),
            width: std::mem::take(&mut self.word_width),
            target: self.word_target.take(),
        });
    }

    fn link_suffix(&mut self, url: &str, start: usize) {
        self.end_word();
        let text: String = self
            .toks
            .get(start..)
            .unwrap_or_default()
            .iter()
            .filter_map(|t| match t {
                Tok::Word { parts, .. } => {
                    Some(parts.iter().map(|(s, _)| s.as_str()).collect::<String>())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        if url.is_empty() || text == url || url.strip_prefix("mailto:") == Some(text.as_str()) {
            return;
        }
        self.toks.push(Tok::Space);
        let st = self.current_style().patch(style::LINK_URL);
        self.push_char('(', st);
        for ch in url.chars() {
            self.push_char(ch, st);
        }
        self.push_char(')', st);
        self.end_word();
    }

    /// Wrap pending inline tokens and emit them.
    fn flush_inline(&mut self) {
        self.end_word();
        if self.toks.is_empty() {
            return;
        }
        let toks = std::mem::take(&mut self.toks);
        let avail = self.avail();
        for (wrapped, line) in wrap_tokens(toks, avail) {
            // Where each target's pieces go on the line, after its prefix.
            let mut col = 0;
            let mut stretches: Vec<(usize, usize, usize)> = Vec::new();
            let mut spans = Vec::with_capacity(line.len());
            for (s, st, target) in line {
                let w = display_width(&s);
                if let Some(target) = target {
                    match stretches.last_mut() {
                        Some((t, _, to)) if *t == target && *to == col => *to += w,
                        _ => stretches.push((target, col, col + w)),
                    }
                }
                col += w;
                spans.push(Span::styled(s, st));
            }
            self.emit_text_line(spans, wrapped);
            let Some(emitted) = self.out.last() else {
                continue;
            };
            let prefix = emitted.line.width().saturating_sub(col);
            let line_at = self.out.len() - 1;
            for (target, from, to) in stretches {
                if let Some(text) = self.targets.get(target) {
                    self.hits.push(LinkHit {
                        line: line_at,
                        from: prefix + from,
                        to: prefix + to,
                        target: text.clone(),
                    });
                }
            }
        }
    }

    // ---- block content --------------------------------------------------

    /// A code block as on a plain screen: its fences faint, its lines in
    /// the code style, all from the left column with nothing before them
    /// and nothing after; a line wider than the code width goes on in the
    /// left column of the next row.
    fn emit_code(&mut self, code: OpenCode) {
        let faint = style::faint(&self.theme);
        self.push_row(
            Line::from(Span::styled(sanitize(&code.open), faint)),
            RowKind::Fence,
        );
        if !code.text.is_empty() {
            let body = code.text.strip_suffix('\n').unwrap_or(&code.text);
            for raw in body.split('\n') {
                for (i, piece) in hard_wrap(&sanitize(raw), self.code_width)
                    .into_iter()
                    .enumerate()
                {
                    let line = if piece.is_empty() {
                        Line::default()
                    } else {
                        Line::from(Span::styled(piece, self.theme.code_block))
                    };
                    self.push_row(line, RowKind::Code { wrapped: i > 0 });
                }
            }
        }
        if let Some(close) = code.close {
            self.push_row(
                Line::from(Span::styled(sanitize(&close), faint)),
                RowKind::Fence,
            );
        }
    }

    /// Lay a table out in the available width with nothing lost.
    ///
    /// Columns take their widest cell when that fits. When it does not, the
    /// widest columns shrink (narrow ones keep their width) and cell text wraps
    /// within its column, so one row spans several display lines with the
    /// separators on each. A table with more columns than can each get
    /// [`TABLE_MIN_COL`] columns is stacked instead: one `header: cell` line
    /// per cell, rows divided by a rule.
    fn emit_table(&mut self, t: &TableState) {
        let rows: Vec<Vec<String>> = t
            .rows
            .iter()
            .map(|row| row.iter().map(|c| sanitize(c)).collect())
            .collect();
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let mut natural = vec![0usize; cols];
        for row in &rows {
            for (w, cell) in natural.iter_mut().zip(row) {
                *w = (*w).max(display_width(cell));
            }
        }
        let avail = self.avail();
        let seps = display_width(TABLE_SEP) * (cols - 1);
        let Some(widths) = avail
            .checked_sub(seps)
            .and_then(|budget| fit_columns(&natural, budget))
        else {
            self.emit_stacked_table(&rows, t.header_rows);
            return;
        };
        let wrapped_rows: Vec<Vec<Vec<String>>> = rows
            .iter()
            .map(|row| {
                widths
                    .iter()
                    .enumerate()
                    .map(|(c, w)| wrap_text(row.get(c).map_or("", String::as_str), *w))
                    .collect()
            })
            .collect();
        let height_of =
            |wrapped: &Vec<Vec<String>>| wrapped.iter().map(Vec::len).max().unwrap_or(1);
        // A table with a wrapped row gets a rule between every two rows:
        // without it nothing says where one row's lines end and the next
        // row's begin. A table of one-line rows stays compact.
        let ruled = wrapped_rows.iter().any(|wrapped| height_of(wrapped) > 1);
        let rule = || {
            let sep = widths
                .iter()
                .map(|w| "─".repeat(*w))
                .collect::<Vec<_>>()
                .join("─┼─");
            vec![Span::styled(sep, style::TABLE_SEPARATOR)]
        };
        for (i, wrapped) in wrapped_rows.iter().enumerate() {
            let header = i < t.header_rows;
            let st = if header {
                style::TABLE_HEADER
            } else {
                style::TEXT
            };
            for line in 0..height_of(wrapped) {
                let text = widths
                    .iter()
                    .zip(wrapped)
                    .map(|(w, cell)| {
                        let part = cell.get(line).map_or("", String::as_str);
                        let pad = w.saturating_sub(display_width(part));
                        format!("{part}{}", " ".repeat(pad))
                    })
                    .collect::<Vec<_>>()
                    .join(TABLE_SEP);
                self.emit_line(vec![Span::styled(text.trim_end().to_string(), st)]);
            }
            let last = i + 1 == wrapped_rows.len();
            let after_header = header && i + 1 == t.header_rows;
            if after_header || (ruled && !header && !last) {
                self.emit_line(rule());
            }
        }
    }

    /// The degenerate table layout: every body cell on lines of its own,
    /// labelled with its column's header, rows divided by a rule.
    fn emit_stacked_table(&mut self, rows: &[Vec<String>], header_rows: usize) {
        let avail = self.avail();
        let labels: &[String] = header_rows
            .checked_sub(1)
            .and_then(|i| rows.get(i))
            .map_or(&[], Vec::as_slice);
        let body = rows.get(header_rows..).unwrap_or_default();
        // A table still streaming its first row shows its headers alone.
        let (body, labels) = if body.is_empty() {
            (rows, &[][..])
        } else {
            (body, labels)
        };
        for (r, row) in body.iter().enumerate() {
            if r > 0 {
                self.emit_line(vec![Span::styled(
                    "─".repeat(avail.min(8)),
                    style::TABLE_SEPARATOR,
                )]);
            }
            for (c, cell) in row.iter().enumerate() {
                let label = labels.get(c).map_or("", String::as_str);
                let text = if label.is_empty() {
                    cell.clone()
                } else {
                    format!("{label}: {cell}")
                };
                for (n, line) in wrap_text(&text, avail).into_iter().enumerate() {
                    // The label is bold where it sits whole on the first line.
                    match line.split_at_checked(label.len() + 1) {
                        Some((head, rest))
                            if n == 0 && !label.is_empty() && head == format!("{label}:") =>
                        {
                            self.emit_line(vec![
                                Span::styled(head.to_string(), style::TABLE_HEADER),
                                Span::styled(rest.to_string(), style::TEXT),
                            ]);
                        }
                        _ => self.emit_line(vec![Span::styled(line, style::TEXT)]),
                    }
                }
            }
        }
    }

    /// Emit a bare marker line for items that produced no content (e.g. `- ` while streaming).
    fn flush_pending_markers(&mut self) {
        if matches!(
            self.containers.last(),
            Some(Container::Item {
                marker_pending: true,
                ..
            })
        ) {
            self.emit_line(Vec::new());
        }
    }

    fn mark_blank(&mut self) {
        self.pending_blank = Some(self.containers.len());
    }

    /// Columns available for content after the container prefix.
    fn avail(&self) -> usize {
        let prefix: usize = self
            .containers
            .iter()
            .map(|c| match c {
                Container::Quote => display_width(QUOTE_BAR),
                Container::List { .. } => 0,
                Container::Item { width, .. } => *width,
            })
            .sum();
        self.width.saturating_sub(prefix).max(1)
    }

    /// Build the prefix for the first `depth` containers. With `consume`, pending
    /// item markers are printed (once); otherwise items contribute spaces.
    fn prefix(&mut self, depth: usize, consume: bool) -> Vec<Span<'static>> {
        let quote = self
            .containers
            .iter()
            .any(|c| matches!(c, Container::Quote));
        let mut spans = Vec::new();
        let mut pad = String::new();
        for c in self.containers.iter_mut().take(depth) {
            match c {
                Container::Quote => {
                    if !pad.is_empty() {
                        spans.push(Span::raw(std::mem::take(&mut pad)));
                    }
                    spans.push(Span::styled(QUOTE_BAR, style::faint(&self.theme)));
                }
                Container::List { .. } => {}
                Container::Item {
                    marker,
                    width,
                    marker_pending,
                } => {
                    if consume && *marker_pending {
                        *marker_pending = false;
                        if !pad.is_empty() {
                            spans.push(Span::raw(std::mem::take(&mut pad)));
                        }
                        let mut st = self.theme.accent;
                        if quote {
                            st = st.patch(style::QUOTE);
                        }
                        spans.push(Span::styled(marker.clone(), st));
                    } else {
                        pad.extend(std::iter::repeat_n(' ', *width));
                    }
                }
            }
        }
        if !pad.is_empty() {
            spans.push(Span::raw(pad));
        }
        spans
    }

    fn emit_line(&mut self, content: Vec<Span<'static>>) {
        self.emit_text_line(content, false);
    }

    /// A row of `content` behind its containers' prefix; `wrapped`: it
    /// goes on with the line of the row above.
    fn emit_text_line(&mut self, content: Vec<Span<'static>>, wrapped: bool) {
        self.blank_if_pending();
        let spans = self.prefix(self.containers.len(), true);
        let prefix = spans.iter().map(Span::width).sum();
        let mut spans = spans;
        spans.extend(content);
        self.out.push(MdRow {
            line: Line::from(spans),
            kind: RowKind::Text { prefix, wrapped },
        });
    }

    /// A row with nothing before it (a code block's).
    fn push_row(&mut self, line: Line<'static>, kind: RowKind) {
        self.blank_if_pending();
        self.out.push(MdRow { line, kind });
    }

    /// The blank separator line asked for, if any.
    fn blank_if_pending(&mut self) {
        if let Some(depth) = self.pending_blank.take()
            && !self.out.is_empty()
        {
            let depth = depth.min(self.containers.len());
            let mut blank = self.prefix(depth, false);
            // Trailing padding on a blank line is noise.
            if matches!(blank.last(), Some(s) if s.content.trim().is_empty() && s.style == Style::default())
            {
                blank.pop();
            }
            let prefix = blank.iter().map(Span::width).sum();
            self.out.push(MdRow {
                line: Line::from(blank),
                kind: RowKind::Text {
                    prefix,
                    wrapped: false,
                },
            });
        }
    }
}

/// `line` broken into pieces at most `width` columns wide, by character
/// (a code line: nothing is dropped, nothing added). An empty line is one
/// empty piece.
fn hard_wrap(line: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0;
    for ch in line.chars() {
        let cw = ch.width().unwrap_or(0);
        if cur_w + cw > width && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            cur_w = 0;
        }
        cur.push(ch);
        cur_w += cw;
    }
    out.push(cur);
    out
}

/// Narrowest a shrunk table column gets before the table is stacked instead.
const TABLE_MIN_COL: usize = 6;

/// Column widths for a table whose cells are `natural` wide, within `budget`
/// columns (the separators already taken off).
///
/// The natural widths when they fit. Otherwise every column wider than a cap
/// is cut to it, the cap as large as the budget allows (the spare columns go
/// one each to the cut columns), so narrow columns keep their width. `None`
/// when even a cap of [`TABLE_MIN_COL`] does not fit.
fn fit_columns(natural: &[usize], budget: usize) -> Option<Vec<usize>> {
    let used = |cap: usize| natural.iter().map(|w| (*w).min(cap)).sum::<usize>();
    let max = natural.iter().copied().max().unwrap_or(0);
    if used(max) <= budget {
        return Some(natural.to_vec());
    }
    if used(TABLE_MIN_COL) > budget {
        return None;
    }
    // used(lo) fits, used(hi) does not.
    let (mut lo, mut hi) = (TABLE_MIN_COL, max);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if used(mid) <= budget {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let mut spare = budget - used(lo);
    Some(
        natural
            .iter()
            .map(|w| {
                if *w > lo && spare > 0 {
                    spare -= 1;
                    lo + 1
                } else {
                    (*w).min(lo)
                }
            })
            .collect(),
    )
}

/// A wrapped line's piece: its text, its style and the target it belongs
/// to.
type Piece = (String, Style, Option<usize>);

/// Greedy word wrap of inline tokens into lines of at most `avail` columns,
/// each with whether it goes on with the line before (a soft wrap, not a
/// break of the source's).
fn wrap_tokens(toks: Vec<Tok>, avail: usize) -> Vec<(bool, Vec<Piece>)> {
    let avail = avail.max(1);
    let mut lines: Vec<(bool, Vec<Piece>)> = Vec::new();
    let mut cur: Vec<Piece> = Vec::new();
    let mut cur_w = 0usize;
    let mut space = false;
    // Whether the line being built goes on with the one before.
    let mut wraps = false;
    for tok in toks {
        match tok {
            Tok::Space => space = cur_w > 0,
            Tok::Break => {
                lines.push((wraps, std::mem::take(&mut cur)));
                wraps = false;
                cur_w = 0;
                space = false;
            }
            Tok::Word {
                parts,
                width,
                target,
            } => {
                let sp = usize::from(space && cur_w > 0);
                space = false;
                let pieces = parts.into_iter().map(|(text, st)| (text, st, target));
                if cur_w + sp + width <= avail {
                    if sp == 1 {
                        cur.push((" ".to_string(), Style::default(), None));
                    }
                    cur.extend(pieces);
                    cur_w += sp + width;
                    continue;
                }
                if cur_w > 0 {
                    lines.push((wraps, std::mem::take(&mut cur)));
                    wraps = true;
                    cur_w = 0;
                }
                if width <= avail {
                    cur = pieces.collect();
                    cur_w = width;
                    continue;
                }
                for (text, st, target) in pieces {
                    for ch in text.chars() {
                        let cw = ch.width().unwrap_or(0);
                        if cur_w + cw > avail && cur_w > 0 {
                            lines.push((wraps, std::mem::take(&mut cur)));
                            wraps = true;
                            cur_w = 0;
                        }
                        match cur.last_mut() {
                            Some((s, last, _)) if *last == st => s.push(ch),
                            _ => cur.push((ch.to_string(), st, target)),
                        }
                        cur_w += cw;
                    }
                }
            }
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push((wraps, cur));
    }
    lines
}

/// Replace characters that would corrupt the terminal when written into a cell.
///
/// Tabs expand to spaces, carriage returns are dropped and every other control
/// character (including ESC) becomes `�`. Newlines are preserved.
pub fn sanitize(text: &str) -> String {
    crate::text::sanitize(text, TAB_WIDTH)
}

pub(crate) use crate::text::is_bidi_control;

/// `lines` with every bidirectional control in a span replaced by `�`: the
/// one pass at each boundary where lines reach the screen (a block's lines,
/// a dialog's, the status bar), whatever built their spans. The terminal
/// buffer drops only `char::is_control` (Cc); these are Cf.
#[must_use]
pub fn without_bidi(mut lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    for line in &mut lines {
        line_without_bidi(line);
    }
    lines
}

/// [`without_bidi`] for one line.
pub fn line_without_bidi(line: &mut Line<'static>) {
    for span in &mut line.spans {
        if span.content.chars().any(is_bidi_control) {
            span.content = std::borrow::Cow::Owned(
                span.content
                    .chars()
                    .map(|c| if is_bidi_control(c) { '\u{fffd}' } else { c })
                    .collect(),
            );
        }
    }
}

/// Sanitize `text` and greedily word-wrap every line to at most `width` columns.
///
/// Words longer than `width` are hard-broken. An empty input yields one empty line.
pub fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let clean = sanitize(text);
    let mut out = Vec::new();
    for line in clean.split('\n') {
        wrap_line(line, width, &mut out);
    }
    out
}

/// Display width of a string in terminal columns.
pub fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Truncate `s` to at most `width` columns, appending `…` when shortened.
pub fn truncate_to_width(s: &str, width: usize) -> String {
    if display_width(s) <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw + 1 > width {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

fn push_trimmed(out: &mut Vec<String>, cur: &mut String) {
    let trimmed_len = cur.trim_end_matches(' ').len();
    cur.truncate(trimmed_len);
    out.push(std::mem::take(cur));
}

fn wrap_line(line: &str, width: usize, out: &mut Vec<String>) {
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for word in line.split_inclusive(' ') {
        let word_w = display_width(word);
        let visible_w = display_width(word.trim_end_matches(' '));
        if cur_w + visible_w <= width {
            cur.push_str(word);
            cur_w += word_w;
            continue;
        }
        if cur.trim_end_matches(' ').is_empty() {
            cur.clear();
        } else {
            push_trimmed(out, &mut cur);
        }
        cur_w = 0;
        if visible_w > width {
            for ch in word.chars() {
                let cw = ch.width().unwrap_or(0);
                if cur_w + cw > width && !cur.is_empty() {
                    push_trimmed(out, &mut cur);
                    cur_w = 0;
                }
                cur.push(ch);
                cur_w += cw;
            }
        } else {
            cur.push_str(word);
            cur_w = word_w;
        }
    }
    push_trimmed(out, &mut cur);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn wraps_on_word_boundaries() {
        assert_eq!(wrap_text("hello world foo", 11), vec!["hello world", "foo"]);
    }

    #[test]
    fn hard_breaks_long_words() {
        assert_eq!(wrap_text("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn keeps_blank_lines_and_leading_indent() {
        assert_eq!(wrap_text("a\n\n  b", 10), vec!["a", "", "  b"]);
    }

    #[test]
    fn sanitizes_control_characters() {
        assert_eq!(sanitize("a\tb\r\n\x1b[31m"), "a    b\n\u{fffd}[31m");
    }

    #[test]
    fn sanitizes_bidi_overrides_and_isolates() {
        for c in ('\u{202A}'..='\u{202E}').chain('\u{2066}'..='\u{2069}') {
            assert_eq!(
                sanitize(&format!("a{c}b")),
                "a\u{fffd}b",
                "{:04X}",
                u32::from(c)
            );
        }
        // Other format characters (a zero-width joiner) are left alone.
        assert_eq!(sanitize("a\u{200D}b"), "a\u{200D}b");
        assert!(
            wrap_text("x\u{202E}gnp.exe", 40)
                .concat()
                .contains('\u{fffd}')
        );
    }

    #[test]
    fn wide_characters_respect_width() {
        let lines = wrap_text("日本語テキスト", 6);
        assert!(lines.iter().all(|l| display_width(l) <= 6));
        assert_eq!(lines.concat(), "日本語テキスト");
    }

    #[test]
    fn truncation_helpers() {
        assert_eq!(truncate_to_width("abcdef", 4), "abc…");
        assert_eq!(truncate_to_width("abc", 4), "abc");
    }

    #[test]
    fn render_markdown_wraps() {
        assert_eq!(render_markdown("one two three", 7).len(), 2);
    }

    fn texts(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn md(src: &str, width: u16) -> Vec<String> {
        texts(&render_markdown(src, width))
    }

    fn span_style(lines: &[Line<'_>], needle: &str) -> Style {
        lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains(needle))
            .map(|s| s.style)
            .unwrap_or_else(|| panic!("no span containing {needle:?}"))
    }

    #[test]
    fn headings_are_styled_and_distinguished() {
        let lines = render_markdown("# Title\n\n## Sub\n\n### Small\n\nbody", 40);
        assert_eq!(
            texts(&lines),
            vec!["Title", "", "Sub", "", "Small", "", "body"]
        );
        let h1 = span_style(&lines, "Title");
        let h2 = span_style(&lines, "Sub");
        assert!(h1.add_modifier.contains(Modifier::BOLD));
        assert!(h2.add_modifier.contains(Modifier::BOLD));
        assert_ne!(h1, h2);
        assert_eq!(h1, style::H1);
        assert_eq!(h2, style::H2);
    }

    #[test]
    fn paragraph_wraps_at_width_20() {
        let out = md(
            "The quick brown fox jumps over the lazy dog and keeps running far away.",
            20,
        );
        assert_eq!(
            out,
            vec![
                "The quick brown fox",
                "jumps over the lazy",
                "dog and keeps",
                "running far away.",
            ]
        );
        assert!(out.iter().all(|l| display_width(l) <= 20));
    }

    #[test]
    fn inline_styles() {
        let lines = render_markdown("a *em* **strong** ~~gone~~ `code here`", 80);
        assert_eq!(texts(&lines), vec!["a em strong gone code here"]);
        assert!(
            span_style(&lines, "em")
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert!(
            span_style(&lines, "strong")
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            span_style(&lines, "gone")
                .add_modifier
                .contains(Modifier::CROSSED_OUT)
        );
        assert_eq!(span_style(&lines, "code here").fg, style::INLINE_CODE.fg);
    }

    #[test]
    fn nested_lists_indent() {
        let out = md(
            "- one\n  - inner a\n  - inner b\n- two\n\n1. first\n2. second",
            40,
        );
        assert_eq!(
            out,
            vec![
                "• one",
                "  ◦ inner a",
                "  ◦ inner b",
                "• two",
                "",
                "1. first",
                "2. second",
            ]
        );
    }

    #[test]
    fn list_items_wrap_under_their_text() {
        let out = md("- alpha beta gamma delta", 12);
        assert_eq!(out, vec!["• alpha beta", "  gamma", "  delta"]);
    }

    fn kinds(src: &str, width: u16, code_width: u16) -> Vec<(String, RowKind)> {
        render_markdown_rows(src, width, code_width, &crate::ui::theme::TERMINAL)
            .into_iter()
            .map(|row| (texts(std::slice::from_ref(&row.line)).remove(0), row.kind))
            .collect()
    }

    /// A fenced block is drawn as on a plain screen: its fence as written
    /// (the language with it), faint; the code from the left column with
    /// nothing before it and no padding after; the closing fence faint.
    #[test]
    fn a_fenced_block_is_its_fences_and_its_code_from_the_left_column() {
        let src = "```rust\nfn main() {\n    let x = 1;\n}\n```\nafter";
        let lines = render_markdown(src, 40);
        assert_eq!(
            texts(&lines),
            vec![
                "```rust",
                "fn main() {",
                "    let x = 1;",
                "}",
                "```",
                "",
                "after"
            ]
        );
        let faint = style::faint(&crate::ui::theme::TERMINAL);
        assert_eq!(lines[0].spans.len(), 1);
        assert_eq!(lines[0].spans[0].style, faint);
        assert_eq!(lines[4].spans[0].style, faint);
        // The code row is one span, the code's own, in the code colour,
        // with no background.
        assert_eq!(lines[2].spans.len(), 1);
        assert_eq!(lines[2].spans[0].content, "    let x = 1;");
        assert_eq!(span_style(&lines, "fn main").fg, style::CODE_BLOCK.fg);
        assert_eq!(span_style(&lines, "fn main").bg, None);
        let k = kinds(src, 40, 40);
        assert_eq!(k[0].1, RowKind::Fence);
        assert_eq!(k[1].1, RowKind::Code { wrapped: false });
        assert_eq!(k[4].1, RowKind::Fence);
        assert!(!k[6].1.is_code());
    }

    /// `~~~` fences stay `~~~`, a longer fence stays as long.
    #[test]
    fn a_tilde_or_longer_fence_is_shown_as_written() {
        assert_eq!(md("~~~sh\nls -l\n~~~", 40), vec!["~~~sh", "ls -l", "~~~"]);
        assert_eq!(
            md("````md\n```\ninner\n```\n````", 40),
            vec!["````md", "```", "inner", "```", "````"]
        );
    }

    /// An indented block has no fence of its own: it gets plain ones.
    #[test]
    fn an_indented_block_gets_plain_fences() {
        assert_eq!(
            md("text\n\n    indented\n      more", 40),
            vec!["text", "", "```", "indented", "  more", "```"]
        );
    }

    /// Copyability wins over nesting: a block in a list item or a quote is
    /// drawn from the left column too, its fences marking it.
    #[test]
    fn a_block_nested_in_a_list_or_a_quote_is_drawn_from_the_left_column() {
        assert_eq!(
            md("- run this:\n\n  ```sh\n  make test\n  ```\n- done", 40),
            vec!["• run this:", "", "```sh", "make test", "```", "", "• done"]
        );
        assert_eq!(
            md("> quoted:\n>\n> ```\n> x = 1\n> ```", 40),
            vec!["│ quoted:", "│ ", "```", "x = 1", "```"]
        );
        // A block that is an item's first content: the marker on its own
        // line first.
        assert_eq!(md("- ```\n  a\n  ```", 40), vec!["• ", "```", "a", "```"]);
    }

    /// A line wider than the code width goes on in the left column of the
    /// next row, nothing added; the code width is its own.
    #[test]
    fn a_long_code_line_wraps_to_the_left_column() {
        let src = "```\nabcdefghij klm\n```";
        let k = kinds(src, 4, 6);
        assert_eq!(
            k,
            vec![
                ("```".to_string(), RowKind::Fence),
                ("abcdef".to_string(), RowKind::Code { wrapped: false }),
                ("ghij k".to_string(), RowKind::Code { wrapped: true }),
                ("lm".to_string(), RowKind::Code { wrapped: true }),
                ("```".to_string(), RowKind::Fence),
            ]
        );
        // Wide characters never split or overflow.
        assert_eq!(md("```\n日本語\n```", 4), vec!["```", "日本", "語", "```"]);
    }

    /// Tabs in code are drawn as four spaces (`sanitize`), as before.
    #[test]
    fn a_tab_in_code_is_drawn_as_four_spaces() {
        assert_eq!(md("```\n\tx\n```", 40), vec!["```", "    x", "```"]);
    }

    /// In the `mono` theme the code has no colour at all.
    #[test]
    fn the_mono_theme_draws_code_without_colour() {
        let lines = render_markdown_in("```\nls\n```", 40, &crate::ui::theme::MONO);
        let code = span_style(&lines, "ls");
        assert_eq!((code.fg, code.bg), (None, None));
    }

    /// A soft-wrapped prose row says it goes on with the row above; a row
    /// after a line break of the source does not.
    #[test]
    fn prose_rows_say_whether_they_are_soft_wrapped() {
        let k = kinds("one two three\nfour", 8, 8);
        let wrapped: Vec<(&str, bool)> = k
            .iter()
            .map(|(text, kind)| match kind {
                RowKind::Text { wrapped, .. } => (text.as_str(), *wrapped),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            wrapped,
            vec![("one two", false), ("three", true), ("four", false)]
        );
        let k = kinds("- alpha beta gamma", 12, 12);
        assert_eq!(
            k[1],
            (
                "  gamma".to_string(),
                RowKind::Text {
                    prefix: 2,
                    wrapped: true
                }
            )
        );
    }

    /// `/copy code` reads the blocks with the renderer's parser: each
    /// block's text between its fences, its language, an open one too.
    #[test]
    fn code_blocks_are_read_as_written() {
        let blocks = code_blocks(
            "a\n\n```bash title\necho hi\n```\n\n    plain\n\n- x\n\n  ~~~\n  a\n  b\n  ~~~\n\n```py\nopen(",
        );
        assert_eq!(
            blocks,
            vec![
                CodeText {
                    lang: Some("bash".into()),
                    text: "echo hi\n".into()
                },
                CodeText {
                    lang: None,
                    text: "plain\n".into()
                },
                CodeText {
                    lang: None,
                    text: "a\nb\n".into()
                },
                CodeText {
                    lang: Some("py".into()),
                    text: "open(".into()
                },
            ]
        );
        assert!(code_blocks("no `code` block").is_empty());
    }

    #[test]
    fn unclosed_fence_while_streaming_does_not_panic() {
        let full =
            "Intro **bold\n\n```py\nprint('x')\n  y = [1,\n\n> quote *open\n| a | b |\n|---|";
        for end in 0..=full.len() {
            if !full.is_char_boundary(end) {
                continue;
            }
            for w in [0, 1, 5, 40] {
                assert!(!render_markdown(&full[..end], w).is_empty());
            }
        }
        // An open block shows its fence and its lines so far; the closing
        // fence only once written.
        assert_eq!(
            md("```\nstill streaming", 40),
            vec!["```", "still streaming"]
        );
        assert_eq!(md("```sh", 40), vec!["```sh"]);
        assert_eq!(md("```sh\nls\n``", 40), vec!["```sh", "ls", "``"]);
        assert_eq!(md("```sh\nls\n```", 40), vec!["```sh", "ls", "```"]);
    }

    #[test]
    fn links_show_text_and_dim_url() {
        let lines = render_markdown("see [docs](https://x.dev/a) and <https://y.dev>", 80);
        assert_eq!(
            texts(&lines),
            vec!["see docs (https://x.dev/a) and https://y.dev"]
        );
        assert!(
            span_style(&lines, "(https://x.dev/a)")
                .add_modifier
                .contains(Modifier::DIM)
        );
        assert_eq!(span_style(&lines, "docs").fg, style::LINK.fg);
    }

    #[test]
    fn block_quote_rule_and_table() {
        let out = md(
            "> quoted text\n\n---\n\n| a | bb |\n|---|---|\n| 1 | 2 |",
            20,
        );
        assert_eq!(
            out,
            vec![
                "│ quoted text",
                "",
                "────────────────────",
                "",
                "a │ bb",
                "──┼───",
                "1 │ 2",
            ]
        );
        let lines = render_markdown("> q", 20);
        assert!(span_style(&lines, "q").add_modifier.contains(Modifier::DIM));
    }

    /// Every word of `text` appears, in order, in the joined rendered rows.
    fn all_words_present(out: &[String], text: &str) -> bool {
        let joined = out.join(" ");
        text.split_whitespace().all(|w| joined.contains(w))
    }

    #[test]
    fn table_that_fits_renders_at_natural_widths() {
        let src = "| name | role |\n|---|---|\n| ann | admin |\n| bob | dev |";
        assert_eq!(
            md(src, 40),
            vec!["name │ role", "─────┼──────", "ann  │ admin", "bob  │ dev"]
        );
    }

    #[test]
    fn wide_table_wraps_cells_within_their_columns() {
        let long = "the quick brown fox jumps over the lazy dog";
        let src = format!("| id | text | note |\n|---|---|---|\n| 1 | {long} | ok |");
        let lines = render_markdown(&src, 30);
        let out = texts(&lines);
        assert!(out.iter().all(|l| display_width(l) <= 30), "{out:#?}");
        assert!(all_words_present(&out, long), "{out:#?}");
        // Narrow columns keep their width; the wide one wraps over rows that
        // each carry both separators.
        assert_eq!(out[0], format!("id │ text{} │ note", " ".repeat(14)));
        let body = &out[2..];
        assert!(body.len() > 1, "{out:#?}");
        assert!(body.iter().all(|l| l.matches('│').count() == 2), "{out:#?}");
        assert!(body[0].starts_with("1  │ the quick"), "{out:#?}");
        assert!(body[0].ends_with("│ ok"), "{out:#?}");
        assert_eq!(span_style(&lines, "note"), style::TABLE_HEADER);
        assert_eq!(span_style(&lines, "─┼─"), style::TABLE_SEPARATOR);
    }

    /// A table with a wrapped row has a rule between every two body rows
    /// (and none after the last), so each row's lines are told apart; a
    /// table whose rows all fit on one line stays compact.
    #[test]
    fn a_table_with_a_wrapped_row_rules_its_rows_apart() {
        let long = "the quick brown fox jumps over the lazy dog again and again";
        let src = format!("| id | text |\n|---|---|\n| 1 | {long} |\n| 2 | short |\n| 3 | last |");
        let out = md(&src, 30);
        let rules: Vec<usize> = out
            .iter()
            .enumerate()
            .filter(|(_, l)| l.contains("─┼─"))
            .map(|(i, _)| i)
            .collect();
        // Under the header, after row 1 and after row 2; not after row 3.
        assert_eq!(rules.len(), 3, "{out:#?}");
        assert_eq!(rules[0], 1, "{out:#?}");
        let row2 = out
            .iter()
            .position(|l| l.starts_with("2  │ short"))
            .unwrap();
        assert_eq!(rules[1] + 1, row2, "{out:#?}");
        assert_eq!(rules[2], row2 + 1, "{out:#?}");
        assert!(out.last().unwrap().starts_with("3  │ last"), "{out:#?}");
        assert!(out.iter().all(|l| display_width(l) <= 30), "{out:#?}");
        // One-line rows: only the header's rule.
        let compact = md("| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |", 30);
        assert_eq!(
            compact.iter().filter(|l| l.contains("─┼─")).count(),
            1,
            "{compact:#?}"
        );
    }

    #[test]
    fn wide_table_hard_breaks_an_unbreakable_token() {
        let token = "x".repeat(70);
        let src = format!("| k | v |\n|---|---|\n| a | {token} |");
        let out = md(&src, 24);
        assert!(out.iter().all(|l| display_width(l) <= 24), "{out:#?}");
        let pieces: String = out[2..]
            .iter()
            .map(|l| l.rsplit("│ ").next().unwrap_or("").trim())
            .collect();
        assert_eq!(pieces, token);
    }

    #[test]
    fn wide_table_keeps_wide_characters_within_the_width() {
        let src = "| 列 | 説明 |\n|---|---|\n| 一 | 日本語のとても長い説明文がここに入ります |";
        let out = md(src, 20);
        assert!(out.iter().all(|l| display_width(l) <= 20), "{out:#?}");
        let joined: String = out[2..]
            .iter()
            .map(|l| l.rsplit("│ ").next().unwrap_or("").trim())
            .collect();
        assert_eq!(joined, "日本語のとても長い説明文がここに入ります");
    }

    #[test]
    fn table_too_narrow_for_its_columns_is_stacked() {
        let src =
            "| a | b | c | d |\n|---|---|---|---|\n| one | two | three | four |\n| 5 | 6 | 7 | 8 |";
        let lines = render_markdown(src, 12);
        let out = texts(&lines);
        assert_eq!(
            out,
            vec![
                "a: one",
                "b: two",
                "c: three",
                "d: four",
                "────────",
                "a: 5",
                "b: 6",
                "c: 7",
                "d: 8"
            ]
        );
        assert_eq!(span_style(&lines, "a:"), style::TABLE_HEADER);
        assert_eq!(span_style(&lines, "one"), style::TEXT);
    }

    #[test]
    fn table_relays_out_at_each_width() {
        let src = "| col | words |\n|---|---|\n| x | alpha beta gamma delta epsilon |";
        let wide = md(src, 80);
        assert_eq!(wide.len(), 3);
        for w in [16, 20, 30, 80] {
            let out = md(src, w);
            assert!(
                out.iter().all(|l| display_width(l) <= usize::from(w)),
                "{w}: {out:#?}"
            );
            assert!(
                all_words_present(&out, "col words x alpha beta gamma delta epsilon"),
                "{w}: {out:#?}"
            );
        }
    }

    #[test]
    fn streaming_table_prefixes_never_panic_and_stay_within_the_width() {
        let src = "| id | 名前 | description |\n|---|:-:|---|\n| 1 | 日本 | a long cell that wraps |\n| 2 | x |";
        let ends: Vec<usize> = src
            .char_indices()
            .map(|(i, _)| i)
            .chain([src.len()])
            .collect();
        for end in ends {
            let prefix = src.get(..end).unwrap_or_default();
            for w in [0u16, 1, 5, 12, 20, 80] {
                let out = md(prefix, w);
                let limit = usize::from(w).max(2);
                assert!(
                    out.iter().all(|l| display_width(l) <= limit),
                    "{w} {prefix:?}: {out:#?}"
                );
            }
        }
    }

    #[test]
    fn stacked_table_in_a_list_item_keeps_every_cell() {
        let src = "- item\n\n  | a | b | c |\n  |---|---|---|\n  | one | two | three |";
        let out = md(src, 14);
        assert!(all_words_present(&out, "one two three"), "{out:#?}");
        assert!(out.iter().all(|l| display_width(l) <= 14), "{out:#?}");
    }

    #[test]
    fn zero_width_never_panics() {
        for src in ["", "word", "# h\n- a\n  - b\n\n```\ncode\n```", "> > deep"] {
            let lines = render_markdown(src, 0);
            assert!(!lines.is_empty());
        }
        assert_eq!(md("ab", 0), vec!["a", "b"]);
    }

    #[test]
    fn soft_breaks_are_kept_and_control_chars_sanitized() {
        assert_eq!(md("one\ntwo", 40), vec!["one", "two"]);
        assert_eq!(md("a\u{1b}[31mb", 40), vec!["a\u{fffd}[31mb"]);
    }

    /// Review 9 (with its H1): an answer nested very deep (quotes, lists,
    /// brackets, emphasis) renders on a small stack: the parser keeps its
    /// tree in an arena and this pass over its events is linear.
    #[test]
    fn deeply_nested_markdown_renders_on_a_small_stack() {
        let deep = 20_000;
        let texts = [
            format!("{} x", ">".repeat(deep)),
            (0..2_000).fold(String::new(), |mut list, n| {
                list.push_str(&"  ".repeat(n));
                list.push_str("- x\n");
                list
            }),
            format!("{}x{}", "[".repeat(deep), "](u)".repeat(deep)),
            format!("{}x{}", "*_".repeat(deep), "_*".repeat(deep)),
        ];
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                for text in &texts {
                    assert!(!render_markdown(text, 80).is_empty());
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
