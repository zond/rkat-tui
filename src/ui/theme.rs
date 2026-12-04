//! The colour themes: one [`Theme`] of named roles, each a [`Style`],
//! and a complete table of them per [`ThemeName`]. Every colour the UI
//! draws comes from here (the roles are patched over the modifiers a
//! drawing adds itself: bold, dim, italic, reverse); nothing else in
//! `src/ui/` names a colour.
//!
//! The roles are the distinctions the UI made before there were themes:
//!
//! | Role | `terminal` | Where |
//! |---|---|---|
//! | `accent` | cyan | the prompt marker, menu labels, titles, list markers, `##` headings, a diff's `@@`, queued and task messages |
//! | `warn` | yellow | warnings, what runs or waits, questions, the unread count |
//! | `error` | red | errors, failures, denials, a diff's removed lines, a full context |
//! | `ok` | green | what succeeded or was allowed, a diff's added lines |
//! | `agent` | magenta | helpers, peers' messages, thinking, background work, pasted chips, `#` headings |
//! | `faint` | dark grey | borders, a requested tool call, code gutters, rules |
//! | `highlight` | black on yellow | a search match, the paused auto mode |
//! | `user_band` | white on grey 238, bold | the user's own messages |
//! | `code` | yellow | inline code |
//! | `code_block` | light yellow | code blocks |
//! | `link` | blue | link text |
//! | `syn_comment` | dark grey, italic | a previewed file's comments (`ui::highlight`) |
//! | `syn_string` | green | its strings and characters |
//! | `syn_keyword` | magenta | its keywords and storage modifiers |
//! | `syn_number` | yellow | its numbers and other constants |
//! | `syn_function` | blue | its function names |
//! | `syn_type` | cyan | its type names |
//!
//! Where colour alone carries a meaning (no glyph or word says it too):
//! the context gauge's 70% and 90% levels, a notice's warning or error
//! level, an outcome's failure, the `/mode` picker's refusals and outcomes.
//! The `mono` theme marks those with bold (`warn`) and bold underline
//! (`error`); the others keep the glyphs and words `terminal` has (a
//! diff's `+`/`-`, a tool call's `✓`/`✗`, a shell's exit).
//!
//! With no theme chosen the theme in force is `muted`, `mono` under
//! `NO_COLOR`, `terminal` on a terminal without 256 colours
//! ([`ThemeName::effective`]). The test-only drawing wrappers
//! (`block_lines`, `render_markdown`, `status_bar`, …) draw in
//! [`TERMINAL`], as an `App` no settings reached does.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

pub use crate::config::settings::{ThemeEnv, ThemeName};

/// The styles of every role (see the module doc). A role holds a colour
/// (or, in `mono`, modifiers in its place); a drawing patches it over the
/// modifiers it adds, so `terminal` renders exactly as before themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub accent: Style,
    pub warn: Style,
    pub error: Style,
    pub ok: Style,
    pub agent: Style,
    pub faint: Style,
    pub highlight: Style,
    pub user_band: Style,
    pub code: Style,
    pub code_block: Style,
    pub link: Style,
    pub syn_comment: Style,
    pub syn_string: Style,
    pub syn_keyword: Style,
    pub syn_number: Style,
    pub syn_function: Style,
    pub syn_type: Style,
}

/// `style` in italics (comments).
const fn italic(style: Style) -> Style {
    style.add_modifier(Modifier::ITALIC)
}

/// A role of foreground `color`.
const fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

/// A role of the 256-colour palette's `index`.
const fn ix(index: u8) -> Style {
    Style::new().fg(Color::Indexed(index))
}

/// The terminal's own named colours (what rkat-tui drew with before
/// `muted` became the theme with none chosen).
pub const TERMINAL: Theme = Theme {
    accent: fg(Color::Cyan),
    warn: fg(Color::Yellow),
    error: fg(Color::Red),
    ok: fg(Color::Green),
    agent: fg(Color::Magenta),
    faint: fg(Color::DarkGray),
    highlight: Style::new().fg(Color::Black).bg(Color::Yellow),
    user_band: Style::new()
        .fg(Color::White)
        .bg(Color::Indexed(238))
        .add_modifier(Modifier::BOLD),
    code: fg(Color::Yellow),
    code_block: fg(Color::LightYellow),
    link: fg(Color::Blue),
    syn_comment: italic(fg(Color::DarkGray)),
    syn_string: fg(Color::Green),
    syn_keyword: fg(Color::Magenta),
    syn_number: fg(Color::Yellow),
    syn_function: fg(Color::Blue),
    syn_type: fg(Color::Cyan),
};

/// The same hues, softer: mid-tone palette colours that read on dark and
/// light backgrounds alike, and a user band that is not bold.
pub const MUTED: Theme = Theme {
    accent: ix(67),
    warn: ix(136),
    error: ix(131),
    ok: ix(65),
    agent: ix(96),
    faint: ix(244),
    highlight: Style::new().fg(Color::Indexed(235)).bg(Color::Indexed(180)),
    user_band: Style::new().fg(Color::Indexed(252)).bg(Color::Indexed(237)),
    code: ix(137),
    code_block: ix(101),
    link: ix(67),
    syn_comment: italic(ix(244)),
    syn_string: ix(65),
    syn_keyword: ix(96),
    syn_number: ix(137),
    syn_function: ix(67),
    syn_type: ix(73),
};

/// For a light background: dark, saturated colours; no light yellow or
/// white text.
pub const LIGHT: Theme = Theme {
    accent: ix(30),
    warn: ix(130),
    error: ix(124),
    ok: ix(28),
    agent: ix(90),
    faint: ix(244),
    highlight: Style::new().fg(Color::Indexed(16)).bg(Color::Indexed(222)),
    user_band: Style::new()
        .fg(Color::Indexed(235))
        .bg(Color::Indexed(254))
        .add_modifier(Modifier::BOLD),
    code: ix(94),
    code_block: ix(58),
    link: ix(25),
    syn_comment: italic(ix(244)),
    syn_string: ix(28),
    syn_keyword: ix(90),
    syn_number: ix(130),
    syn_function: ix(25),
    syn_type: ix(30),
};

/// For red/green colour blindness: blue where `terminal` has green,
/// orange where it has red, yellow kept apart from orange by lightness.
pub const COLORBLIND: Theme = Theme {
    accent: fg(Color::Cyan),
    warn: ix(220),
    error: ix(208).add_modifier(Modifier::BOLD),
    ok: ix(33),
    agent: ix(175),
    faint: fg(Color::DarkGray),
    highlight: Style::new().fg(Color::Black).bg(Color::Indexed(220)),
    user_band: TERMINAL.user_band,
    code: ix(220),
    code_block: ix(187),
    link: ix(33),
    syn_comment: italic(fg(Color::DarkGray)),
    syn_string: ix(39),
    syn_keyword: ix(175),
    syn_number: ix(220),
    syn_function: ix(214),
    syn_type: fg(Color::Cyan),
};

/// No colour: what a colour said is bold (warnings), bold underline
/// (errors), dim (faint text), reverse (a match) or underline (a link).
pub const MONO: Theme = Theme {
    accent: Style::new(),
    warn: Style::new().add_modifier(Modifier::BOLD),
    error: Style::new().add_modifier(Modifier::BOLD.union(Modifier::UNDERLINED)),
    ok: Style::new(),
    agent: Style::new(),
    faint: Style::new().add_modifier(Modifier::DIM),
    highlight: Style::new().add_modifier(Modifier::REVERSED.union(Modifier::BOLD)),
    user_band: Style::new().add_modifier(Modifier::BOLD),
    code: Style::new(),
    code_block: Style::new(),
    link: Style::new().add_modifier(Modifier::UNDERLINED),
    syn_comment: Style::new().add_modifier(Modifier::DIM.union(Modifier::ITALIC)),
    syn_string: Style::new(),
    syn_keyword: Style::new().add_modifier(Modifier::BOLD),
    syn_number: Style::new(),
    syn_function: Style::new(),
    syn_type: Style::new(),
};

impl Theme {
    /// The table of `name`.
    #[must_use]
    pub fn of(name: ThemeName) -> &'static Self {
        match name {
            ThemeName::Terminal => &TERMINAL,
            ThemeName::Muted => &MUTED,
            ThemeName::Light => &LIGHT,
            ThemeName::Colorblind => &COLORBLIND,
            ThemeName::Mono => &MONO,
        }
    }

    /// Every role with its name (the tests, and a check that a table
    /// leaves none out: the destructuring names them all).
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn roles(&self) -> [(&'static str, Style); 17] {
        let Self {
            accent,
            warn,
            error,
            ok,
            agent,
            faint,
            highlight,
            user_band,
            code,
            code_block,
            link,
            syn_comment,
            syn_string,
            syn_keyword,
            syn_number,
            syn_function,
            syn_type,
        } = *self;
        [
            ("accent", accent),
            ("warn", warn),
            ("error", error),
            ("ok", ok),
            ("agent", agent),
            ("faint", faint),
            ("highlight", highlight),
            ("user_band", user_band),
            ("code", code),
            ("code_block", code_block),
            ("link", link),
            ("syn_comment", syn_comment),
            ("syn_string", syn_string),
            ("syn_keyword", syn_keyword),
            ("syn_number", syn_number),
            ("syn_function", syn_function),
            ("syn_type", syn_type),
        ]
    }
}

impl Theme {
    /// One sample of every role, packed into lines of at most `width`
    /// columns: what `/theme`'s picker shows under its rows, so a theme
    /// can be judged without provoking each kind of output.
    #[must_use]
    pub fn samples(&self, width: usize) -> Vec<Line<'static>> {
        let items: [(&'static str, Style); 17] = [
            ("/command, tool call", self.accent),
            ("⚠ warning", self.warn),
            ("✗ error", self.error),
            ("✓ done", self.ok),
            ("agent or helper", self.agent),
            ("secondary text", self.faint),
            (" selection ", self.highlight),
            (" your message ", self.user_band),
            ("`inline code`", self.code),
            ("code block", self.code_block),
            ("link", self.link),
            ("// comment", self.syn_comment),
            ("\"string\"", self.syn_string),
            ("keyword", self.syn_keyword),
            ("42", self.syn_number),
            ("function", self.syn_function),
            ("Type", self.syn_type),
        ];
        const GAP: &str = "   ";
        let mut lines = Vec::new();
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut used = 0;
        for (text, style) in items {
            let len = text.chars().count();
            if !spans.is_empty() && used + GAP.len() + len > width {
                lines.push(Line::from(std::mem::take(&mut spans)));
                used = 0;
            }
            if !spans.is_empty() {
                spans.push(Span::raw(GAP));
                used += GAP.len();
            }
            spans.push(Span::styled(text, style));
            used += len;
        }
        if !spans.is_empty() {
            lines.push(Line::from(spans));
        }
        lines
    }
}

/// What `/theme`'s picker says of each theme.
#[must_use]
pub fn about(name: ThemeName) -> &'static str {
    match name {
        ThemeName::Terminal => "your terminal's own named colours",
        ThemeName::Muted => "the same hues, softer, on dark and light backgrounds",
        ThemeName::Light => "for a terminal with a light background",
        ThemeName::Colorblind => "blue and orange in place of green and red",
        ThemeName::Mono => "no colour: bold, dim, reverse and underline",
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    /// The samples show every role in its own style, in every theme, and
    /// fit the width they are given.
    #[test]
    fn the_samples_show_every_role_in_its_style() {
        for name in ThemeName::ALL {
            let theme = Theme::of(name);
            let lines = theme.samples(40);
            assert!(lines.len() > 1, "{name:?}");
            for line in &lines {
                assert!(line.width() <= 40, "{name:?}: {line:?}");
            }
            let styles: Vec<Style> = lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .filter(|span| !span.content.trim().is_empty())
                .map(|span| span.style)
                .collect();
            let roles: Vec<Style> = theme.roles().iter().map(|(_, style)| *style).collect();
            assert_eq!(styles, roles, "{name:?}");
        }
    }

    #[test]
    fn every_theme_sets_every_role() {
        for name in ThemeName::ALL {
            let theme = Theme::of(name);
            for (role, style) in theme.roles() {
                // A role that is the empty style draws as plain text: only
                // `mono` may leave the roles of plain accents so.
                let set = style != Style::new();
                if name != ThemeName::Mono {
                    assert!(set, "{} leaves {role} unset", name.as_str());
                }
            }
        }
        for role in ["warn", "error", "faint", "highlight", "user_band", "link"] {
            let style = MONO
                .roles()
                .into_iter()
                .find(|(r, _)| *r == role)
                .unwrap()
                .1;
            assert_ne!(style, Style::new(), "mono marks {role} without colour");
        }
    }

    #[test]
    fn mono_has_no_colour() {
        for (role, style) in MONO.roles() {
            assert_eq!(style.fg, None, "{role}");
            assert_eq!(style.bg, None, "{role}");
            assert_eq!(style.underline_color, None, "{role}");
        }
    }

    #[test]
    fn the_themes_differ_and_the_light_one_has_no_light_text() {
        let tables: Vec<_> = ThemeName::ALL.iter().map(|n| *Theme::of(*n)).collect();
        for (i, a) in tables.iter().enumerate() {
            for b in &tables[i + 1..] {
                assert_ne!(a, b);
            }
        }
        for (role, style) in LIGHT.roles() {
            assert!(
                !matches!(
                    style.fg,
                    Some(Color::White | Color::LightYellow | Color::Yellow | Color::Gray)
                ),
                "{role}"
            );
        }
        // Colour blind: neither green nor red names the outcome.
        for style in [COLORBLIND.ok, COLORBLIND.error] {
            assert!(!matches!(
                style.fg,
                Some(Color::Green | Color::Red | Color::LightGreen | Color::LightRed)
            ));
        }
        // Muted: no bold band.
        assert!(!MUTED.user_band.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn no_color_is_set_and_non_empty() {
        use std::ffi::OsStr;
        assert!(ThemeName::no_color(Some(OsStr::new("1"))));
        assert!(!ThemeName::no_color(Some(OsStr::new(""))));
        assert!(!ThemeName::no_color(None));
    }

    /// Few colours: `linux`, `dumb`, `ansi` and the `vt…` names; unset,
    /// empty and every other `TERM` can show the 256-colour palette.
    #[test]
    fn few_colours_is_decided_from_term_conservatively() {
        use std::ffi::OsStr;
        for term in ["linux", "dumb", "ansi", "vt100", "vt220", "vt52"] {
            assert!(ThemeName::few_colours(Some(OsStr::new(term))), "{term}");
        }
        for term in [
            "",
            "xterm",
            "xterm-256color",
            "screen",
            "tmux-256color",
            "alacritty",
            "linux-16color",
            "Linux",
            "rxvt",
        ] {
            assert!(!ThemeName::few_colours(Some(OsStr::new(term))), "{term}");
        }
        assert!(!ThemeName::few_colours(None));
        assert_eq!(
            ThemeEnv::from_vars(Some(OsStr::new("1")), Some(OsStr::new("vt100"))),
            ThemeEnv {
                no_color: true,
                few_colours: true
            }
        );
        assert_eq!(ThemeEnv::from_vars(None, None), ThemeEnv::default());
    }

    /// The whole table: chosen × `NO_COLOR` × few colours. A choice
    /// always wins; with none, `NO_COLOR` gives `mono`, then a few-colour
    /// terminal `terminal`, else `muted`.
    #[test]
    fn the_theme_in_force_over_choice_no_color_and_few_colours() {
        let chosen = std::iter::once(None).chain(ThemeName::ALL.into_iter().map(Some));
        for chosen in chosen {
            for no_color in [false, true] {
                for few_colours in [false, true] {
                    let env = ThemeEnv {
                        no_color,
                        few_colours,
                    };
                    let want = match (chosen, no_color, few_colours) {
                        (Some(theme), _, _) => theme,
                        (None, true, _) => ThemeName::Mono,
                        (None, false, true) => ThemeName::Terminal,
                        (None, false, false) => ThemeName::Muted,
                    };
                    assert_eq!(
                        ThemeName::effective(chosen, env),
                        want,
                        "{chosen:?} {env:?}"
                    );
                }
            }
        }
        // Spelt out, so the table above is not only its own mirror.
        let env = |no_color, few_colours| ThemeEnv {
            no_color,
            few_colours,
        };
        assert_eq!(
            ThemeName::effective(None, env(false, false)),
            ThemeName::Muted
        );
        assert_eq!(
            ThemeName::effective(None, env(true, false)),
            ThemeName::Mono
        );
        assert_eq!(ThemeName::effective(None, env(true, true)), ThemeName::Mono);
        assert_eq!(
            ThemeName::effective(None, env(false, true)),
            ThemeName::Terminal
        );
        assert_eq!(
            ThemeName::effective(Some(ThemeName::Muted), env(true, true)),
            ThemeName::Muted
        );
        assert_eq!(
            ThemeName::effective(Some(ThemeName::Terminal), env(false, false)),
            ThemeName::Terminal
        );
    }

    #[test]
    fn names_parse_back() {
        for name in ThemeName::ALL {
            assert_eq!(ThemeName::parse(name.as_str()), Some(name));
        }
        assert_eq!(ThemeName::parse("Muted"), None);
        // `default` is no theme's name.
        assert_eq!(ThemeName::parse("default"), None);
        assert_eq!(ThemeName::default(), ThemeName::Terminal);
        let setting = crate::config::registry::Setting::find("ui.theme").unwrap();
        let crate::config::registry::Kind::Choice(choices) = setting.kind else {
            panic!("ui.theme is a choice");
        };
        let names: Vec<&str> = ThemeName::ALL.iter().map(|n| n.as_str()).collect();
        assert_eq!(choices, names.as_slice());
    }
}
