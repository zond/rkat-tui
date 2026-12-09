//! Comments on selected text: after a drag (or a double or triple click)
//! in the transcript or a helper's full view copied its selection, Alt+C
//! writes a comment on that text; the comments wait above the input and
//! go with the next message the user sends, ahead of what was typed, as
//! Markdown quotes ([`compose`]).
//!
//! Everything here is the client's own: the comments are session-only
//! (never stored with the unsent drafts) and the agent sees only the
//! message they were composed into.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::modal::{ModalKey, ctrl_c_answer, is_held, push_line_text};
use super::{App, Modal, NoticeLevel, PickAct, PickKey, PickRow, PickerKind};
use crate::ui::ListPicker;

/// The most characters a comment takes.
const MAX_COMMENT: usize = 4_000;

/// What the copy notice of a drag's copy adds: the key that comments on
/// the selection.
pub const COPY_HINT: &str = " · Alt+C to comment";

/// One comment: the text it is on and what the user wrote (empty: the
/// quote alone).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// The selected text, as it was copied.
    pub quote: String,
    /// The comment (may be empty).
    pub text: String,
}

/// The message `typed` with `comments` ahead of it: each comment its
/// quote (every line behind `> `, a blank line behind `>`), a blank line
/// and the comment (none for an empty one), the comments a blank line
/// apart, then a blank line and the typed text (none when it is empty).
/// Where the quoted text came from is not said.
#[must_use]
pub fn compose(comments: &[Comment], typed: &str) -> String {
    let mut parts: Vec<String> = comments
        .iter()
        .map(|comment| {
            let quote = comment
                .quote
                .trim_end()
                .lines()
                .map(|line| {
                    let line = line.trim_end();
                    if line.is_empty() {
                        ">".to_string()
                    } else {
                        format!("> {line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            let text = comment.text.trim();
            if text.is_empty() {
                quote
            } else {
                format!("{quote}\n\n{text}")
            }
        })
        .collect();
    if !typed.trim().is_empty() {
        parts.push(typed.to_string());
    }
    parts.join("\n\n")
}

/// The comments waiting for the next message, and the text of the
/// selection a drag copied last while it is still held.
#[derive(Debug, Default)]
pub(super) struct Comments {
    /// The text the last drag (or multi-click) copied; meaningful only
    /// while its selection is still shown ([`App::held_comment_text`]).
    held: Option<String>,
    /// The comments, oldest first.
    list: Vec<Comment>,
}

/// Which comment the dialog writes: a new one, or comment `n` of the
/// list (opened from the review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentTarget {
    New,
    Edit(usize),
}

/// The comment dialog: the quoted text and a one-line field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentDialog {
    /// The text commented on.
    pub quote: String,
    /// The comment as typed so far.
    pub field: String,
    /// A new comment or an edit.
    pub target: CommentTarget,
}

impl CommentDialog {
    /// Type (or paste) `text` into the field, on one line.
    pub fn type_text(&mut self, text: &str) {
        push_line_text(&mut self.field, text, MAX_COMMENT);
    }

    /// A key: Enter saves the comment (an empty one too), Esc and Ctrl-C
    /// close it, Backspace deletes the last character, Ctrl+U clears the
    /// field, a character types.
    pub fn key(&mut self, key: &KeyEvent) -> ModalKey<String> {
        if let Some(answer) = ctrl_c_answer(key) {
            return answer;
        }
        let ctrl_or_alt = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter if !is_held(key) => ModalKey::Choose(self.field.trim().to_string()),
            KeyCode::Esc if !is_held(key) => ModalKey::Close,
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.field.clear();
                ModalKey::Stay
            }
            KeyCode::Backspace => {
                self.field.pop();
                ModalKey::Stay
            }
            KeyCode::Char(c) if !ctrl_or_alt => {
                let mut buf = [0; 4];
                self.type_text(c.encode_utf8(&mut buf));
                ModalKey::Stay
            }
            _ => ModalKey::Stay,
        }
    }
}

impl App {
    /// The comments waiting for the next message.
    #[must_use]
    pub fn comments(&self) -> &[Comment] {
        &self.comments.list
    }

    /// The text a drag copied, while its selection is still shown.
    fn held_comment_text(&self) -> Option<String> {
        self.mouse.selection.and(self.comments.held.clone())
    }

    /// A drag (or a double or triple click) copied `text`: Alt+C comments
    /// on it while its selection is shown.
    pub(super) fn hold_for_comment(&mut self, text: String) {
        self.comments.held = Some(text);
    }

    /// The selection went (or a new one starts): nothing is held.
    pub(super) fn drop_held_comment(&mut self) {
        self.comments.held = None;
    }

    /// Alt+C: with a selection a drag copied still shown, comment on it;
    /// else, with comments waiting, review them; else say how to comment.
    pub(super) fn comment_key(&mut self) {
        if let Some(quote) = self.held_comment_text() {
            self.clear_selection();
            self.show_modal(Modal::Comment(CommentDialog {
                quote,
                field: String::new(),
                target: CommentTarget::New,
            }));
        } else if self.comments.list.is_empty() {
            self.transcript.push_notice(
                NoticeLevel::Info,
                "nothing to comment on: select text with the mouse first, then Alt+C",
            );
            self.scroll.bottom();
        } else {
            self.review_comments(0);
        }
    }

    /// `/comments`: the review, or a notice that there are none.
    pub(super) fn comments_command(&mut self) {
        if self.comments.list.is_empty() {
            self.transcript
                .push_notice(NoticeLevel::Info, "no comments attached");
            self.scroll.bottom();
        } else {
            self.review_comments(0);
        }
    }

    /// The comment dialog answered: a new comment joins the list, an
    /// edited one changes in place and the review comes back on it.
    pub(super) fn comment_saved(&mut self, dialog: &CommentDialog, text: String) {
        match dialog.target {
            CommentTarget::New => self.comments.list.push(Comment {
                quote: dialog.quote.clone(),
                text,
            }),
            CommentTarget::Edit(n) => {
                if let Some(comment) = self.comments.list.get_mut(n) {
                    comment.text = text;
                }
                self.review_comments(n);
            }
        }
    }

    /// The comment dialog closed unanswered: a new comment is dropped,
    /// an edit leaves the comment as it was and the review comes back.
    pub(super) fn comment_dropped(&mut self, dialog: &CommentDialog) {
        if let CommentTarget::Edit(n) = dialog.target {
            self.review_comments(n);
        }
    }

    /// The review's Enter on comment `n`: the dialog again, filled in.
    pub(super) fn edit_comment(&mut self, n: usize) {
        if let Some(comment) = self.comments.list.get(n) {
            let dialog = CommentDialog {
                quote: comment.quote.clone(),
                field: comment.text.clone(),
                target: CommentTarget::Edit(n),
            };
            self.show_modal(Modal::Comment(dialog));
        }
    }

    /// The review's `d` (or Delete), then `y`: comment `n` goes; the
    /// review stays on its neighbour, or closes with the last one.
    pub(super) fn remove_comment(&mut self, n: usize) {
        if n < self.comments.list.len() {
            self.comments.list.remove(n);
        }
        if self.comments.list.is_empty() {
            self.modal = None;
        } else {
            self.show_picker(self.comment_picker(), true);
        }
    }

    /// Open the review with comment `at` highlighted.
    fn review_comments(&mut self, at: usize) {
        let picker = self.comment_picker().at(at);
        self.show_modal(Modal::List(picker));
    }

    /// The review: one row per comment, the start of its quote and of the
    /// comment; Enter edits it, `d` or Delete removes it after a question.
    fn comment_picker(&self) -> ListPicker {
        let rows = self
            .comments
            .list
            .iter()
            .enumerate()
            .map(|(n, comment)| {
                let text = crate::text::one_line(&comment.text);
                let said = if text.is_empty() {
                    "(the quote alone)".to_string()
                } else {
                    crate::text::truncate_chars(&text, 80)
                };
                let question = "Remove this comment? It cannot be undone.";
                PickRow::new(
                    format!("{} {said}", super::quote_short(&comment.quote)),
                    vec![
                        PickKey::now(KeyCode::Enter, PickAct::EditComment(n)),
                        PickKey::confirmed(KeyCode::Char('d'), PickAct::RemoveComment(n), question),
                        PickKey::confirmed(KeyCode::Delete, PickAct::RemoveComment(n), question),
                    ],
                )
            })
            .collect();
        ListPicker::new(
            PickerKind::Comments,
            rows,
            "no comments attached",
            "↑/↓ move · Enter edit · d remove · Esc close (they go with your next message)",
        )
    }

    /// The comments for a message about to be sent: taken (the list is
    /// empty after) and composed ahead of `typed`.
    pub(super) fn with_comments(&mut self, typed: String) -> String {
        if self.comments.list.is_empty() {
            return typed;
        }
        let comments = std::mem::take(&mut self.comments.list);
        compose(&comments, &typed)
    }

    /// The dim line above the input while comments wait.
    #[must_use]
    pub fn comments_line(&self) -> Option<String> {
        let n = self.comments.list.len();
        (n > 0).then(|| {
            format!(
                "{} attached · Alt+C to review",
                crate::text::count(n, "comment")
            )
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn comment(quote: &str, text: &str) -> Comment {
        Comment {
            quote: quote.into(),
            text: text.into(),
        }
    }

    /// A quote of several lines is quoted line by line, a blank line as
    /// `>`; the comment follows after a blank line, the typed text after
    /// another.
    #[test]
    fn compose_quotes_every_line_then_the_comment_then_the_typed_text() {
        assert_eq!(
            compose(&[comment("first\n\nthird\n", "why this?")], "and fix it"),
            "> first\n>\n> third\n\nwhy this?\n\nand fix it"
        );
    }

    /// An empty comment gives the quote alone.
    #[test]
    fn compose_with_an_empty_comment_gives_the_quote_alone() {
        assert_eq!(
            compose(&[comment("one line", "  ")], "go"),
            "> one line\n\ngo"
        );
    }

    /// Several comments, a blank line apart, in the order made; with no
    /// typed text the message is the comments alone.
    #[test]
    fn compose_joins_several_comments_and_needs_no_typed_text() {
        let comments = [
            comment("a\nb", "first"),
            comment("c", ""),
            comment("d", "last"),
        ];
        assert_eq!(
            compose(&comments, ""),
            "> a\n> b\n\nfirst\n\n> c\n\n> d\n\nlast"
        );
        assert_eq!(compose(&comments[1..2], "  \n"), "> c");
        // No comments: the typed text as it is.
        assert_eq!(compose(&[], "plain"), "plain");
    }

    /// The dialog's field: typing, Backspace, Ctrl+U, a paste on one
    /// line; Enter answers the trimmed text, Esc and Ctrl-C close.
    #[test]
    fn the_dialog_s_field_types_and_answers() {
        let mut dialog = CommentDialog {
            quote: "q".into(),
            field: String::new(),
            target: CommentTarget::New,
        };
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for c in "abc".chars() {
            assert_eq!(dialog.key(&press(KeyCode::Char(c))), ModalKey::Stay);
        }
        dialog.key(&press(KeyCode::Backspace));
        dialog.type_text(" two\nlines ");
        assert_eq!(dialog.field, "ab two lines ");
        // Alt and Ctrl chords type nothing.
        dialog.key(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
        assert_eq!(
            dialog.key(&press(KeyCode::Enter)),
            ModalKey::Choose("ab two lines".into())
        );
        dialog.key(&KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(dialog.field, "");
        assert_eq!(dialog.key(&press(KeyCode::Esc)), ModalKey::Close);
        assert_eq!(
            dialog.key(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            ModalKey::Close
        );
    }
}
