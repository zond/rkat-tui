//! Syntax highlighting of a file preview (the side pane's file tabs),
//! onto the theme's own roles ([`crate::ui::theme::Theme`]'s `syn_*`),
//! never a third-party colour theme.
//!
//! The grammars are two-face's (bat's syntaxes, parsed by syntect with
//! the pure-Rust `fancy-regex`), loaded once per process
//! ([`SYNTAXES`]). A file is parsed line by line and each piece of text
//! gets the [`SynRole`] of the innermost scope of its scope stack that
//! [`ROLES`] names (`comment…`, `string…`, `keyword…`, …), else plain.
//! The result holds roles, not colours: the theme in force colours it at
//! draw time, so a cached highlight survives a `/theme` change.
//!
//! [`highlight`] is slow (regular expressions over the whole file): it
//! runs off the UI thread, in a blocking task the UI loop starts for a
//! [`crate::ui::LocalEffect::Highlight`], and its answer comes back as a
//! [`crate::ui::Msg::Highlighted`]. A file over [`HIGHLIGHT_MAX_BYTES`]
//! is never highlighted (shown plain, and the tab says so).

use std::sync::{Arc, LazyLock};

use two_face::re_exports::syntect::parsing::{
    ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet,
};

/// The largest text highlighted; a longer one shows plain.
pub const HIGHLIGHT_MAX_BYTES: usize = 256 * 1024;

/// A line longer than this is shown plain (a regular expression over a
/// minified file's one line can take seconds); the lines after it go on
/// highlighted.
const LINE_MAX_BYTES: usize = 4 * 1024;

/// The grammars, loaded on first use (about 1 MB, a few tens of
/// milliseconds), once per process.
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// What a highlighted piece of text is: the theme role it is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SynRole {
    /// Drawn as the file's other text.
    Plain,
    Comment,
    /// A string or character literal.
    String,
    /// A keyword or a storage modifier (`fn`, `pub`, `if`).
    Keyword,
    /// A number or another constant (`true`, `None`).
    Number,
    /// A function's name, where it is defined or called.
    Function,
    /// A type's name.
    Type,
}

/// One highlighted line: its pieces in order, without the line break.
pub type HlLine = Vec<(SynRole, String)>;

/// A file's highlighted lines, shared between the cache and the frames.
pub type Highlighted = Arc<[HlLine]>;

/// The scope prefixes that decide a role, the more specific before the
/// prefix they share (the first that is a prefix of a scope wins).
const ROLES: &[(&str, SynRole)] = &[
    ("comment", SynRole::Comment),
    ("punctuation.definition.comment", SynRole::Comment),
    ("string", SynRole::String),
    ("constant.character", SynRole::String),
    ("markup.raw", SynRole::String),
    ("constant", SynRole::Number),
    ("keyword.operator", SynRole::Plain),
    ("keyword", SynRole::Keyword),
    ("storage", SynRole::Keyword),
    ("markup.heading", SynRole::Keyword),
    ("entity.name.function", SynRole::Function),
    ("support.function", SynRole::Function),
    ("variable.function", SynRole::Function),
    ("entity.other.attribute-name", SynRole::Function),
    ("entity.name", SynRole::Type),
    ("support.type", SynRole::Type),
    ("support.class", SynRole::Type),
    ("entity.other.inherited-class", SynRole::Type),
];

/// [`ROLES`] as scopes (a prefix that does not parse is left out).
static ROLE_SCOPES: LazyLock<Vec<(Scope, SynRole)>> = LazyLock::new(|| {
    ROLES
        .iter()
        .filter_map(|(prefix, role)| Scope::new(prefix).ok().map(|scope| (scope, *role)))
        .collect()
});

/// The role of the innermost scope of `stack` that [`ROLES`] names.
fn role_of(stack: &[Scope]) -> SynRole {
    stack
        .iter()
        .rev()
        .find_map(|scope| {
            ROLE_SCOPES
                .iter()
                .find(|(prefix, _)| prefix.is_prefix_of(*scope))
                .map(|(_, role)| *role)
        })
        .unwrap_or(SynRole::Plain)
}

/// The grammar of the file named `name` (a path or a file name): by its
/// whole file name (`Makefile`, `Dockerfile`), its extension, then its
/// first line (`#!/bin/sh`). `None`: none known.
fn syntax_for<'s>(set: &'s SyntaxSet, name: &str, first_line: &str) -> Option<&'s SyntaxReference> {
    let file = std::path::Path::new(name)
        .file_name()
        .and_then(|file| file.to_str())
        .unwrap_or(name);
    let extension = std::path::Path::new(file)
        .extension()
        .and_then(|ext| ext.to_str());
    set.find_syntax_by_extension(file)
        .or_else(|| extension.and_then(|ext| set.find_syntax_by_extension(ext)))
        .or_else(|| set.find_syntax_by_first_line(first_line))
        .filter(|syntax| syntax.name != "Plain Text")
}

/// `text`, the content of the file named `name`, as highlighted lines
/// (one per line of `text`); `None` when no grammar knows the file, or
/// the text is over [`HIGHLIGHT_MAX_BYTES`]. A line the grammar fails on
/// ends the highlighting: it and the rest show plain.
#[must_use]
pub fn highlight(name: &str, text: &str) -> Option<Highlighted> {
    if text.len() > HIGHLIGHT_MAX_BYTES {
        return None;
    }
    let set = &*SYNTAXES;
    let first = text.lines().next().unwrap_or_default();
    let syntax = syntax_for(set, name, first)?;
    let mut state = Some(ParseState::new(syntax));
    let mut stack = ScopeStack::new();
    let mut out: Vec<HlLine> = Vec::new();
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        let parsed = match state.as_mut() {
            Some(parser) if line.len() <= LINE_MAX_BYTES => parser.parse_line(line, set).ok(),
            _ => None,
        };
        let Some(ops) = parsed else {
            if line.len() <= LINE_MAX_BYTES {
                // The grammar failed: the rest is plain.
                state = None;
            }
            out.push(vec![(SynRole::Plain, bare.to_string())]);
            continue;
        };
        let mut pieces: HlLine = Vec::new();
        let mut at = 0;
        for (offset, op) in &ops {
            let end = (*offset).min(bare.len());
            if end > at
                && let Some(piece) = bare.get(at..end)
            {
                push_piece(&mut pieces, role_of(stack.as_slice()), piece);
                at = end;
            }
            if stack.apply(op).is_err() {
                stack = ScopeStack::new();
            }
        }
        if let Some(rest) = bare.get(at..)
            && !rest.is_empty()
        {
            push_piece(&mut pieces, role_of(stack.as_slice()), rest);
        }
        out.push(pieces);
    }
    Some(out.into())
}

/// Append `text` as `role` to `pieces`, joining it to the last piece of
/// the same role.
fn push_piece(pieces: &mut HlLine, role: SynRole, text: &str) {
    match pieces.last_mut() {
        Some((last, joined)) if *last == role => joined.push_str(text),
        _ => pieces.push((role, text.to_string())),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn roles_of(lines: &[HlLine], role: SynRole) -> Vec<String> {
        lines
            .iter()
            .flatten()
            .filter(|(r, _)| *r == role)
            .map(|(_, text)| text.trim().to_string())
            .collect()
    }

    /// A Rust file: its comment, string, keyword, number and function
    /// name each get their role; the text of every line is kept whole.
    #[test]
    fn rust_takes_the_roles_of_its_scopes() {
        let text = "// a note\nfn main() {\n    let s = \"hi\";\n    let n = 42;\n}\n";
        let lines = highlight("src/main.rs", text).expect("rust is known");
        assert_eq!(lines.len(), 5);
        let joined: Vec<String> = lines
            .iter()
            .map(|line| line.iter().map(|(_, t)| t.as_str()).collect())
            .collect();
        assert_eq!(joined, text.lines().collect::<Vec<_>>());
        assert!(
            roles_of(&lines, SynRole::Comment)
                .iter()
                .any(|t| t.contains("a note"))
        );
        assert!(
            roles_of(&lines, SynRole::String)
                .iter()
                .any(|t| t.contains("hi"))
        );
        assert!(
            roles_of(&lines, SynRole::Keyword)
                .iter()
                .any(|t| t == "fn" || t == "let")
        );
        assert!(roles_of(&lines, SynRole::Number).iter().any(|t| t == "42"));
        assert!(
            roles_of(&lines, SynRole::Function)
                .iter()
                .any(|t| t == "main")
        );
    }

    /// A file no grammar knows, and one over the size bound, are not
    /// highlighted; a shell script without an extension is known by its
    /// first line; a very long line stays plain and the next one is
    /// highlighted again.
    #[test]
    fn unknown_large_and_long_lined_files() {
        assert!(highlight("notes.unknown-ext", "just text\n").is_none());
        let big = "x = 1\n".repeat(HIGHLIGHT_MAX_BYTES / 6 + 1);
        assert!(highlight("big.py", &big).is_none());
        let script = highlight("run", "#!/bin/sh\necho \"hi\"\n").expect("by its first line");
        assert!(
            roles_of(&script, SynRole::String)
                .iter()
                .any(|t| t.contains("hi"))
        );
        let long = format!("x = \"{}\"\ny = 'b'\n", "a".repeat(LINE_MAX_BYTES));
        let lines = highlight("long.py", &long).unwrap();
        assert_eq!(lines[0].len(), 1, "the long line is one plain piece");
        assert_eq!(lines[0][0].0, SynRole::Plain);
        assert!(
            roles_of(&lines[1..], SynRole::String)
                .iter()
                .any(|t| t.contains('b'))
        );
    }
}
