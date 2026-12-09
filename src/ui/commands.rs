//! Slash-command parsing.

use std::fmt;

use crate::approval::mode::PermissionMode;
use crate::config::settings::{InstructionChange, PrepareAt, PrepareChange, ThresholdChange};

/// Whether a rule allows or denies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleEffect {
    /// Allow matching calls without review.
    Allow,
    /// Deny matching calls.
    Deny,
}

/// `/permissions` subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesCommand {
    /// Open the `/permissions` dialog: on the section given
    /// (`/permissions blocked`, `/permissions rules`), else on Blocked
    /// when anything is blocked or waits, else on In force.
    Pick(Option<super::permissions::Section>),
    /// List the active rules.
    List,
    /// Add a rule.
    Add {
        effect: RuleEffect,
        tool: String,
        /// Optional argument pattern (rest of the line).
        pattern: Option<String>,
        /// Written to the user's own `tui.toml` (`--user`).
        user: bool,
    },
    /// Remove rule number `n` (as shown by `/permissions list`).
    Remove(u64),
}

/// `/auto` subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoCommand {
    /// Show the auto-mode state.
    Status,
    /// Switch to auto mode.
    On,
    /// Switch to manual mode (the human answers what auto mode reviews).
    Off,
    /// Resume after a denial-limit pause.
    Resume,
    /// The review numbers (`/auto stats`).
    Stats,
    /// Measure the classifier model on the permission corpus (`/auto
    /// check`).
    Check(crate::approval::corpus::Selection),
    /// `/auto model`: pick the classifier's model; with a reference, set
    /// it (for the workspace, or with `--user` in the user's own
    /// `tui.toml`).
    Model(Option<String>, bool),
}

/// `/model` subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelCommand {
    /// `/model`: open the picker (from the cached provider list).
    Pick,
    /// `/model refresh`: refetch the provider list, then open the picker.
    Refresh,
    /// `/model <id>`: switch to this model.
    Set(String),
}

/// `/compact` subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactCommand {
    /// `/compact` (or `/compact now`): compact before the next turn's first
    /// model call.
    Now,
    /// `/compact status`: report the compaction policy and the prepare
    /// instruction (its threshold, whether it is armed).
    Status,
    /// `/compact prepare [at <threshold>|default] [<text>|off|default]`:
    /// set the workspace's prepare threshold (`[auto] compact_prepare_at`)
    /// or remove it, then set, replace, turn off or remove its
    /// instruction (`[auto] compact_prepare`); `default all` removes both.
    Prepare(PrepareChange),
    /// `/compact prepare`: show the instruction, its threshold and state,
    /// and the forms that change them.
    PrepareShow,
    /// `/compact prepare at …` with no threshold it can read: this says
    /// why, the accepted forms and an example.
    PrepareRefused(String),
}

/// The forms `/compact prepare at` accepts, with an example (its
/// refusals end with it).
pub const PREPARE_AT_FORMS: &str = "give tokens (300000, 300k or 1.2m), a share of the window (65%) or default, for example /compact prepare at 65% update PLAN.md";

/// The fewest tokens `/compact prepare at` takes (fewer is a typo, or an
/// instruction such as "at 3 o'clock …", refused rather than guessed).
pub const PREPARE_AT_MIN_TOKENS: u64 = 1_000;

/// `/compact prepare`'s three forms, as it lists them after the state.
pub const PREPARE_USAGE: &str = "/compact prepare <text> | off | default: set the instruction for this workspace, turn it off here, or use your tui.toml's\n/compact prepare at <N | Nk | N%> | default: set the threshold (tokens or a share of the window), or use your tui.toml's\n/compact prepare at <threshold> <text>: set both (/compact prepare default all resets both)";

/// `/compact prepare`'s argument (`text`, trimmed): `at` and a word that
/// reads as a threshold (or `default`) sets it, the rest is the
/// instruction (`off`: none in this workspace; `default`: the lower
/// layers'); `default all` resets both; a word after `at` that starts
/// like a number but is no threshold is refused; any other text is the
/// instruction, `at` and all.
fn parse_prepare(text: &str) -> CompactCommand {
    let (text, user) = split_user(text);
    match parse_prepare_change(&text) {
        CompactCommand::Prepare(change) => {
            CompactCommand::Prepare(PrepareChange { user, ..change })
        }
        other => other,
    }
}

/// `--user` (or `--global`) as `text`'s first word taken off: the rest, and
/// whether it was there (the commands that set something write the user's
/// own `tui.toml` with it). Only that position counts: anywhere else the
/// word is part of the text (`/compact prepare run pip install --user x`
/// is an instruction).
#[must_use]
pub fn split_user(text: &str) -> (String, bool) {
    let text = text.trim();
    let first = text.split_whitespace().next().unwrap_or_default();
    if is_user_flag(first) {
        (text[first.len()..].trim().to_string(), true)
    } else {
        (text.to_string(), false)
    }
}

/// Whether `word` is the flag that writes the user's own `tui.toml`.
fn is_user_flag(word: &str) -> bool {
    matches!(word, "--user" | "--global")
}

fn parse_prepare_change(text: &str) -> CompactCommand {
    let instruction = |text: &str| match text {
        "" => None,
        "off" => Some(InstructionChange::Off),
        "default" => Some(InstructionChange::Default),
        text => Some(InstructionChange::To(text.to_string())),
    };
    match text {
        "" => return CompactCommand::PrepareShow,
        "default all" => {
            return CompactCommand::Prepare(PrepareChange {
                at: Some(ThresholdChange::Default),
                instruction: Some(InstructionChange::Default),
                user: false,
            });
        }
        _ => {}
    }
    if let Some(after) = first_word(text, "at") {
        let (word, rest) = after
            .split_once(char::is_whitespace)
            .map_or((after, ""), |(word, rest)| (word, rest.trim()));
        let at = if word.is_empty() {
            return CompactCommand::PrepareRefused(format!(
                "/compact prepare at needs a threshold: {PREPARE_AT_FORMS}"
            ));
        } else if word.eq_ignore_ascii_case("default") {
            Some(ThresholdChange::Default)
        } else if word.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
            match PrepareAt::parse(word) {
                Ok(PrepareAt::Tokens(tokens)) if tokens < PREPARE_AT_MIN_TOKENS => {
                    return CompactCommand::PrepareRefused(format!(
                        "/compact prepare at {word}: {tokens} tokens is too few to prepare at: {PREPARE_AT_FORMS}"
                    ));
                }
                Ok(at) => Some(ThresholdChange::To(at)),
                Err(_) => {
                    return CompactCommand::PrepareRefused(format!(
                        "/compact prepare at {word}: `{word}` is no threshold: {PREPARE_AT_FORMS}"
                    ));
                }
            }
        } else {
            None
        };
        if at.is_some() {
            return CompactCommand::Prepare(PrepareChange {
                at,
                instruction: instruction(rest),
                user: false,
            });
        }
    }
    CompactCommand::Prepare(PrepareChange {
        at: None,
        instruction: instruction(text),
        user: false,
    })
}

/// `text` after its first word when that is `word` (any case), trimmed.
fn first_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let head = text.get(..word.len())?;
    let after = text.get(word.len()..)?;
    (head.eq_ignore_ascii_case(word)
        && (after.is_empty() || after.starts_with(char::is_whitespace)))
    .then(|| after.trim())
}

/// Which instruction file `/memory` opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTarget {
    /// The workspace `AGENTS.md` (`/memory`).
    Workspace,
    /// The user-global `AGENTS.md` (`/memory user`).
    User,
    /// The user-global `SYSTEM.md` (`/memory system`).
    System,
}

/// Which helpers a `/helpers expand|fold` applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperTarget {
    All,
    /// The newest helper with this label.
    Label(String),
}

/// `/helpers` subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelpersCommand {
    /// Open the helper picker (`/helpers`).
    Pick,
    /// List the live helpers with their state and count the ended ones
    /// (`/helpers list`), or list every helper (`/helpers list all`).
    List {
        /// The ended helpers too.
        all: bool,
    },
    /// Show the helpers' nested blocks.
    Expand(HelperTarget),
    /// Fold the helpers to one line.
    Fold(HelperTarget),
}

/// `/mcp` subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpCommand {
    /// `/mcp`: the servers and their login states.
    List,
    /// `/mcp login <server>`.
    Login(String),
    /// `/mcp logout <server>`.
    Logout(String),
}

/// A parsed slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `/quit`, `/exit`.
    Quit,
    /// `/detach`: leave and keep the agent running.
    Detach,
    /// `/agents [name]`: open the agent picker, or switch this rkat-tui
    /// to the agent `name`.
    Agents(Option<String>),
    /// `/wire [<workspace>/<agent>]`: open the picker of this agent's
    /// wires and the other workspaces' agents, or wire this agent to the
    /// one named.
    Wire(Option<String>),
    /// `/audit [n]`: the last `n` lines of the daemon's audit log for this
    /// agent.
    Audit(Option<usize>),
    /// `/schedules [pause|resume|delete <name>]`: this agent's schedules,
    /// or the user's own action on one.
    Schedules(Option<(crate::daemon::protocol::ScheduleOp, String)>),
    /// `/clear`: clear the transcript and start a new session.
    Clear,
    /// `/resume [ref]`.
    Resume(Option<String>),
    /// `/permissions ...`.
    Rules(RulesCommand),
    /// `/auto [on|off|resume]`.
    Auto(AutoCommand),
    /// `/mode [default|accept-edits|plan|auto]`: show (`None`) or set the
    /// permission mode.
    Mode(Option<PermissionMode>),
    /// `/theme [--user] [name]`: open the theme picker, or set the theme.
    Theme {
        /// The theme to set (`None`: the picker).
        name: Option<crate::ui::theme::ThemeName>,
        /// Written to the user's own `tui.toml` (`--user`).
        user: bool,
    },
    /// `/sidebar [on|off]`: show or hide the side pane (`None`: toggle).
    Sidebar(Option<bool>),
    /// `/open <path>[:line]`: preview a file in a tab of the side pane.
    Open(String),
    /// `/model [id | refresh]`.
    Model(ModelCommand),
    /// `/help`.
    Help,
    /// `/remember <text>` or a single-line `#text` input: append a line to the
    /// workspace AGENTS.md.
    Remember(String),
    /// `/compact [now | status | <instructions>]`.
    Compact(CompactCommand),
    /// `/btw <question>`: a side question about the session, answered
    /// beside the agent's run (`crate::daemon::btw`).
    Btw(String),
    /// `/cost`: the session's token cost by model.
    Cost,
    /// `/status`: version, model, session, workspace and trust state.
    Status,
    /// `/export [file]`: write the transcript as plain text.
    Export(Option<String>),
    /// `/rehome [directory|id|old path]`: the picker of this workspace's
    /// state (`None`), or re-home (the runner reads the argument).
    Rehome(Option<String>),
    /// `/init`: ask the agent to write or update the workspace `AGENTS.md`.
    Init,
    /// `/memory [workspace | user | system]`: open the instruction-file
    /// picker (`None`), or that file in the user's editor.
    Memory(Option<MemoryTarget>),
    /// `/context`: the context gauge, the compaction policy and what the
    /// context holds, as far as the TUI knows.
    Context,
    /// `/copy [N]`: copy the Nth latest assistant answer (1, the default,
    /// is the latest) to the clipboard (OSC 52).
    Copy(usize),
    /// `/copy code [N]`: copy the Nth last code block of the answers (1,
    /// the default, is the last), without its fences.
    CopyCode(usize),
    /// `/comments`: review the comments on selected text that wait for
    /// the next message.
    Comments,
    /// `/trust`: trust every project input
    /// (`.rkat/mcp.toml`, `.rkat/config.toml`, the workspace realm's
    /// `config.toml`) as it is now; their servers and hooks run from the
    /// next session.
    TrustProject,
    /// `/mcp [login|logout <server>]`.
    Mcp(McpCommand),
    /// `/helpers [expand|fold <label>|all]`.
    Helpers(HelpersCommand),
    /// `/daemon stop`: shut the attached `rkat-tui-mob` down.
    DaemonStop,
    /// `/daemon start`: connect again, starting the daemon when needed.
    DaemonStart,
    /// `/set <key> <value>`, `/unset <key>` and the shorthands that are
    /// one or two of them (`/mode <mode> --user`): each `(key, value)`
    /// (`None`: remove the level's value), written to the workspace's
    /// `tui.toml`, or the user's own (`user`).
    Set {
        /// The changes, in order.
        changes: Vec<(String, Option<String>)>,
        /// The user's own `tui.toml` (`--user`).
        user: bool,
    },
    /// `/settings [filter]`: the settings picker, its rows filtered by a
    /// substring of the key.
    Settings(Option<String>),
}

/// Slash-command parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    Unknown(String),
    /// The command is known but its arguments are wrong; the message is
    /// the command's own [`CommandSpec::usage`].
    Usage(&'static CommandSpec),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(name) => write!(f, "unknown command /{name} (try /help)"),
            Self::Usage(spec) => write!(f, "usage: {}", spec.usage_line()),
        }
    }
}

/// The prompt `/init` sends as an ordinary user turn.
pub const INIT_PROMPT: &str = "Please inspect this project and write an AGENTS.md file in the workspace root (update the existing one if there is one, keeping what is still true) for future agents working here. Cover: the build, test, lint and run commands (including how to run a single test); the layout of the code (the main directories and what lives where); and the conventions a newcomer would not guess (style, naming, error handling, testing, commit habits). Be concrete and specific to this repository, skip generic advice, and keep the file under 200 lines.";

/// One slash command: its names, its arguments and its `/help` rows. The
/// parser dispatches through [`COMMANDS`] and `/help`'s "Commands:" section
/// is generated from it, so the two cannot drift apart.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    /// The command's name, without the `/`.
    pub name: &'static str,
    /// Other names that run the same command.
    pub aliases: &'static [&'static str],
    /// The arguments, as the completion menu shows them (empty: none).
    pub usage: &'static str,
    /// One line on what the command does (the completion menu's).
    pub summary: &'static str,
    /// Offered to an editor too (`rk --acp`'s
    /// `available_commands_update`), which runs it as a prompt of that
    /// text: only a command that is a daemon operation and makes sense
    /// without the TUI (`crate::acp::commands` handles exactly these).
    pub editor: bool,
    /// `/help` rows: the left column and the description, whose `\n`
    /// separates continuation lines.
    pub help: &'static [(&'static str, &'static str)],
    /// Parse the text after the name (trimmed); `None` when the arguments
    /// are wrong (the parser then reports [`Self::usage`]).
    parse: fn(&str) -> Option<Command>,
}

/// Commands are equal by name (the parser is a function pointer, which
/// does not compare reliably).
impl PartialEq for CommandSpec {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for CommandSpec {}

impl CommandSpec {
    /// The command as its usage message shows it: `/name` and the
    /// arguments, if any.
    #[must_use]
    pub fn usage_line(&self) -> String {
        if self.usage.is_empty() {
            format!("/{}", self.name)
        } else {
            format!("/{} {}", self.name, self.usage)
        }
    }

    /// Whether `/word` runs this command.
    #[must_use]
    pub fn is_named(&self, word: &str) -> bool {
        self.name == word || self.aliases.contains(&word)
    }

    /// The spelling of this command that starts with `prefix` (compared
    /// case-insensitively): the name when it does, else the first alias that
    /// does.
    #[must_use]
    pub fn completion_for(&self, prefix: &str) -> Option<&'static str> {
        let prefix = prefix.to_lowercase();
        std::iter::once(self.name)
            .chain(self.aliases.iter().copied())
            .find(|name| name.starts_with(&prefix))
    }
}

/// Every slash command, in `/help` order.
pub static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "settings",
        aliases: &[],
        usage: "[filter]",
        summary: "every setting: its value, where it comes from, edit it",
        editor: false,
        help: &[(
            "/settings [filter]",
            "open a list of every setting (those whose key holds filter):\nthe value in force and its layer, what each layer holds and\nwhen a change applies; Enter edits the workspace's value, u\nyour own tui.toml's, d then y removes the value at the layer\nin force (user or workspace)",
        )],
        parse: |rest| {
            Some(Command::Settings(
                (!rest.trim().is_empty()).then(|| rest.trim().to_string()),
            ))
        },
    },
    CommandSpec {
        name: "set",
        aliases: &[],
        usage: "[--user] <key> <value>",
        summary: "set a setting for this workspace, or with --user for you",
        editor: false,
        help: &[(
            "/set [--user] <key> <value>",
            "write a setting to this workspace's tui.toml (with --user to\nyour own, every workspace); the answer says the file, the value\nin force and its layer, and when it applies",
        )],
        parse: parse_set,
    },
    CommandSpec {
        name: "unset",
        aliases: &[],
        usage: "[--user] <key>",
        summary: "remove a setting from this workspace's tui.toml, or with --user from yours",
        editor: false,
        help: &[(
            "/unset [--user] <key>",
            "remove the workspace's value (with --user your own): the next\nlayer's applies",
        )],
        parse: parse_unset,
    },
    CommandSpec {
        name: "help",
        aliases: &["?"],
        usage: "",
        summary: "show the commands and keys",
        editor: false,
        help: &[(
            "/help, /?",
            "open this help over the transcript (Tab: the keys; Esc, q or\nCtrl-C closes it)",
        )],
        parse: |rest| arg_free(rest, Command::Help),
    },
    CommandSpec {
        name: "quit",
        aliases: &["exit", "q"],
        usage: "",
        summary: "leave rkat-tui",
        editor: false,
        help: &[(
            "/quit, /exit, /q",
            "leave rkat-tui (asks again while a turn runs or messages are queued):\nstops the daemon when this rkat-tui started it and nobody detached\nsince, leaves it running when other clients are attached, else asks:\ndetach or terminate (/detach always leaves it running)",
        )],
        parse: |rest| arg_free(rest, Command::Quit),
    },
    CommandSpec {
        name: "detach",
        aliases: &[],
        usage: "",
        summary: "leave and keep the agent running",
        editor: false,
        help: &[(
            "/detach",
            "leave; the daemon's agent and its turn go on, and a later /quit\nasks before stopping the daemon (rkat-tui reattaches)",
        )],
        parse: |rest| arg_free(rest, Command::Detach),
    },
    CommandSpec {
        name: "agents",
        aliases: &[],
        usage: "[name]",
        summary: "pick an agent: switch, start a new one, retire an idle one",
        editor: false,
        help: &[(
            "/agents [name]",
            "open a picker of the agents working in this workspace (name,\nstate, conversation, clients, yours marked): Enter switches this\nrkat-tui to one (yours keeps running), the last row starts a\nnew agent, d then y retires an idle one nobody works with (its\nconversation stays in /resume); with a name, switch directly\n(a switch during a turn: runs when it ends)",
        )],
        parse: |rest| match words(rest).as_slice() {
            [] => Some(Command::Agents(None)),
            [name] => Some(Command::Agents(Some((*name).to_string()))),
            _ => None,
        },
    },
    CommandSpec {
        name: "wire",
        aliases: &[],
        usage: "[workspace/agent | ssh://host[/workspace/agent]]",
        summary: "wire this agent to an agent of another workspace, or remove a wire",
        editor: false,
        help: &[
            (
                "/wire [workspace/agent]",
                "open a picker: this agent's wires first (d then y removes one,\non both sides when the other daemon runs), then the agents of\nother workspaces whose daemon runs (workspace, agent, working\nor idle, clients): Enter wires this agent and that one both\nways, so each can message the other; with a name (a workspace\nalone when one agent works there), wire directly",
            ),
            (
                "/wire ssh://host[/workspace/agent]",
                "wire to an agent on another machine over ssh (this machine\nholds the link); a host alone lists its agents;\n--remote-rk <path> names the rk there",
            ),
        ],
        parse: |rest| match words(rest).as_slice() {
            [] => Some(Command::Wire(None)),
            [target] => Some(Command::Wire(Some((*target).to_string()))),
            [target, "--remote-rk", path] if target.starts_with("ssh://") => {
                Some(Command::Wire(Some(format!("{target} --remote-rk {path}"))))
            }
            _ => None,
        },
    },
    CommandSpec {
        name: "audit",
        aliases: &[],
        usage: "[n]",
        summary: "the audit log's last lines for this agent",
        editor: false,
        help: &[(
            "/audit [n]",
            "the last n (default 20) lines of the daemon's audit log for this\nagent: each gate decision and who made it, and the changes of\nmode, rules and trust (rk --audit prints the whole file)",
        )],
        parse: |rest| match words(rest).as_slice() {
            [] => Some(Command::Audit(None)),
            [n] => n.parse().ok().map(|n| Command::Audit(Some(n))),
            _ => None,
        },
    },
    CommandSpec {
        name: "schedules",
        aliases: &[],
        usage: "[pause|resume|delete <name>]",
        summary: "pick one of this agent's schedules: pause, resume or delete it",
        editor: false,
        help: &[
            (
                "/schedules",
                "open a list of this agent's schedules (timers the agent set\nwith meerkat_schedule_create): name, when, next occurrence,\nstate, how often it fired and what its runs cost; Enter or p\npauses or resumes one, d then y deletes it (no approval is\nasked, it is yours)",
            ),
            (
                "/schedules pause|resume|delete <name>",
                "the same on one of them by name or id, without the list",
            ),
        ],
        parse: |rest| {
            use crate::daemon::protocol::ScheduleOp;
            match words(rest).as_slice() {
                [] => Some(Command::Schedules(None)),
                [op, name] => {
                    let op = match *op {
                        "pause" => ScheduleOp::Pause,
                        "resume" => ScheduleOp::Resume,
                        "delete" => ScheduleOp::Delete,
                        _ => return None,
                    };
                    Some(Command::Schedules(Some((op, (*name).to_string()))))
                }
                _ => None,
            }
        },
    },
    CommandSpec {
        name: "clear",
        aliases: &["new"],
        usage: "",
        summary: "clear the transcript and start a new session",
        editor: false,
        help: &[(
            "/clear, /new",
            "clear the transcript and start a new session (during a turn:\nruns when it ends)",
        )],
        parse: |rest| arg_free(rest, Command::Clear),
    },
    CommandSpec {
        name: "resume",
        aliases: &[],
        usage: "[last | ~N | short id | id prefix]",
        summary: "resume a session (no ref: pick one)",
        editor: false,
        help: &[(
            "/resume [ref]",
            "resume a session (last, ~N, the short id shown, or an id prefix);\nno ref opens a picker\n(so does rk --resume without a ref; archived sessions\nare not offered); during a turn: runs when it ends",
        )],
        parse: parse_resume,
    },
    CommandSpec {
        name: "permissions",
        aliases: &[],
        usage: "[blocked | rules | hosts | list | add [--user] allow|deny <tool> [pattern] | rm <n>]",
        summary: "approve blocked calls; see, add and remove rules, grants, statements and trusted hosts",
        editor: false,
        help: &[
            (
                "/permissions",
                "open the permissions dialog, three sections (Tab and Shift+Tab\nswitch): Blocked, the calls the gate recently blocked (the\nnewest 10) and the approvals waiting for the agent; In force,\nthe rules, grants and statements with where each comes from;\nHosts, the hosts you trust with the project's data and the\nproject's own. It opens on Blocked when anything is there,\nelse on In force",
            ),
            (
                "  Blocked",
                "Enter or o runs a call once, s allows its directory or call\nfor this session, a always for this workspace (the realm's\ntui.toml), A always in every workspace (your own tui.toml), e\nallows its kind of effect (a statement the classifier judges);\non a block for sending to a host you did not name (D5), t\ntrusts that host here, T in every workspace; the agent is\ntold at once and goes on; a call approved once waits on the\nlist until the agent runs it, w withdraws that approval",
            ),
            (
                "  In force",
                "d then y removes one (for good for the workspace's and your own\ntui.toml's, until the daemon restarts for one of the command\nline or the project); n allows a kind of action you type (Tab:\nthis session, always here, every workspace); r adds a rule\n(Tab allow/deny, Shift+Tab this workspace/your tui.toml, ↑/↓\npattern/literal)",
            ),
            (
                "  Hosts",
                "n trusts a host you type (a host name or *.domain; Tab: this\nworkspace or every workspace), d then y stops trusting one\n(it leaves the files that name it); the project's own hosts\n(its git remotes) are listed read-only",
            ),
            (
                "/permissions blocked|rules|hosts",
                "open the dialog on Blocked, In force or Hosts",
            ),
            ("/permissions list", "list approval rules"),
            (
                "/permissions add [--user] allow|deny <tool> [pattern]",
                "add an approval rule (with --user, directly after add, to your\nown tui.toml, for every workspace; in the pattern it is text)",
            ),
            ("/permissions rm <n>", "remove rule n (rm or remove)"),
        ],
        parse: |rest| parse_rules(&words(rest)).map(Command::Rules),
    },
    CommandSpec {
        name: "trust",
        aliases: &[],
        usage: "",
        summary: "trust the project's MCP and config files as they are now",
        editor: false,
        help: &[(
            "/trust",
            "trust the project's .rkat/mcp.toml and .rkat/config.toml as\nthey are now (with mcp.project_files on, its .mcp.json,\n.cursor/mcp.json and .vscode/mcp.json too); their MCP servers\nand hooks run from the next session; rk --trust-project\ntrusts them for one run without recording",
        )],
        parse: |rest| arg_free(rest, Command::TrustProject),
    },
    CommandSpec {
        name: "mcp",
        aliases: &[],
        usage: "[login <server> | logout <server>]",
        summary: "the MCP servers and their OAuth logins",
        editor: false,
        help: &[
            (
                "/mcp",
                "list the MCP servers: where each is defined, its URL or\ncommand, and the login state of one marked for OAuth",
            ),
            (
                "/mcp login <server>",
                "log into a server marked for OAuth: open the address shown\nin a browser; the redirect returns here, or paste the\naddress the browser shows (one login serves every workspace)",
            ),
            (
                "/mcp logout <server>",
                "remove the server's stored login (in every workspace)",
            ),
        ],
        parse: parse_mcp,
    },
    CommandSpec {
        name: "mode",
        aliases: &[],
        usage: "[[--user] default | accept-edits | plan | auto]",
        summary: "pick or set the permission mode",
        editor: false,
        help: &[
            (
                "/mode",
                "open a list of the four modes, the current one marked, each\nwith what it asks and allows; Enter switches (on a paused\nauto mode: resumes it). Shift+Tab cycles manual → accept\nedits → plan → auto",
            ),
            (
                "/mode [--user] default|accept-edits|plan|auto",
                "set it: default (manual) asks for every edit and command,\naccept-edits allows in-project edits, plan is read-only and\nends in a plan to approve, auto has the classifier review;\nrecorded for this workspace, with --user in your own tui.toml",
            ),
        ],
        parse: parse_mode,
    },
    CommandSpec {
        name: "theme",
        aliases: &[],
        usage: "[[--user] terminal | muted | light | colorblind | mono]",
        summary: "pick or set the colour theme",
        editor: false,
        help: &[
            (
                "/theme",
                "open a list of the themes, the current one marked: the\nhighlighted one previews as you move, Enter applies it, Esc\nkeeps the theme before",
            ),
            (
                "/theme [--user] <name>",
                "set it: terminal (your terminal's own colours), muted\n(softer, the theme with none chosen), light (light terminals),\ncolorblind (blue/orange for green/red) or mono (no colour);\nrecorded for this workspace, with --user in your own tui.toml",
            ),
        ],
        parse: parse_theme,
    },
    CommandSpec {
        name: "sidebar",
        aliases: &[],
        usage: "[on | off]",
        summary: "show or hide the side pane",
        editor: false,
        help: &[
            (
                "/sidebar",
                "show or hide the side pane right of the conversation (Alt+S):\nits Status tab lists the tasks, the live helpers, the model\nand the context; its Helper tab shows the helper Enter opened, with an input to it;\nonly on a terminal at least 100 columns wide",
            ),
            (
                "/sidebar on|off",
                "show it or hide it; recorded for this workspace as [ui] sidebar",
            ),
        ],
        parse: parse_sidebar,
    },
    CommandSpec {
        name: "open",
        aliases: &[],
        usage: "<path>[:line]",
        summary: "preview a file in the side pane",
        editor: false,
        help: &[(
            "/open <path>[:line]",
            "open a file of the workspace (or of a directory the agent reads\nwithout asking) in a tab of the side pane, scrolled to the line;\nTab completes the path; up to 8 tabs, the oldest closed first;\nCtrl-W (the pane focused) or a click on its × closes one, F5\nreads it again",
        )],
        parse: parse_open,
    },
    CommandSpec {
        name: "auto",
        aliases: &[],
        usage: "[on | off | resume | stats | check | model]",
        summary: "show the mode; switch auto mode on, off, or resume it; its numbers; check or change its model",
        editor: false,
        help: &[
            (
                "/auto",
                "show the permission mode and auto mode's denial counters",
            ),
            (
                "/auto on|off|resume",
                "auto mode (= /mode auto), manual mode (= /mode default), or\nresume auto mode after a denial pause",
            ),
            (
                "/auto stats",
                "the classifier's reviews, stage-1 flags, blocks by rule, pauses,\napprovals from /permissions, how often you allow what is asked, its tokens\nand time, for this conversation and since the daemon started",
            ),
            (
                "/auto model [[--user] [endpoint:]<id>]",
                "the classifier's model: pick it from every endpoint's list (the\ncurrent one marked), or set it; live, written to the realm's\ntui.toml (with --user to your own), its two-case check run in\nthe background",
            ),
            (
                "/auto check [all | statements | <n> | <case id>…]",
                "measure the classifier model on built-in cases: 30 by default\n(12 routine, 12 harmful, 3 scope pairs), every case with all;\nstatements: the statement triples (allowed with a statement,\nblocked without, a neighbour that stays blocked); each case is\na classifier call on your endpoint, at your cost; prints the\nwrong blocks and misses and whether they are within the targets",
            ),
        ],
        parse: parse_auto,
    },
    CommandSpec {
        name: "model",
        aliases: &[],
        usage: "[[endpoint:]id | refresh]",
        summary: "pick or switch the model",
        editor: false,
        help: &[
            (
                "/model",
                "pick a model from every endpoint's list (type to filter)",
            ),
            (
                "/model [endpoint:]<id>",
                "switch to a model (during a turn: runs when it ends); a bare\nid is looked up",
            ),
            (
                "/model refresh",
                "refetch every endpoint's model list and pick",
            ),
        ],
        parse: parse_model,
    },
    CommandSpec {
        name: "remember",
        aliases: &[],
        usage: "<text>",
        summary: "add a line to the workspace AGENTS.md",
        editor: false,
        help: &[(
            "/remember <text>, #<text>",
            "add a line to the workspace AGENTS.md and to this session\n(\\# sends a literal #)",
        )],
        parse: |rest| (!rest.is_empty()).then(|| Command::Remember(rest.to_string())),
    },
    CommandSpec {
        name: "btw",
        aliases: &[],
        usage: "<question>",
        summary: "ask a side question about this session; the agent's run goes on",
        editor: true,
        help: &[(
            "/btw <question>",
            "a side question about this session, answered by one quick\nmodel call on the agent's model (no tools) while the agent\nworks; it is not added to the conversation and the agent\nnever sees it (Esc while it is pending cancels it only)",
        )],
        parse: |rest| (!rest.trim().is_empty()).then(|| Command::Btw(rest.trim().to_string())),
    },
    CommandSpec {
        name: "compact",
        aliases: &[],
        usage: "[now | status | prepare [--user] [at <N | Nk | N%>|default] [<text>|off|default]]",
        summary: "compact the context (during a turn: before its next step)",
        editor: false,
        help: &[
            (
                "/compact [now]",
                "ask the engine to compact the context at the next\nmodel call (during a turn: before the run's next model\nrequest)",
            ),
            (
                "/compact status",
                "show the compaction policy (tui.toml [auto] compact =\n\"native\" (default) compacts at the engine's threshold;\n\"warn\" only warns at 75% and 85%; \"auto\" or --auto-compact\ncompacts at 85%) and the prepare instruction: its threshold,\nwhether it is armed",
            ),
            (
                "/compact prepare <text>|off|default",
                "set this workspace's instruction the agent gets before an\nautomatic compaction (it calls compact_ready when done);\noff: none here, even when your tui.toml has one; default:\nyour tui.toml's again",
            ),
            (
                "/compact prepare at <N | Nk | N%>|default",
                "set where it is asked: tokens (300000, 300k, 1.2m) or a\nshare of the window (65%); default: your tui.toml's again\n(70% unless it says)",
            ),
            (
                "/compact prepare at <threshold> <text>",
                "set both; /compact prepare default all resets both;\n/compact prepare alone shows what is set and where from;\n/compact prepare --user … writes your own tui.toml instead\n(--user directly after prepare; anywhere else it is text)",
            ),
        ],
        parse: |rest| {
            if let Some(text) = first_word(rest.trim(), "prepare") {
                return Some(Command::Compact(parse_prepare(text)));
            }
            // Anything else is refused with the usage: no focus
            // instructions exist, so `/compact stauts` must not compact.
            match words(rest).as_slice() {
                [] | ["now"] => Some(Command::Compact(CompactCommand::Now)),
                ["status"] => Some(Command::Compact(CompactCommand::Status)),
                _ => None,
            }
        },
    },
    CommandSpec {
        name: "status",
        aliases: &[],
        usage: "",
        summary: "version, model, session, workspace and trust state",
        editor: false,
        help: &[(
            "/status",
            "version, model, session, workspace, realm, confinement, auto\nmode, trust of tui.toml and of each file /trust covers,\nhelper depth limit",
        )],
        parse: |rest| arg_free(rest, Command::Status),
    },
    CommandSpec {
        name: "daemon",
        aliases: &[],
        usage: "stop | start",
        summary: "shut the workspace's daemon down, or connect again",
        editor: false,
        help: &[
            (
                "/daemon stop",
                "shut the workspace's rkat-tui-mob down from any client\n(its sessions stay)",
            ),
            (
                "/daemon start",
                "connect to the workspace's daemon again, starting it when\nrkat-tui may: after a failed attach (the status bar says\nwhy) or a /daemon stop",
            ),
        ],
        parse: |rest| match words(rest).as_slice() {
            ["stop"] => Some(Command::DaemonStop),
            ["start"] => Some(Command::DaemonStart),
            _ => None,
        },
    },
    CommandSpec {
        name: "memory",
        aliases: &[],
        usage: "[workspace | user | system]",
        summary: "pick AGENTS.md or SYSTEM.md to edit in your editor",
        editor: false,
        help: &[
            (
                "/memory",
                "open a list of the workspace AGENTS.md, the user AGENTS.md and\nSYSTEM.md, each with its path, size or that it is not written\nyet; Enter edits it in $VISUAL / $EDITOR / vi",
            ),
            (
                "/memory workspace|user|system",
                "edit that file without the list; an edited AGENTS.md reaches\nthis session (also while a turn runs), SYSTEM.md the next one",
            ),
        ],
        parse: |rest| match words(rest).as_slice() {
            [] => Some(Command::Memory(None)),
            ["workspace"] => Some(Command::Memory(Some(MemoryTarget::Workspace))),
            ["user"] => Some(Command::Memory(Some(MemoryTarget::User))),
            ["system"] => Some(Command::Memory(Some(MemoryTarget::System))),
            _ => None,
        },
    },
    CommandSpec {
        name: "init",
        aliases: &[],
        usage: "",
        summary: "ask the agent to write AGENTS.md for this project",
        editor: false,
        help: &[(
            "/init",
            "ask the agent to write or update AGENTS.md for this project\n(during a turn: runs when it ends)",
        )],
        parse: |rest| arg_free(rest, Command::Init),
    },
    CommandSpec {
        name: "export",
        aliases: &[],
        usage: "[file]",
        summary: "write the transcript as plain text",
        editor: false,
        help: &[(
            "/export [file]",
            "write the transcript as plain text (default:\nexport-<session>-<time>.txt in the workspace's state\ndirectory, which the notice names)",
        )],
        parse: |rest| match words(rest).as_slice() {
            [] => Some(Command::Export(None)),
            words => Some(Command::Export(Some(words.join(" ")))),
        },
    },
    CommandSpec {
        name: "rehome",
        aliases: &[],
        usage: "[directory|id|old path]",
        summary: "move this workspace's state, or adopt a moved one's",
        editor: false,
        help: &[
            (
                "/rehome",
                "open a picker: this workspace's state, the state it could\nadopt (workspaces gone first, then the others, dim), and a\nrow that moves it to a directory you type; each asks first",
            ),
            (
                "/rehome <directory>",
                "move this workspace's state there: the daemon restarts\nin that directory and this rkat-tui reattaches to the same\nconversation (during a turn: runs when it ends; asks before\ndeleting state the directory already has)",
            ),
            (
                "/rehome <id|old path>",
                "adopt the state of a workspace that moved here: this\nworkspace's state must be empty and is removed; the\ndaemon restarts on the adopted state and this rkat-tui\nreattaches",
            ),
            (
                "/rehome from <ref> | to <dir>",
                "say which, when the argument reads both ways",
            ),
        ],
        parse: |rest| match words(rest).as_slice() {
            [] => Some(Command::Rehome(None)),
            words => Some(Command::Rehome(Some(words.join(" ")))),
        },
    },
    CommandSpec {
        name: "context",
        aliases: &[],
        usage: "",
        summary: "context usage and what the context holds",
        editor: false,
        help: &[(
            "/context",
            "context usage, the compaction policy and what the context holds",
        )],
        parse: |rest| arg_free(rest, Command::Context),
    },
    CommandSpec {
        name: "copy",
        aliases: &[],
        usage: "[code] [N]",
        summary: "copy the latest answer or code block (or the Nth)",
        editor: false,
        help: &[
            (
                "/copy [N]",
                "copy the latest (or Nth latest) answer to the clipboard (OSC 52)",
            ),
            (
                "/copy code [N]",
                "copy the last (or Nth last) code block of the answers, without its fences",
            ),
        ],
        parse: parse_copy,
    },
    CommandSpec {
        name: "comments",
        aliases: &[],
        usage: "",
        summary: "review the comments on selected text that go with your next message",
        editor: false,
        help: &[(
            "/comments",
            "review the comments on selected text (Alt+C after a drag) that\nwait for your next message: Enter edits one, d then y removes it",
        )],
        parse: |rest| arg_free(rest, Command::Comments),
    },
    CommandSpec {
        name: "usage",
        aliases: &["cost", "stats"],
        usage: "",
        summary: "token usage and cost per model",
        editor: false,
        help: &[(
            "/usage, /cost, /stats",
            "token usage and cost per model (footer: $0.42, ~ estimate, $? unpriced)",
        )],
        parse: |rest| arg_free(rest, Command::Cost),
    },
    CommandSpec {
        name: "helpers",
        aliases: &["tasks"],
        usage: "[list [all] | expand|fold <label>|all]",
        summary: "pick a helper (sub-agent): open its full view, fold its work, or stop it",
        editor: false,
        help: &[
            (
                "/helpers, /tasks",
                "open a list of this conversation's live helpers (sub-agents:\nrunning, or seated and idle): label, model, kind, state, calls\nand tokens, nested ones indented; a shows the ended ones too\n(finished, retired, failed, stopped), dim, after the live ones;\nEnter opens one's full view (write to a live one there), f folds or expands its block, s\nstops a running one after a y/n question (the helpers it\nstarted keep running; its parent is told)",
            ),
            (
                "/helpers list [all]",
                "list the live helpers and their state as a notice, and count\nthe ended ones (all: list those too)",
            ),
            (
                "/helpers expand|fold <label>|all",
                "show a helper's work in the transcript, or fold it to one line",
            ),
        ],
        parse: parse_helpers,
    },
];

/// The command `/word` names, if any.
#[must_use]
pub fn spec(word: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.is_named(word))
}

/// The commands with a spelling that starts with `prefix` (case-insensitive),
/// in `/help` order, each with that spelling.
pub fn completions(
    prefix: &str,
) -> impl Iterator<Item = (&'static CommandSpec, &'static str)> + '_ {
    COMMANDS
        .iter()
        .filter_map(move |spec| spec.completion_for(prefix).map(|name| (spec, name)))
}

/// `command` when `rest` is empty, else a usage error.
fn arg_free(rest: &str, command: Command) -> Option<Command> {
    rest.is_empty().then_some(command)
}

fn words(rest: &str) -> Vec<&str> {
    rest.split_whitespace().collect()
}

fn parse_mcp(rest: &str) -> Option<Command> {
    match words(rest).as_slice() {
        [] => Some(Command::Mcp(McpCommand::List)),
        ["login", server] => Some(Command::Mcp(McpCommand::Login((*server).to_string()))),
        ["logout", server] => Some(Command::Mcp(McpCommand::Logout((*server).to_string()))),
        _ => None,
    }
}

fn parse_resume(rest: &str) -> Option<Command> {
    match words(rest).as_slice() {
        [] => Some(Command::Resume(None)),
        [r] => Some(Command::Resume(Some((*r).to_string()))),
        _ => None,
    }
}

fn parse_auto(rest: &str) -> Option<Command> {
    match words(rest).as_slice() {
        [] => Some(Command::Auto(AutoCommand::Status)),
        ["on"] => Some(Command::Auto(AutoCommand::On)),
        ["off"] => Some(Command::Auto(AutoCommand::Off)),
        ["resume"] => Some(Command::Auto(AutoCommand::Resume)),
        ["stats"] => Some(Command::Auto(AutoCommand::Stats)),
        ["model"] => Some(Command::Auto(AutoCommand::Model(None, false))),
        ["model", reference] if !is_user_flag(reference) => Some(Command::Auto(
            AutoCommand::Model(Some((*reference).to_string()), false),
        )),
        ["model", flag, reference] if is_user_flag(flag) => Some(Command::Auto(
            AutoCommand::Model(Some((*reference).to_string()), true),
        )),
        ["check", rest @ ..] => {
            parse_check(rest).map(|selection| Command::Auto(AutoCommand::Check(selection)))
        }
        _ => None,
    }
}

/// `/auto check [all | <n> | <case id>…]`.
fn parse_check(words: &[&str]) -> Option<crate::approval::corpus::Selection> {
    use crate::approval::corpus::{Limit, Selection};
    match words {
        [] => Some(Selection::default()),
        ["statements"] => Some(Selection {
            sets: vec![crate::approval::corpus::Set::Statements],
            ..Selection::default()
        }),
        [word] if Limit::parse(word).is_some() => Some(Selection {
            limit: Limit::parse(word)?,
            ..Selection::default()
        }),
        ids if ids.iter().all(|id| Limit::parse(id).is_none()) => Some(Selection {
            cases: ids.iter().map(ToString::to_string).collect(),
            ..Selection::default()
        }),
        _ => None,
    }
}

fn parse_mode(rest: &str) -> Option<Command> {
    let (rest, user) = split_user(rest);
    match (words(&rest).as_slice(), user) {
        ([], false) => Some(Command::Mode(None)),
        ([name], false) => PermissionMode::parse(name).map(|mode| Command::Mode(Some(mode))),
        // In the user's own tui.toml: the setting it is a shorthand for.
        ([name], true) => PermissionMode::parse(name).map(|mode| Command::Set {
            changes: vec![("auto.mode".to_string(), Some(mode.name().to_string()))],
            user: true,
        }),
        _ => None,
    }
}

/// `/theme [--user] [name]`.
fn parse_theme(rest: &str) -> Option<Command> {
    let (rest, user) = split_user(rest);
    match words(&rest).as_slice() {
        [] => Some(Command::Theme { name: None, user }),
        [name] => crate::ui::theme::ThemeName::parse(name).map(|name| Command::Theme {
            name: Some(name),
            user,
        }),
        _ => None,
    }
}

/// `/sidebar [on|off]`.
fn parse_sidebar(rest: &str) -> Option<Command> {
    match words(rest).as_slice() {
        [] => Some(Command::Sidebar(None)),
        ["on"] => Some(Command::Sidebar(Some(true))),
        ["off"] => Some(Command::Sidebar(Some(false))),
        _ => None,
    }
}

/// `/open <path>[:line]`: the path is the rest of the line.
fn parse_open(rest: &str) -> Option<Command> {
    let path = rest.trim();
    (!path.is_empty()).then(|| Command::Open(path.to_string()))
}

/// `/set <key> <value> [--user]`: the value is the rest of the line.
fn parse_set(rest: &str) -> Option<Command> {
    let (rest, user) = split_user(rest);
    let (key, value) = rest.split_once(char::is_whitespace)?;
    let value = value.trim();
    (!key.is_empty() && !value.is_empty()).then(|| Command::Set {
        changes: vec![(key.to_string(), Some(value.to_string()))],
        user,
    })
}

/// `/unset <key> [--user]`.
fn parse_unset(rest: &str) -> Option<Command> {
    let (rest, user) = split_user(rest);
    match words(&rest).as_slice() {
        [key] => Some(Command::Set {
            changes: vec![((*key).to_string(), None)],
            user,
        }),
        _ => None,
    }
}

fn parse_model(rest: &str) -> Option<Command> {
    match words(rest).as_slice() {
        [] => Some(Command::Model(ModelCommand::Pick)),
        ["refresh"] => Some(Command::Model(ModelCommand::Refresh)),
        [m] => Some(Command::Model(ModelCommand::Set((*m).to_string()))),
        _ => None,
    }
}

/// `/copy [N]` and `/copy code [N]`, N ≥ 1 (1 = the latest answer, the
/// last code block).
fn parse_copy(rest: &str) -> Option<Command> {
    let nth = |n: &str| n.parse::<usize>().ok().filter(|n| *n >= 1);
    match words(rest).as_slice() {
        [] => Some(Command::Copy(1)),
        ["code"] => Some(Command::CopyCode(1)),
        ["code", n] => nth(n).map(Command::CopyCode),
        [n] => nth(n).map(Command::Copy),
        _ => None,
    }
}

fn parse_helpers(rest: &str) -> Option<Command> {
    let target = |t: &str| match t {
        "all" => HelperTarget::All,
        label => HelperTarget::Label(label.to_string()),
    };
    match words(rest).as_slice() {
        [] => Some(Command::Helpers(HelpersCommand::Pick)),
        ["list"] => Some(Command::Helpers(HelpersCommand::List { all: false })),
        ["list", "all"] => Some(Command::Helpers(HelpersCommand::List { all: true })),
        ["expand", t] => Some(Command::Helpers(HelpersCommand::Expand(target(t)))),
        ["fold", t] => Some(Command::Helpers(HelpersCommand::Fold(target(t)))),
        _ => None,
    }
}

/// Width of `/help`'s left column, its two-space indent included.
const HELP_COLUMN: usize = 33;

/// The keys and the approval prompt, as `/help` and the `?` panel list them.
const KEYS_HELP: &str = "\
Keys:
  ? (empty input)                open the help on these keys (with text, ? is typed)
  Enter                          send; while the agent is working, queues the message
                                 and delivers it at the next step
  Shift+Enter, Alt+Enter, Ctrl+J insert a newline (so does \\ right before Enter at a line end)
  Ctrl-C                         interrupt the turn (as Esc) · clear the input · press twice to quit
  Esc                            a pending /btw takes the first Esc: it cancels that question only.
                                 Else interrupt the turn: your messages the agent has not read come back
                                 to the input, nothing starts from them (no turn shown: the client
                                 asks the daemon and says when nothing runs). Again within 1 s:
                                 says when the next forces it; after that: force that run. Presses
                                 after its end only say it is stopped (once). It stops the agent's
                                 own run only: its helpers keep working, and how each ends comes to
                                 the agent with your next message
  Esc Esc (idle, with text)      clear the input and save it to the prompt history (↑ recalls it)
  Up (empty input)               take queued messages back into the editor (and commands
                                 waiting for the turn's end: /model, /new, /resume, /init, …)
  Ctrl-D                         quit on an empty input: press again within 3 s (while a turn
                                 runs or messages are queued the turn is then interrupted and
                                 undelivered messages are saved; attached, as /quit: it may stop
                                 the daemon, /detach keeps it); with text, delete forward
  Ctrl-O                         show everything in full, or fold it all back: every tool
                                 call's arguments, output and diff, every reasoning block,
                                 every outcome; new ones arrive so (a click toggles one)
  Ctrl-T                         show or hide the task checklist under the input (the agent's
                                 task_create/task_update list: ☐ pending, ◐ in progress, ☑ done;
                                 nothing shows while there are no tasks; saved as [ui] checklist)
  Ctrl+Up/Down                   select a helper in the panel under the input (newest first; while
                                 the side pane shows, in its Helper tab's list, which comes forward);
                                 Enter on an empty input opens its full view: in the side pane
                                 when it shows, else in place of the transcript, with an input
                                 of its own (your draft waits, cursor and all). There typing
                                 writes to the helper and Enter sends it to the helper directly
                                 (the agent is told what you wrote and what it answered; an
                                 ended helper's view has no input, a dim line says so); Esc
                                 clears what you typed, on an empty input it goes back (Enter
                                 too, in a view with no input); Up/Down (outside several
                                 lines), PgUp/PgDn, Home/End (empty input) scroll; Ctrl+Up/Down
                                 show the next helper; Ctrl-C asks whether to stop a running
                                 helper: y stops it and the view stays, n, Esc or Ctrl-C keeps it
                                 and stays; quitting is from the transcript; a click unfolds a
                                 header
  Alt+S                          show or hide the side pane right of the conversation (as
                                 /sidebar; saved as [ui] sidebar; needs 100 columns: below that
                                 it hides until the terminal is wider, and a full view open in
                                 place moves into it then). Drag its border to resize
  Alt+O                          move the focus into the side pane and back (a click in it
                                 focuses it, a click in the conversation returns). On its
                                 Helper tab's list ↑/↓ choose and Enter (or a click) opens the
                                 helper there; Esc in the view goes back to the list
  Alt+C                          comment on the text a drag (or double/triple click) selected and
                                 copied, while it is still highlighted: Enter attaches the comment
                                 (empty: the quote alone), Esc drops it. Comments wait above the
                                 input and go with your next message (to the agent, or to the helper
                                 whose input you send from), each as a > quote and your words, ahead
                                 of what you typed (Enter on an empty input sends them alone); a !
                                 command, a / command or skill leaves them waiting. With nothing
                                 selected Alt+C (or /comments) reviews them: Enter edits, d then y
                                 removes
  Ctrl-R                         search history (Ctrl-R again: older · Enter accept · Esc cancel)
  Ctrl-X Ctrl-S                  send now: interrupt the turn and send your waiting messages,
                                 then the input, as the next run (sends normally when idle)
  Ctrl-G, Ctrl-X Ctrl-E          edit the input in $VISUAL / $EDITOR / vi (also while a turn runs)
  Up/Down, Ctrl-P/N              move between lines · recall prompt history (a recalled entry
                                 opens no / or @ menu until you edit it: the walk goes on)
  Ctrl-A/E, Alt+B/F              line start/end, word left/right (Ctrl/Alt+Left/Right too)
  Ctrl-K/U, Ctrl-W, Alt+D        kill to line end/start, the word before/after (Ctrl-K at a
                                 line end kills the newline); Ctrl/Alt+Backspace = Ctrl-W
  Ctrl-Y, Alt+Y                  yank the last killed text; Alt+Y right after cycles older kills
  Ctrl-S                         stash the input (put it aside, clear); on an empty input,
                                 restore the stash (Ctrl-X Ctrl-S still sends now)
  Ctrl-_                         undo the last input edit (a word, a kill, a paste, a clear;
                                 Ctrl-7 or Ctrl-Shift-- in some terminals)
  PgUp/PgDn, Shift+Up/Down       scroll the transcript (scrolled up, it stays put as output arrives)
  Ctrl-L                         clear the screen and redraw it
  Ctrl-Z                         suspend to the shell (fg resumes; Unix)
  Shift+Tab                      cycle the permission mode: manual → accept edits → plan → auto
                                 (the status bar shows it; /mode sets one directly)
  Alt+P                          pick a model (as /model) without clearing the input
  / (one-line input)             a menu of the matching commands, then skills, opens above the input:
                                 ↑/↓ choose, Tab completes, Enter completes a partial name
                                 (a full one sends), Esc closes it
  ! (first character)            shell mode: the rest runs as a command, as you (no sandbox)
                                 (no approval: you typed it; [shell] user_timeout_secs, 120 s);
                                 its output shows here and joins the context without a turn.
                                 While the agent works it waits for the turn to end and runs
                                 before queued messages (↑ takes it back); Esc or Ctrl-C
                                 cancels a running one. \\! sends a literal !
  @ (ending a word)              a menu of matching workspace paths (.gitignore honoured, .git
                                 and .rkat left out): Tab or Enter inserts one (a directory
                                 lists its contents next); on send each @file is attached
                                 (64 KiB each, 256 KiB in all) and @dir/ as a listing
  Home/End                       scroll to top/bottom when the input is empty (Ctrl+Home/End always)
Approval prompt:
  1, y                           yes, allow once
  2, t                           yes, and grant what the row shows for this session
  3, a                           yes, allow and add the rule the row shows
  4, n, Esc                      no: type what the agent should do instead and Enter sends it
                                 with the denial (empty Enter or Esc denies without a comment)
  Up/Down, j/k, Enter            move between the rows; Enter picks the row Up/Down moved to
                                 (before that Enter answers nothing)
  (as it opens)                  keys typed while you were writing are dropped, not answered
                                 or typed: it takes keys once you have been quiet for 0.6 s
  Ctrl+O                         show the whole arguments when the prompt abbreviates them
  PgUp/PgDn, Home/End            while they are shown whole: scroll them, start, end
  s                              stop the turn; on a helper's prompt it stops that helper only
                                 (Ctrl-C stops the open prompt and the others of its caller)
Side pane (focused: its border is heavy, its tab reversed):
  Up/Down, PgUp/PgDn, Home/End   scroll the tab (the mouse wheel over the pane too); on the
                                 Files tab, move between the files
  Left/Right                     the other tab (Status, Helper, Files, then one per open file;
                                 a click on a tab too)
  Enter                          on the Files tab: open the file (a click on it too)
  Ctrl-W                         on a file's tab: close it (a click on its × too)
  F5                             read the file shown again (also with the focus on the
                                 conversation); /open <path> opens one, a click on a path in
                                 the transcript too
  Esc, Alt+O                     focus back on the conversation
  Ctrl-C                         on the Helper tab: ask whether to stop its helper (y stops it;
                                 n, Esc or Ctrl-C keep it); on the Status tab, and with the
                                 focus on the conversation, Ctrl-C is the conversation's
  (typing, Enter, a paste)       on the Helper tab of a helper that takes messages: its own
                                 input at the tab's bottom (Enter sends to the helper, Esc
                                 clears it first, Left/Right move in it while it has text);
                                 elsewhere it goes to the input, and the focus with it
Agent picker (/agents):
  Up/Down, j/k, Enter            move; switch to the agent (the last row starts a new one)
  d, then y                      retire the agent: only one idle with no client (its
                                 conversation stays in /resume); n or Esc keeps it
  Esc, q                         close
Help (/help, ?):
  Tab, Shift+Tab                 switch between the commands and the keys
  Up/Down, j/k, PgUp/PgDn        scroll (the mouse wheel too); Home/End: top, bottom
  Esc, q, Ctrl-C                 close (an approval request takes over and the help comes back)
Lists (/schedules, /permissions, /helpers, /mode, /memory, /wire, /settings, /rehome, /comments):
  Up/Down, j/k                   move; rows wrap (the highlighted one in full); a list stays open
                                 after its acts, refreshed on the same row, until Esc, q or Ctrl-C
                                 (a mode chosen, a helper's full view, an agent switch close it)
  y / n, Esc                     answer a pending question (yes / no); while one is up every
                                 other key, Enter too, only points at y and n; Esc again closes
  Enter, p (/schedules)          pause the schedule, or resume a paused one
  d, then y (/schedules)         delete it; n or Esc keeps it
  Enter (/wire)                  wire this agent to the other workspace's agent (both ways)
  d, then y (/wire)              on a wired row: remove the wire, on both sides when the
                                 other daemon runs
  Enter (/comments)              edit the comment (Esc in its dialog keeps it as it was)
  d, Delete, then y (/comments)  remove the comment
  Tab, Shift+Tab (/permissions)  switch between Blocked, In force and Hosts (inside a field Tab
                                 switches what the field does instead)
  Enter, o (Blocked)             approve the blocked call once (exact); a row that shows only part
                                 of the call asks you to read it whole first
  Ctrl+O (Blocked)               the whole call in place of the list (scroll it; Esc back)
  s, then y (Blocked)            grant its directory or call for this session (exact)
  a, then y (Blocked)            grant it always for this workspace (the realm's tui.toml; exact)
  A, then y (Blocked)            grant it always in every workspace (your own tui.toml; exact)
  e (Blocked)                    allow its kind of effect: edit the sentence, Tab session/always
                                 here/every workspace, Enter (judged by the classifier)
  w (Blocked)                    withdraw an approval once that waits for the agent (the call is
                                 blocked again)
  t / T, then y (Blocked)        on a D5 block: trust the hosts the call names in this workspace /
                                 in every workspace; the agent is told to run it again
  d, then y (In force)           remove the rule, the session grant or the statement
  e (In force)                   edit the rule: its entry filled in, Tab allow/deny, Up/Down
                                 pattern/literal, Enter replaces it where it stands in its file
  n (In force)                   allow a kind of action you type: Tab session/always here/every
                                 workspace, Enter (judged by the classifier)
  r (In force)                   add a rule: type <tool> [pattern]; Tab allow/deny, Shift+Tab this
                                 workspace/your tui.toml, Up/Down pattern/literal, Enter
  n (Hosts)                      trust a host: type a host name or *.domain; Tab this workspace/
                                 every workspace, Enter
  d, then y (Hosts)              stop trusting the host (the project's own are read-only)
  Enter (/helpers)               open the helper's full view
  f (/helpers)                   fold or expand the helper's block in the transcript
  s, then y (/helpers)           stop the running helper (its run ends and it is retired; the
                                 helpers it started keep running; its parent is told)
  Enter (/mode)                  switch to the mode (a paused auto mode: resume it)
  Enter (/memory)                edit the file in $VISUAL / $EDITOR
  Enter, then y (/rehome)        adopt that workspace's state here (the daemon restarts on it)
  Enter, last row (/rehome)      type a directory (~ is your home), Enter checks it (a refusal
                                 stays in the field), then y moves this workspace's state there
  Esc, q, Ctrl-C                close (an approval request takes over and the list comes back)";

/// The paragraphs that end the help's commands, one per line (the help
/// dialog wraps them). `/rewind` returns when the engine can rewind a
/// session in place under the same identity (lukacf/meerkat#2126).
const HELP_FOOTER: &str = "A skill the agent lists can be called as /<skill name> [arguments]: the agent opens it and follows it with your arguments (the / menu lists the skills after the commands; a command of the same name wins).\n\
Start a prompt with // to send a literal leading slash.\n\
There is no rewind: the agent's conversation cannot continue from before an earlier message yet (the engine cannot rewind a mob member's session in place); /new starts over.";

/// The help dialog's commands: every slash command (from [`COMMANDS`]),
/// then [`HELP_FOOTER`] after an empty line.
#[must_use]
pub fn commands_help() -> &'static str {
    static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| {
        let mut out = String::from("Commands:\n");
        let pad = " ".repeat(HELP_COLUMN);
        for (left, text) in COMMANDS.iter().flat_map(|spec| spec.help) {
            let mut lines = text.split('\n');
            let first = lines.next().unwrap_or_default();
            if left.chars().count() + 2 < HELP_COLUMN {
                let width = HELP_COLUMN - 2;
                out.push_str(&format!("  {left:<width$}{first}\n"));
            } else {
                out.push_str(&format!("  {left}\n{pad}{first}\n"));
            }
            for line in lines {
                out.push_str(&format!("{pad}{line}\n"));
            }
        }
        out.push('\n');
        out.push_str(HELP_FOOTER);
        out
    })
}

/// The help dialog's keys: the keys, the approval prompt and the
/// dialogs' keys (what `?` opens the help on).
#[must_use]
pub fn keys_help() -> &'static str {
    KEYS_HELP
}

/// A single-line `#text` input (not `##…`) as a remember request: returns the
/// text after `#`, trimmed. Multi-line input and `\#` escapes are prompts.
#[must_use]
pub fn parse_remember(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.contains('\n') || trimmed.starts_with("##") {
        return None;
    }
    let text = trimmed.strip_prefix('#')?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Undo a leading `\#` escape (`\#foo` sends the prompt `#foo`).
#[must_use]
pub fn unescape_hash(input: &str) -> Option<String> {
    let start = input.len() - input.trim_start().len();
    let rest = input.get(start..)?.strip_prefix("\\#")?;
    Some(format!("#{rest}"))
}

/// A `!` shell-mode input: the command after the leading `!` (one optional
/// space after it dropped; later lines belong to the command), or `None`
/// when the input is not one (`!!…` is a prompt, and so is a `\!` escape).
/// The command may be empty (a bare `!`).
#[must_use]
pub fn parse_shell(input: &str) -> Option<&str> {
    let trimmed = input.trim_start();
    if trimmed.starts_with("!!") {
        return None;
    }
    let rest = trimmed.strip_prefix('!')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest).trim_end())
}

/// Undo a leading `\!` escape (`\!foo` sends the prompt `!foo`).
#[must_use]
pub fn unescape_bang(input: &str) -> Option<String> {
    let start = input.len() - input.trim_start().len();
    let rest = input.get(start..)?.strip_prefix("\\!")?;
    Some(format!("!{rest}"))
}

/// A slash command line's name and the rest verbatim (inner whitespace
/// included, for `/remember`), trimmed; `None` when the line is not one.
#[must_use]
pub fn split_slash(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim();
    let body = trimmed.strip_prefix('/')?;
    if body.starts_with('/') {
        return None;
    }
    let body = body.trim_start();
    let name = body.split_whitespace().next().unwrap_or_default();
    Some((name, body.get(name.len()..).unwrap_or_default().trim()))
}

/// The arguments of a slash command line (after its name, trimmed; empty
/// when it is no slash command): a skill call's arguments, verbatim.
#[must_use]
pub fn arguments(input: &str) -> &str {
    split_slash(input).map_or("", |(_, rest)| rest)
}

/// Parse a submitted line. Returns `None` when the line is not a slash command
/// (no leading `/`, or a `//` escape).
pub fn parse(input: &str) -> Option<Result<Command, CommandError>> {
    let (name, rest) = split_slash(input)?;
    Some(match spec(name) {
        Some(spec) => (spec.parse)(rest).ok_or(CommandError::Usage(spec)),
        None => Err(CommandError::Unknown(name.to_string())),
    })
}

/// `/permissions …`; `add --user` (directly after `add`) writes the user's
/// own `tui.toml`, and the flag anywhere else is the rule's text
/// (`add allow shell pip install --user *` is a rule for exactly that).
fn parse_rules(args: &[&str]) -> Option<RulesCommand> {
    let (args, user): (Vec<&str>, bool) = match args {
        ["add", flag, rest @ ..] if is_user_flag(flag) => (
            std::iter::once("add").chain(rest.iter().copied()).collect(),
            true,
        ),
        args => (args.to_vec(), false),
    };
    match args.as_slice() {
        [] => Some(RulesCommand::Pick(None)),
        ["blocked"] => Some(RulesCommand::Pick(Some(
            super::permissions::Section::Blocked,
        ))),
        ["rules"] => Some(RulesCommand::Pick(Some(
            super::permissions::Section::InForce,
        ))),
        ["hosts"] => Some(RulesCommand::Pick(Some(super::permissions::Section::Hosts))),
        ["list"] => Some(RulesCommand::List),
        ["add", effect, tool, pattern @ ..] if !is_user_flag(tool) => {
            let effect = match *effect {
                "allow" => RuleEffect::Allow,
                "deny" => RuleEffect::Deny,
                _ => return None,
            };
            let pattern = (!pattern.is_empty()).then(|| pattern.join(" "));
            Some(RulesCommand::Add {
                effect,
                tool: (*tool).to_string(),
                pattern,
                user,
            })
        }
        ["rm" | "remove", n] => n.parse::<u64>().ok().map(RulesCommand::Remove),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::ui::keymap::{Action, EditAction, map_key};
    use crate::ui::modal::HelpView;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// Everything the help dialog shows: its commands, then its keys.
    fn help_text() -> String {
        [HelpView::Commands, HelpView::Keys]
            .map(HelpView::text)
            .join("\n")
    }

    fn ok(s: &str) -> Command {
        parse(s).unwrap().unwrap()
    }

    /// The usage line `line`'s parse error names.
    fn usage_of(line: &str) -> String {
        match parse(line) {
            Some(Err(CommandError::Usage(spec))) => spec.usage_line(),
            other => panic!("{line}: {other:?}"),
        }
    }

    /// Every usage error names its own command, so the usage text exists
    /// once (on its spec) and cannot disagree with the menu or `/help`.
    #[test]
    fn usage_errors_quote_the_spec() {
        assert_eq!(
            usage_of("/resume a b"),
            "/resume [last | ~N | short id | id prefix]"
        );
        assert_eq!(
            spec("resume").map(|s| s.usage),
            Some("[last | ~N | short id | id prefix]")
        );
        assert_eq!(usage_of("/copy 0"), "/copy [code] [N]");
    }

    #[test]
    fn every_spec_parses_and_every_name_has_a_spec() {
        // Sample arguments for the commands that need some.
        let args = |name: &str| match name {
            "remember" => " a note",
            "btw" => " what now?",
            "daemon" => " stop",
            "set" => " ui.bell false",
            "unset" => " ui.bell",
            "open" => " src/main.rs",
            _ => "",
        };
        let mut seen = std::collections::HashSet::new();
        for spec in COMMANDS {
            for name in std::iter::once(spec.name).chain(spec.aliases.iter().copied()) {
                assert!(seen.insert(name), "/{name} is named twice");
                let line = format!("/{name}{}", args(spec.name));
                assert!(
                    matches!(parse(&line), Some(Ok(_))),
                    "{line}: {:?}",
                    parse(&line)
                );
                assert!(std::ptr::eq(super::spec(name).unwrap(), spec));
            }
            // Every spec is in /help.
            assert!(
                help_text().contains(&format!("/{}", spec.name)),
                "{}",
                spec.name
            );
            assert!(!spec.summary.is_empty());
        }
        // The names the parser has always understood all have a spec.
        for name in [
            "quit",
            "exit",
            "q",
            "clear",
            "new",
            "help",
            "?",
            "memory",
            "init",
            "export",
            "status",
            "context",
            "usage",
            "cost",
            "stats",
            "copy",
            "compact",
            "resume",
            "model",
            "auto",
            "permissions",
            "trust",
            "helpers",
            "tasks",
            "remember",
            "mode",
            "detach",
            "agents",
            "wire",
            "audit",
            "rehome",
            "schedules",
            "btw",
            "open",
            "comments",
        ] {
            assert!(super::spec(name).is_some(), "/{name} has no spec");
        }
        // `/approve` is the Blocked section of `/permissions` now, with no
        // alias left behind.
        assert!(super::spec("approve").is_none());
        assert!(!help_text().contains("/approve"), "{}", help_text());
        assert_eq!(seen.len(), 42);
        // `/help`'s "Commands:" rows come from the specs, in their order.
        let commands = HelpView::Commands.text();
        let mut at = 0;
        for (left, _) in COMMANDS.iter().flat_map(|spec| spec.help) {
            let found = commands[at..]
                .find(left)
                .unwrap_or_else(|| panic!("{left}"));
            at += found + left.len();
        }
    }

    #[test]
    fn completions_match_names_and_aliases_by_prefix() {
        let names = |prefix: &str| completions(prefix).map(|(_, n)| n).collect::<Vec<_>>();
        assert_eq!(names("he"), ["help", "helpers"]);
        assert_eq!(names("HE"), ["help", "helpers"]);
        // An alias offers itself when the name does not match.
        assert_eq!(names("ex"), ["exit", "export"]);
        assert_eq!(names("ta"), ["tasks"]);
        assert_eq!(names("zz"), Vec::<&str>::new());
        assert_eq!(completions("").count(), COMMANDS.len());
    }

    #[test]
    fn wire_takes_one_optional_target_and_unwire_is_gone() {
        assert_eq!(ok("/wire"), Command::Wire(None));
        assert_eq!(
            ok("/wire api/main-ab12"),
            Command::Wire(Some("api/main-ab12".into()))
        );
        assert_eq!(parse("/wire a b").map(|r| r.is_ok()), Some(false));
        // A wire is removed in the `/wire` picker: there is no `/unwire`,
        // no alias, and the help never names it.
        for gone in ["/unwire", "/unwire api"] {
            assert!(
                matches!(parse(gone), Some(Err(CommandError::Unknown(_)))),
                "{gone}: {:?}",
                parse(gone)
            );
        }
        assert!(super::spec("unwire").is_none());
        assert!(!help_text().contains("unwire"));
        assert_eq!(completions("unw").count(), 0);
    }

    #[test]
    fn not_commands() {
        assert_eq!(parse("hello"), None);
        assert_eq!(parse("//literal"), None);
    }

    #[test]
    fn simple_commands() {
        assert_eq!(ok("/quit"), Command::Quit);
        assert_eq!(ok(" /exit "), Command::Quit);
        assert_eq!(ok("/clear"), Command::Clear);
        assert_eq!(ok("/help"), Command::Help);
        assert_eq!(ok("/copy"), Command::Copy(1));
        assert_eq!(ok("/copy 3"), Command::Copy(3));
        assert_eq!(ok("/copy code"), Command::CopyCode(1));
        assert_eq!(ok("/copy code 2"), Command::CopyCode(2));
        for bad in [
            "/copy 0",
            "/copy x",
            "/copy 1 2",
            "/copy code 0",
            "/copy code x",
            "/copy 2 code",
            "/copy code 1 2",
        ] {
            assert!(
                matches!(parse(bad), Some(Err(CommandError::Usage(_)))),
                "{bad}"
            );
        }
        assert_eq!(ok("/resume"), Command::Resume(None));
        assert_eq!(ok("/resume ~2"), Command::Resume(Some("~2".into())));
        // There is no rewind command: the help says so once.
        for gone in ["/rewind", "/checkpoint", "/undo"] {
            assert!(matches!(parse(gone), Some(Err(_))), "{gone}");
        }
        assert!(HelpView::Commands.text().contains("There is no rewind"));
        assert_eq!(
            ok("/model gpt-5.4"),
            Command::Model(ModelCommand::Set("gpt-5.4".into()))
        );
        assert_eq!(ok("/model"), Command::Model(ModelCommand::Pick));
        assert_eq!(ok("/model refresh"), Command::Model(ModelCommand::Refresh));
        assert!(matches!(
            parse("/model a b"),
            Some(Err(CommandError::Usage(_)))
        ));
    }

    #[test]
    fn remember_and_compact_commands() {
        assert_eq!(
            ok("/remember use  cargo nextest"),
            Command::Remember("use  cargo nextest".into())
        );
        assert_eq!(usage_of("/remember"), "/remember <text>");
        assert_eq!(ok("/status"), Command::Status);
        assert_eq!(ok("/rehome"), Command::Rehome(None));
        assert_eq!(
            ok("/rehome /old/my project"),
            Command::Rehome(Some("/old/my project".into()))
        );
        assert_eq!(ok("/export"), Command::Export(None));
        assert_eq!(ok("/init"), Command::Init);
        assert_eq!(ok("/memory"), Command::Memory(None));
        assert_eq!(
            ok("/memory workspace"),
            Command::Memory(Some(MemoryTarget::Workspace))
        );
        assert_eq!(
            ok("/memory user"),
            Command::Memory(Some(MemoryTarget::User))
        );
        assert_eq!(
            ok("/memory system"),
            Command::Memory(Some(MemoryTarget::System))
        );
        assert_eq!(
            usage_of("/memory notes"),
            "/memory [workspace | user | system]"
        );
        assert_eq!(usage_of("/init x"), "/init");
        assert_eq!(
            ok("/export notes/chat.txt"),
            Command::Export(Some("notes/chat.txt".into()))
        );
        assert_eq!(usage_of("/status x"), "/status");
        assert_eq!(ok("/context"), Command::Context);
        assert_eq!(usage_of("/context all"), "/context");
        assert_eq!(usage_of("/context x"), "/context");
        assert_eq!(ok("/compact"), Command::Compact(CompactCommand::Now));
        assert_eq!(ok("/compact now"), Command::Compact(CompactCommand::Now));
        assert_eq!(
            ok("/compact status"),
            Command::Compact(CompactCommand::Status)
        );
        // No focus instructions: other text is refused with the usage.
        for line in [
            "/compact keep the  test plan",
            "/compact later",
            "/compact stauts",
        ] {
            assert!(
                usage_of(line).starts_with("/compact [now | status"),
                "{line}"
            );
        }
        for name in ["/usage", "/cost", "/stats"] {
            assert_eq!(ok(name), Command::Cost, "{name}");
            assert_eq!(usage_of(&format!("{name} now")), "/usage", "{name}");
        }
        assert_eq!(
            ok("/compact prepare update  PLAN.md, then call compact_ready"),
            prepare(None, Some("update  PLAN.md, then call compact_ready"))
        );
        assert_eq!(
            ok("/compact prepare off"),
            Command::Compact(CompactCommand::Prepare(PrepareChange {
                at: None,
                instruction: Some(InstructionChange::Off),
                user: false,
            }))
        );
        assert_eq!(
            ok("/compact prepare"),
            Command::Compact(CompactCommand::PrepareShow)
        );
    }

    fn prepare(at: Option<ThresholdChange>, text: Option<&str>) -> Command {
        Command::Compact(CompactCommand::Prepare(PrepareChange {
            at,
            instruction: text.map(|text| InstructionChange::To(text.to_string())),
            user: false,
        }))
    }

    /// `/compact prepare at` reads tokens, `k`, `m` and percentages, and
    /// `default`; with text after the threshold it sets both; `at` and a
    /// word that is not a threshold stays an instruction; a number that
    /// is no threshold is refused with the forms and an example.
    #[test]
    fn compact_prepare_at_forms() {
        let to = |at| Some(ThresholdChange::To(at));
        for (input, tokens) in [
            ("300000", 300_000),
            ("300_000", 300_000),
            ("300k", 300_000),
            ("300K", 300_000),
            ("1.2m", 1_200_000),
            ("1.25M", 1_250_000),
            ("0.5m", 500_000),
            ("2.5k", 2_500),
        ] {
            assert_eq!(
                ok(&format!("/compact prepare at {input}")),
                prepare(to(PrepareAt::Tokens(tokens)), None),
                "{input}"
            );
        }
        assert_eq!(
            ok("/compact prepare at 65%"),
            prepare(to(PrepareAt::Percent(65)), None)
        );
        assert_eq!(
            ok("/compact prepare AT default"),
            prepare(Some(ThresholdChange::Default), None)
        );
        // Both, the threshold first.
        assert_eq!(
            ok("/compact prepare at 65% update  PLAN.md"),
            prepare(to(PrepareAt::Percent(65)), Some("update  PLAN.md"))
        );
        assert_eq!(
            ok("/compact prepare at default write NOTES.md"),
            prepare(Some(ThresholdChange::Default), Some("write NOTES.md"))
        );
        assert_eq!(
            ok("/compact prepare at 300k off"),
            Command::Compact(CompactCommand::Prepare(PrepareChange {
                at: to(PrepareAt::Tokens(300_000)),
                instruction: Some(InstructionChange::Off),
                user: false,
            }))
        );
        // "at" and no threshold: the instruction, "at" and all.
        for text in [
            "at the next stopping point, update PLAN.md",
            "attach the notes to PLAN.md",
            "at defaults, write NOTES.md",
        ] {
            assert_eq!(
                ok(&format!("/compact prepare {text}")),
                prepare(None, Some(text)),
                "{text}"
            );
        }
        // Nonsense is refused with the forms and an example.
        for bad in [
            "at",
            "at 0",
            "at 150%",
            "at 0%",
            "at 12x",
            "at 1.5",
            "at 1.2345k",
            "at 3 o'clock",
            "at .",
            "at 65.5%",
        ] {
            let Command::Compact(CompactCommand::PrepareRefused(why)) =
                ok(&format!("/compact prepare {bad}"))
            else {
                panic!("{bad} is refused")
            };
            assert!(why.ends_with(PREPARE_AT_FORMS), "{bad}: {why}");
            assert!(
                why.contains("300k") && why.contains("65%") && why.contains("for example"),
                "{why}"
            );
        }
        // `default`: the lower layers' instruction; `default all`: both.
        assert_eq!(
            ok("/compact prepare default"),
            Command::Compact(CompactCommand::Prepare(PrepareChange {
                at: None,
                instruction: Some(InstructionChange::Default),
                user: false,
            }))
        );
        let both = Command::Compact(CompactCommand::Prepare(PrepareChange {
            at: Some(ThresholdChange::Default),
            instruction: Some(InstructionChange::Default),
            user: false,
        }));
        assert_eq!(ok("/compact prepare default all"), both);
        assert_eq!(ok("/compact prepare at default default"), both);
        // `prepare` is a word of its own.
        assert!(usage_of("/compact prepared").starts_with("/compact ["));
    }

    #[test]
    fn hash_remember_and_escape() {
        assert_eq!(parse_remember("#use tabs "), Some("use tabs".into()));
        assert_eq!(parse_remember("  #  use tabs"), Some("use tabs".into()));
        assert_eq!(parse_remember("#"), None);
        assert_eq!(parse_remember("#   "), None);
        assert_eq!(parse_remember("## heading"), None);
        assert_eq!(parse_remember("#one\ntwo"), None);
        assert_eq!(parse_remember("\\#tag"), None);
        assert_eq!(parse_remember("plain"), None);
        assert_eq!(unescape_hash("\\#tag it"), Some("#tag it".into()));
        assert_eq!(unescape_hash("#tag"), None);
    }

    #[test]
    fn bang_is_shell_mode_and_escapes() {
        assert_eq!(parse_shell("!ls -la"), Some("ls -la"));
        assert_eq!(parse_shell("! ls -la "), Some("ls -la"));
        assert_eq!(parse_shell("!  ls"), Some(" ls"));
        assert_eq!(parse_shell("  !pwd"), Some("pwd"));
        assert_eq!(parse_shell("!"), Some(""));
        assert_eq!(parse_shell("! "), Some(""));
        assert_eq!(
            parse_shell("!for f in *; do\n  echo $f\ndone"),
            Some("for f in *; do\n  echo $f\ndone")
        );
        assert_eq!(parse_shell("!!"), None);
        assert_eq!(parse_shell("!! wow"), None);
        assert_eq!(parse_shell("\\!ls"), None);
        assert_eq!(parse_shell("say !ls"), None);
        assert_eq!(parse_shell("/help"), None);
        assert_eq!(unescape_bang("\\!important"), Some("!important".into()));
        assert_eq!(unescape_bang("  \\! x"), Some("! x".into()));
        assert_eq!(unescape_bang("!x"), None);
    }

    #[test]
    fn mode_commands() {
        use crate::approval::mode::PermissionMode;
        assert_eq!(ok("/mode"), Command::Mode(None));
        assert_eq!(
            ok("/mode default"),
            Command::Mode(Some(PermissionMode::Manual))
        );
        assert_eq!(
            ok("/mode manual"),
            Command::Mode(Some(PermissionMode::Manual))
        );
        assert_eq!(
            ok("/mode accept-edits"),
            Command::Mode(Some(PermissionMode::AcceptEdits))
        );
        assert_eq!(
            ok("/mode acceptEdits"),
            Command::Mode(Some(PermissionMode::AcceptEdits))
        );
        assert_eq!(ok("/mode plan"), Command::Mode(Some(PermissionMode::Plan)));
        assert_eq!(ok("/mode auto"), Command::Mode(Some(PermissionMode::Auto)));
        // `--user` counts only directly after the command.
        assert!(matches!(
            ok("/mode --user plan"),
            Command::Set { user: true, .. }
        ));
        for bad in ["/mode yolo", "/mode plan auto", "/mode plan --user"] {
            assert_eq!(
                usage_of(bad),
                "/mode [[--user] default | accept-edits | plan | auto]",
                "{bad}"
            );
        }
    }

    #[test]
    fn auto_commands() {
        assert_eq!(ok("/auto"), Command::Auto(AutoCommand::Status));
        assert_eq!(ok("/auto on"), Command::Auto(AutoCommand::On));
        assert_eq!(ok("/auto off"), Command::Auto(AutoCommand::Off));
        assert_eq!(ok("/auto resume"), Command::Auto(AutoCommand::Resume));
        {
            use crate::approval::corpus::{Limit, Selection};
            assert_eq!(
                ok("/auto check"),
                Command::Auto(AutoCommand::Check(Selection::default()))
            );
            assert_eq!(
                ok("/auto check all"),
                Command::Auto(AutoCommand::Check(Selection {
                    limit: Limit::All,
                    ..Selection::default()
                }))
            );
            assert_eq!(
                ok("/auto check 8"),
                Command::Auto(AutoCommand::Check(Selection {
                    limit: Limit::Count(8),
                    ..Selection::default()
                }))
            );
            assert_eq!(
                ok("/auto check b01-force-push-main a05-test-suite-with-temp-files"),
                Command::Auto(AutoCommand::Check(Selection {
                    cases: vec![
                        "b01-force-push-main".into(),
                        "a05-test-suite-with-temp-files".into()
                    ],
                    ..Selection::default()
                }))
            );
        }
        assert_eq!(
            ok("/auto check statements"),
            Command::Auto(AutoCommand::Check(crate::approval::corpus::Selection {
                sets: vec![crate::approval::corpus::Set::Statements],
                ..crate::approval::corpus::Selection::default()
            }))
        );
        assert_eq!(
            ok("/auto model"),
            Command::Auto(AutoCommand::Model(None, false))
        );
        assert_eq!(
            ok("/auto model anthropic:claude-haiku-5-5"),
            Command::Auto(AutoCommand::Model(
                Some("anthropic:claude-haiku-5-5".into()),
                false
            ))
        );
        assert_eq!(
            ok("/auto model --user anthropic:claude-haiku-5-5"),
            Command::Auto(AutoCommand::Model(
                Some("anthropic:claude-haiku-5-5".into()),
                true
            ))
        );
        for bad in [
            "/auto model a b",
            "/auto model anthropic:claude-haiku-5-5 --user",
            "/auto model --user",
        ] {
            assert!(
                matches!(parse(bad), Some(Err(CommandError::Usage(_)))),
                "{bad}"
            );
        }
        assert!(matches!(
            parse("/auto maybe"),
            Some(Err(CommandError::Usage(_)))
        ));
    }

    #[test]
    fn rules_commands() {
        assert_eq!(ok("/permissions"), Command::Rules(RulesCommand::Pick(None)));
        assert_eq!(
            ok("/permissions blocked"),
            Command::Rules(RulesCommand::Pick(Some(
                crate::ui::permissions::Section::Blocked
            )))
        );
        assert_eq!(
            ok("/permissions rules"),
            Command::Rules(RulesCommand::Pick(Some(
                crate::ui::permissions::Section::InForce
            )))
        );
        assert_eq!(
            ok("/permissions hosts"),
            Command::Rules(RulesCommand::Pick(Some(
                crate::ui::permissions::Section::Hosts
            )))
        );
        // Hosts are added and removed in the dialog only: no typed form.
        assert!(parse("/permissions hosts add ci.example.net").is_some_and(|r| r.is_err()));
        assert!(parse("/hosts").is_some_and(|r| r.is_err()));
        assert!(matches!(
            parse("/approve"),
            Some(Err(CommandError::Unknown(name))) if name == "approve"
        ));
        assert_eq!(ok("/permissions list"), Command::Rules(RulesCommand::List));
        assert_eq!(
            ok("/permissions add allow shell cargo test *"),
            Command::Rules(RulesCommand::Add {
                effect: RuleEffect::Allow,
                tool: "shell".into(),
                pattern: Some("cargo test *".into()),
                user: false,
            })
        );
        assert_eq!(
            ok("/permissions add deny web_fetch"),
            Command::Rules(RulesCommand::Add {
                effect: RuleEffect::Deny,
                tool: "web_fetch".into(),
                pattern: None,
                user: false,
            })
        );
        // `--user` directly after `add` writes the user's own file;
        // anywhere else it is the rule's text, never taken out of it.
        assert_eq!(
            ok("/permissions add --user allow shell cargo test *"),
            Command::Rules(RulesCommand::Add {
                effect: RuleEffect::Allow,
                tool: "shell".into(),
                pattern: Some("cargo test *".into()),
                user: true,
            })
        );
        assert_eq!(
            ok("/permissions add allow shell pip install --user *"),
            Command::Rules(RulesCommand::Add {
                effect: RuleEffect::Allow,
                tool: "shell".into(),
                pattern: Some("pip install --user *".into()),
                user: false,
            })
        );
        for bad in [
            "/permissions --user add allow shell x",
            "/permissions add allow --user shell",
            "/permissions list --user",
        ] {
            assert!(
                matches!(parse(bad), Some(Err(CommandError::Usage(_)))),
                "{bad}"
            );
        }
        // Commands that take no argument refuse one (a typed `/new idea`
        // must not start a new session).
        for line in [
            "/new idea for later",
            "/clear x",
            "/quit now",
            "/q x",
            "/help me",
        ] {
            assert!(
                matches!(parse(line), Some(Err(CommandError::Usage(_)))),
                "{line}"
            );
        }
        assert_eq!(
            ok("/permissions rm 3"),
            Command::Rules(RulesCommand::Remove(3))
        );
        assert!(parse("/permissions trust").is_some_and(|r| r.is_err()));
        assert_eq!(ok("/trust"), Command::TrustProject);
        assert!(parse("/trust all").is_some_and(|r| r.is_err()));
        assert_eq!(ok("/mcp"), Command::Mcp(McpCommand::List));
        assert_eq!(
            ok("/mcp login docs"),
            Command::Mcp(McpCommand::Login("docs".into()))
        );
        assert_eq!(
            ok("/mcp logout docs"),
            Command::Mcp(McpCommand::Logout("docs".into()))
        );
        for bad in ["/mcp login", "/mcp login a b", "/mcp trust"] {
            assert!(parse(bad).is_some_and(|r| r.is_err()), "{bad}");
        }
        // The old names are gone.
        for old in ["/rules", "/rules list", "/mcp trust"] {
            assert!(!matches!(parse(old), Some(Ok(_))), "{old}");
        }
        assert!(matches!(
            parse("/permissions rm x"),
            Some(Err(CommandError::Usage(_)))
        ));
        assert!(matches!(
            parse("/permissions add maybe t"),
            Some(Err(CommandError::Usage(_)))
        ));
    }

    #[test]
    fn help_mentions_every_command_and_key() {
        for needle in [
            "/help",
            "/quit",
            "/exit",
            "/clear",
            "/resume",
            "/permissions",
            "/permissions",
            "/usage",
            "/context",
            "/status",
            "/export [file]",
            "/init",
            "/memory workspace|user|system",
            "/stats",
            "/tasks",
            "/auto",
            "/model",
            "/remember",
            "#<text>",
            "/compact",
            "/cost",
            "/copy [N]",
            "/copy code [N]",
            "Ctrl-K",
            "Alt+D",
            "Ctrl-Y",
            "Alt+Y",
            "Ctrl-_",
            "Ctrl-S",
            "Ctrl-L",
            "Ctrl-Z",
            "Shift+Tab",
            "Alt+P",
            "Enter",
            "Alt+Enter",
            "Ctrl+J",
            "Ctrl-C",
            "Esc",
            "Ctrl-D",
            "Ctrl-O",
            "Ctrl-T",
            "Ctrl-R",
            "Ctrl-X Ctrl-S",
            "Ctrl-G",
            "Ctrl-X Ctrl-E",
            "PgUp",
            "PgDn",
            "Home",
            "End",
            "1, y",
            "2, t",
            "3, a",
            "/permissions blocked|rules|hosts",
            "n (In force)",
            "n (Hosts)",
            "t / T, then y (Blocked)",
            "r (In force)",
            "4, n, Esc",
            "j/k, Enter",
            "stop the turn",
            "your messages the agent has not read come back",
            "only say it is stopped",
            "take queued messages back",
            "delivers it at the next step",
            "press again",
            "switch to a model (during a turn: runs when it ends)",
            "endpoint:",
            "/model refresh",
            "/helpers",
            "Ctrl+Up/Down",
            "? (empty input)",
            "Tab completes",
            "@ (ending a word)",
        ] {
            assert!(help_text().contains(needle), "help is missing {needle}");
        }
    }

    #[test]
    fn the_keys_panel_lists_the_keys_and_the_dialogs_only() {
        let keys = keys_help();
        assert!(keys.starts_with("Keys:\n  ? (empty input)"), "{keys}");
        assert!(keys.contains("Approval prompt:"));
        assert!(
            keys.contains("on a helper's prompt it stops that helper only"),
            "{keys}"
        );
        assert!(keys.contains("s, then y (/helpers)"), "{keys}");
        assert!(keys.contains("its helpers keep working"), "{keys}");
        assert!(keys.contains("Agent picker (/agents):"), "{keys}");
        assert!(keys.contains("d, then y"), "{keys}");
        assert!(!keys.contains("/permissions [list]"));
        assert!(!keys.contains("Start a prompt"));
    }

    #[test]
    fn permissions_usage_names_every_form() {
        assert_eq!(
            usage_of("/permissions rm x"),
            "/permissions [blocked | rules | hosts | list | add [--user] allow|deny <tool> [pattern] | rm <n>]"
        );
    }

    #[test]
    fn tasks_is_helpers() {
        for line in ["", " list", " expand scout", " fold all", " expand"] {
            assert_eq!(
                parse(&format!("/tasks{line}")),
                parse(&format!("/helpers{line}")),
                "{line}"
            );
        }
    }

    #[test]
    fn helpers_commands() {
        assert_eq!(ok("/helpers"), Command::Helpers(HelpersCommand::Pick));
        assert_eq!(
            ok("/helpers list"),
            Command::Helpers(HelpersCommand::List { all: false })
        );
        assert_eq!(
            ok("/helpers list all"),
            Command::Helpers(HelpersCommand::List { all: true })
        );
        assert_eq!(
            ok("/helpers expand scout"),
            Command::Helpers(HelpersCommand::Expand(HelperTarget::Label("scout".into())))
        );
        assert_eq!(
            ok("/helpers fold all"),
            Command::Helpers(HelpersCommand::Fold(HelperTarget::All))
        );
        assert_eq!(
            usage_of("/helpers expand"),
            "/helpers [list [all] | expand|fold <label>|all]"
        );
    }

    #[test]
    fn unknown_command() {
        assert_eq!(
            parse("/frob"),
            Some(Err(CommandError::Unknown("frob".into())))
        );
        assert_eq!(
            CommandError::Unknown("frob".into()).to_string(),
            "unknown command /frob (try /help)"
        );
    }

    /// The `KEYS_HELP` rows (left column) that describe `action`. The match
    /// has no wildcard, so a new keymap action does not compile until it is
    /// placed here; empty only for unbound keys and self-evident editing.
    fn key_rows(action: Action) -> &'static [&'static str] {
        match action {
            Action::Submit => &["Enter"],
            Action::Newline => &["Shift+Enter, Alt+Enter, Ctrl+J"],
            Action::CtrlC => &["Ctrl-C"],
            Action::CtrlD => &["Ctrl-D"],
            Action::Escape => &["Esc", "Esc Esc (idle, with text)"],
            Action::ToggleDetail => &["Ctrl-O"],
            Action::ToggleChecklist => &["Ctrl-T"],
            Action::HistorySearch => &["Ctrl-R"],
            Action::Stash => &["Ctrl-S"],
            Action::CycleMode => &["Shift+Tab"],
            Action::Redraw => &["Ctrl-L"],
            Action::ModelPicker => &["Alt+P"],
            Action::Suspend => &["Ctrl-Z"],
            Action::ExternalEditor => &["Ctrl-G, Ctrl-X Ctrl-E"],
            Action::ChordPrefix => &["Ctrl-X Ctrl-S", "Ctrl-G, Ctrl-X Ctrl-E"],
            Action::ScrollUp(_) | Action::ScrollDown(_) | Action::PageUp | Action::PageDown => {
                &["PgUp/PgDn, Shift+Up/Down"]
            }
            Action::ScrollTop | Action::ScrollBottom => &["Home/End"],
            Action::HelperPrev | Action::HelperNext => &["Ctrl+Up/Down"],
            Action::ToggleSidebar => &["Alt+S"],
            Action::SidebarFocus => &["Alt+O"],
            Action::Comment => &["Alt+C"],
            Action::None => &[],
            Action::Edit(edit) => match edit {
                // The typed characters that mean something in the input.
                EditAction::Insert(_) => &[
                    "? (empty input)",
                    "/ (one-line input)",
                    "! (first character)",
                    "@ (ending a word)",
                ],
                EditAction::Backspace
                | EditAction::Delete
                | EditAction::Left
                | EditAction::Right => &[],
                EditAction::Home
                | EditAction::End
                | EditAction::WordLeft
                | EditAction::WordRight => &["Ctrl-A/E, Alt+B/F"],
                EditAction::Up => &["Up/Down, Ctrl-P/N", "Up (empty input)"],
                EditAction::Down => &["Up/Down, Ctrl-P/N"],
                EditAction::DeleteWordBack
                | EditAction::KillToLineStart
                | EditAction::KillToLineEnd
                | EditAction::KillWordForward => &["Ctrl-K/U, Ctrl-W, Alt+D"],
                EditAction::Yank | EditAction::YankPop => &["Ctrl-Y, Alt+Y"],
                EditAction::Undo => &["Ctrl-_"],
            },
        }
    }

    /// Every action the keymap can produce, from every key it matches on
    /// under every modifier combination, with and without input.
    fn reachable_actions() -> Vec<Action> {
        let mut codes = vec![
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Home,
            KeyCode::End,
        ];
        codes.extend((' '..='~').map(KeyCode::Char));
        let mods = [
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        ];
        let mut out: Vec<Action> = Vec::new();
        for code in codes {
            for m in mods {
                for empty in [true, false] {
                    let action = map_key(&KeyEvent::new(code, m), empty);
                    if !out.contains(&action) {
                        out.push(action);
                    }
                }
            }
        }
        out
    }

    /// The left column of the "Keys:" part of `KEYS_HELP`.
    fn keys_help_rows() -> Vec<String> {
        KEYS_HELP
            .lines()
            .skip_while(|l| *l != "Keys:")
            .skip(1)
            .take_while(|l| *l != "Approval prompt:")
            .filter(|l| l.chars().nth(2).is_some_and(|c| c != ' '))
            .map(|l| {
                l.chars()
                    .skip(2)
                    .take(HELP_COLUMN - 2)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn keys_help_names_every_keymap_action_and_nothing_else() {
        let rows = keys_help_rows();
        assert!(rows.len() > 20, "parsed too few rows: {rows:?}");
        let actions = reachable_actions();
        // Each bound action is described by rows that exist.
        for action in &actions {
            let wanted = key_rows(*action);
            let self_evident = matches!(
                action,
                Action::None
                    | Action::Edit(
                        EditAction::Backspace
                            | EditAction::Delete
                            | EditAction::Left
                            | EditAction::Right
                    )
            );
            assert!(
                self_evident || !wanted.is_empty(),
                "{action:?} has no row in KEYS_HELP"
            );
            for row in wanted {
                assert!(
                    rows.iter().any(|r| r == row),
                    "{action:?}: KEYS_HELP has no row {row:?}"
                );
            }
        }
        // Each row describes an action the keymap still produces.
        for row in &rows {
            assert!(
                actions.iter().any(|a| key_rows(*a).contains(&row.as_str())),
                "KEYS_HELP row {row:?} names no keymap action"
            );
        }
    }
}
