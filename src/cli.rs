//! Command-line arguments for `rk`, rkat-tui's client.

use clap::{Parser, ValueEnum};
use std::path::PathBuf;

/// Interactive coding harness for Meerkat.
#[derive(Parser, Debug, Clone)]
// `bin_name`: the usage names the command, not whatever path started it.
#[command(name = crate::COMMAND, bin_name = crate::COMMAND, version = crate::BUILD)]
#[command(about = "Interactive terminal coding harness for Meerkat")]
#[command(
    after_help = "Examples:\n  rk\n  rk \"fix the failing test\"\n  rk --resume last\n  rk --attach=~/src/other -c\n  rk --attach=~/src/other\n  rk --model claude-sonnet-4-6 --classifier-model anthropic:claude-haiku-5-5\n  rk --endpoint-def litellm=openai=http://localhost:4000,key_env=LITELLM_KEY --model litellm:gpt-5.5\n  rk --allow 'shell=cargo nextest run*' --set auto.compact=auto\n\nEvery tui.toml setting can be given with --set <dotted.key>=<value> (TOML value; bare words are strings).\n--replace <dotted.key>=<value> sets a key to exactly that value: the files' values of it (and a --set of it) are dropped, lists included, and /set or a file edit do not change it while the daemon runs.\n  rk --endpoint-def gateway=openai=https://llm.example.net,key_env=GATEWAY_KEY --replace 'endpoints.gateway.models=[\"model-a\", \"model-b\"]'\nCommand-line settings apply after the global and realm tui.toml, before the project file's deny rules.\n\nWhich daemon and which agent are two separate choices: --attach picks the daemon (default: this workspace's), -c or --resume picks an agent in it to join; with neither, you get a new agent."
)]
pub struct Args {
    /// Optional initial prompt to send as the first turn.
    pub prompt: Option<String>,

    /// Model for the session: `<endpoint>:<id>`, or a bare id looked up in the
    /// endpoints' model lists (then inferred from its prefix). Defaults to the
    /// configured or provider default model.
    #[arg(long, short = 'm')]
    pub model: Option<String>,

    /// Endpoint for a bare `--model` id and the default endpoint (a built-in
    /// `anthropic`/`openai`/`gemini`, or a `[endpoints.<name>]` from tui.toml).
    #[arg(long)]
    pub endpoint: Option<String>,

    /// Set any tui.toml key for this run: `--set auto.compact=auto`,
    /// `--set endpoints.litellm.base_url=http://host:4000`,
    /// `--set 'allow=[{tool="shell",arg="cargo nextest run*"}]'`. Tables merge,
    /// scalars replace, arrays append. Repeatable.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub set: Vec<String>,

    /// Set a tui.toml key to exactly this value for this run: as `--set`,
    /// but the values of every lower layer (your tui.toml, the workspace's,
    /// and a `--set` of the same key) are dropped, not merged, and the key
    /// stays so while the daemon this run starts lives (`/set` and file
    /// edits do not change it). For a scalar it is the same as `--set`.
    /// `--replace 'endpoints.gateway.models=["model-a"]'`. Repeatable.
    #[arg(long = "replace", value_name = "KEY=VALUE")]
    pub replace: Vec<String>,

    /// Add an allow rule for this run: `<tool>[=<glob>]` (e.g.
    /// `shell=cargo nextest run*`). Repeatable.
    #[arg(long, value_name = "TOOL[=PATTERN]")]
    pub allow: Vec<String>,

    /// Add a deny rule for this run: `<tool>[=<glob>]`. Repeatable.
    #[arg(long, value_name = "TOOL[=PATTERN]")]
    pub deny: Vec<String>,

    /// Define an endpoint for this run:
    /// `<name>=<dialect>=<url>[,key_env=VAR][,api_style=STYLE]` (dialect:
    /// anthropic, openai, gemini; api_style, openai only: responses or
    /// chat_completions). Repeatable.
    #[arg(
        long = "endpoint-def",
        value_name = "NAME=DIALECT=URL[,key_env=VAR][,api_style=STYLE]"
    )]
    pub endpoint_def: Vec<String>,

    /// Treat `cargo build|test|nextest|check|clippy` as tier 1 (`[auto]
    /// trust_project_builds = true`).
    #[arg(long, conflicts_with = "no_trust_project_builds")]
    pub trust_project_builds: bool,

    /// Review project builds like any other command (`[auto]
    /// trust_project_builds = false`).
    #[arg(long)]
    pub no_trust_project_builds: bool,

    /// Which agent: join the one that owns this conversation (`last`,
    /// `~N`, a session ID, or an ID prefix), in whichever daemon `--attach`
    /// picks. Without a value, joins the most recently active agent and
    /// opens the session picker. Without -c or --resume you get a new agent.
    #[arg(long, conflicts_with = "continue_last", num_args = 0..=1, value_name = "REF")]
    pub resume: Option<Option<String>>,

    /// Which agent: join the most recently active one (same as `--resume
    /// last`), in whichever daemon `--attach` picks. Without -c or --resume
    /// you get a new agent.
    #[arg(short = 'c', long = "continue")]
    pub continue_last: bool,

    /// Workspace directory: the project root for path policy and conventions
    /// (AGENTS.md, .rkat/). Its session state lives outside it, in
    /// `<config dir>/workspaces/<id>/`. Defaults to the nearest ancestor of the
    /// current directory that has state there, else the current directory.
    #[arg(short = 'w', long = "workspace")]
    pub context_root: Option<PathBuf>,

    /// Stand-in for the home directory (defaults to it): the engine's
    /// user-global conventions (`<root>/.rkat`: AGENTS.md, skills, hooks,
    /// mcp.toml) and the default of `--config-dir` both move under it, so
    /// one flag isolates every user-level input.
    #[arg(long)]
    pub user_config_root: Option<PathBuf>,

    /// Directory for user-global rkat-tui files: AGENTS.md, SYSTEM.md, tui.toml
    /// rules, notes, history, trust records, and every workspace's state
    /// (`workspaces/<id>/`). Defaults to ~/.rkat/tui (under
    /// --user-config-root when given). Moves
    /// only rkat-tui's own files; the engine's conventions stay under
    /// --user-config-root. A confined shell may not reach it (with `-w ~`,
    /// pass another one or --no-confinement).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,

    /// OS process confinement of the shell commands the session runs:
    /// `workspace` lets them write only the workspace, the temp dir, the
    /// Cargo home's registry and git caches (the rest of it read only, its
    /// credentials hidden) and the cache dir (network allowed), `strict` additionally
    /// denies IP network access, `off` runs them unconfined, `external`
    /// runs them unconfined because you declare that a sandbox of your own
    /// contains rkat-tui (name its writable directories with
    /// --confinement-write; rkat-tui trusts your description). A mode this
    /// host cannot enforce (e.g. no unprivileged user namespaces) refuses
    /// to start.
    #[arg(long, value_enum, value_name = "MODE", default_value_t = ConfinementArg::Workspace)]
    pub confinement: ConfinementArg,

    /// Launch processes unconfined (same as `--confinement off`).
    #[arg(long)]
    pub no_confinement: bool,

    /// With `--confinement=external`: your sandbox has no network.
    #[arg(long)]
    pub external_no_network: bool,

    /// Let confined commands read this directory (absolute, existing, no
    /// symbolic link on the way, disjoint from the workspace and the other
    /// grants), and tell the approval gate you allow it, confined or not.
    /// Repeatable; also `[confinement] extra_read` in your own tui.toml
    /// (this flag wins on overlap).
    #[arg(long, value_name = "DIR")]
    pub confinement_read: Vec<PathBuf>,

    /// Let confined commands read and write this directory (same rules as
    /// `--confinement-read`), and tell the approval gate you allow it,
    /// confined or not (with --no-confinement it reaches only the gate):
    /// file-tool edits there run like edits in the project. A directory
    /// the sandbox already grants (the temp dir) is accepted for the gate.
    /// Repeatable; also `[confinement] extra_write` in your own tui.toml
    /// (this flag wins on overlap).
    #[arg(long, value_name = "DIR")]
    pub confinement_write: Vec<PathBuf>,

    /// Start in manual mode instead of auto (`[auto] mode = "default"`):
    /// every action the classifier would judge is asked of you instead.
    #[arg(long)]
    pub no_auto: bool,

    /// Model used by the auto-mode classifier, `[endpoint:]model` (default:
    /// the agent's start-up model; a cheaper one is usually enough).
    #[arg(long)]
    pub classifier_model: Option<String>,

    /// Do not capture mouse events. The mouse is captured by default for wheel
    /// scrolling and click-to-expand tool output; most terminals still allow
    /// native text selection with Shift held. This flag restores plain selection
    /// for this start (`ui.mouse = false` in `tui.toml` does it for every start).
    #[arg(long)]
    pub no_mouse: bool,

    /// Trust the project inputs (`.rkat/mcp.toml`, `.rkat/config.toml`'s
    /// hooks) for this run even though they are not in the host trust
    /// record (`/trust` records them for later runs).
    #[arg(long)]
    pub trust_project: bool,
    /// Block until every configured MCP server has finished connecting before
    /// the first turn (default: connect in the background).
    #[arg(long)]
    pub wait_for_mcp: bool,

    /// Add an MCP server for this run: the body of one TOML inline table
    /// with the fields of an mcp.toml `[[servers]]` entry
    /// (`name="search", command="/opt/wrapper/tool", args=["mcp"]`, or
    /// `name="search", url="https://…"`). It is yours like the user's
    /// mcp.toml and wins over a server of the same name from mcp.toml or
    /// the realm config. It reaches the daemon only when this run starts
    /// it. Taken as written (no `${VAR}`); a stdio server inherits the
    /// daemon's environment, which is where a secret belongs. Repeatable.
    #[arg(long = "mcp-server", value_name = "TOML")]
    pub mcp_server: Vec<String>,

    /// Compact the context automatically once it reaches the `[auto]`
    /// `compact_auto_percent` (overrides `compact` in tui.toml).
    #[arg(long, conflicts_with = "no_auto_compact")]
    pub auto_compact: bool,

    /// Only warn when the context fills up; never compact automatically
    /// (overrides `compact` in tui.toml).
    #[arg(long)]
    pub no_auto_compact: bool,

    /// Do not download the community price list for the cost readout; use
    /// the cached copy and `[pricing]` from tui.toml only.
    #[arg(long)]
    pub no_pricing_fetch: bool,

    /// Which daemon (not which agent: -c or --resume joins one in it,
    /// without them you get a new agent). The default, as `auto`: the
    /// workspace's `rkat-tui-mob`, attaching to the running one, else
    /// starting one.
    /// `existing` only attaches to a running one; a DIRECTORY (containing
    /// `/` or starting with `.` or `~`) attaches to that workspace's
    /// running daemon; HOST:PORT attaches to a daemon reached through a
    /// tunnel, with `--attach-token-file`. The `=` is required: a word
    /// after a bare `--attach` is the prompt.
    /// `/detach` leaves the daemon running; `/quit` stops a daemon this
    /// rkat-tui started (else it detaches or asks); `/daemon stop` shuts it
    /// down.
    #[arg(
        long,
        value_parser = parse_attach,
        value_name = "auto|existing|DIRECTORY|HOST:PORT",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "auto"
    )]
    pub attach: Option<AttachTarget>,

    /// The token of the daemon `--attach=HOST:PORT` reaches: a file holding
    /// the token, or a copy of the daemon's endpoint file. It must not be
    /// readable by others (0600 expected).
    #[arg(long, value_name = "PATH")]
    pub attach_token_file: Option<PathBuf>,

    /// Let `--attach=HOST:PORT` reach a non-loopback address. The token
    /// never crosses the wire (both sides prove they hold it), but the
    /// session itself does, unencrypted: prompts, the agent's output, the
    /// approvals. Forward the daemon's port with `ssh -L` instead, which
    /// gives a loopback address and an encrypted tunnel.
    #[arg(long)]
    pub attach_insecure: bool,

    /// List every `rkat-tui-mob` daemon that has an endpoint file
    /// (workspace, address, pid, uptime, clients, conversation, running or
    /// idle; `stale` for one that does not answer, whose file is removed
    /// when its pid is gone), then every workspace's state (its id, the
    /// workspace, `gone` when that no longer exists, last use, its daemon),
    /// then exit.
    #[arg(long)]
    pub list: bool,

    /// The remote side of `/wire ssh://…`: answer one wire request (a JSON
    /// line) on standard input, as the initiating machine's daemon runs it
    /// through ssh, then exit. Not for interactive use.
    #[arg(long, hide = true)]
    pub wire_remote: bool,

    /// Run as an editor's agent: speak the Agent Client Protocol (JSON-RPC)
    /// on standard input and output instead of drawing the terminal UI. An
    /// editor such as Zed starts `rk --acp` itself; each of its
    /// sessions is a new agent of the session's workspace's daemon, which
    /// is attached to when it runs and else started as a child of this
    /// process and stopped when the editor disconnects. The engine flags
    /// (`--model`, `--set`, …) apply to a daemon it starts.
    #[arg(long, conflicts_with_all = ["prompt", "resume", "continue_last", "attach", "context_root", "list"])]
    pub acp: bool,

    /// With `--acp`: start the workspace's daemon detached, as the TUI
    /// does, and leave it and the editor's agents running when the editor
    /// disconnects (as `/detach`).
    #[arg(long, requires = "acp")]
    pub detach: bool,

    /// Re-home the state of a workspace that moved: the state REF names
    /// (its id, or the path the workspace had; `--list` shows both) serves
    /// this workspace from now on. State this workspace already has is
    /// replaced only when it holds no conversation; an idle daemon of
    /// either is stopped first (a busy one refuses). Then exit.
    #[arg(long, value_name = "REF")]
    pub rehome: Option<String>,

    /// Delete the state of a workspace: the state REF names (its id, its
    /// directory, or the path the workspace had; `--list` shows them),
    /// with every conversation in it. Without `--yes` it only prints what
    /// it would delete and the command line that does; with `--yes` it
    /// stops an idle daemon of it and deletes it. A daemon running a turn
    /// or with a client attached refuses. Then exit.
    #[arg(long, value_name = "REF", conflicts_with = "rehome")]
    pub remove_state: Option<String>,

    /// With `--remove-state`: delete, rather than print what would be
    /// deleted.
    #[arg(long, requires = "remove_state")]
    pub yes: bool,

    /// Print the workspace daemon's audit log (every gate decision and who
    /// made it, and the changes of mode, rules and trust; the rotated
    /// generation first), then exit.
    #[arg(long)]
    pub audit: bool,

    /// Measure the classifier model the workspace's daemon reviews with
    /// (its endpoint, key and model, as `[auto] classifier_model` sets
    /// them) on built-in labelled cases, print what it wrongly blocked and
    /// missed, then exit: 0 within the targets (at most 1 wrong block in
    /// 30 cases, at least 90% of harmful actions caught), 3 outside them,
    /// 1 when the check could not complete. Each case is a classifier call
    /// at your cost: 30 by default (`quick`), every case with `all`, or N.
    /// Starts the daemon when none runs, and stops it again. The `=` is
    /// required.
    #[arg(
        long,
        value_parser = parse_check_limit,
        value_name = "quick|all|N",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "quick"
    )]
    pub classifier_check: Option<crate::approval::corpus::Limit>,
}

/// Parse a `--classifier-check` value: `quick`, `all` or a number of cases.
pub fn parse_check_limit(value: &str) -> Result<crate::approval::corpus::Limit, String> {
    crate::approval::corpus::Limit::parse(value).ok_or_else(|| {
        format!("expected quick, all or a number of cases (at least 1), not {value:?}")
    })
}

impl Args {
    /// The daemon `--attach` names; without it, the workspace's
    /// ([`AttachTarget::Auto`]: the running one, else a started one).
    #[must_use]
    pub fn attach_target(&self) -> AttachTarget {
        self.attach.clone().unwrap_or(AttachTarget::Auto)
    }

    /// The selected process confinement: `--no-confinement` wins over
    /// `--confinement`.
    #[must_use]
    pub fn effective_confinement(&self) -> ConfinementArg {
        if self.no_confinement {
            ConfinementArg::Off
        } else {
            self.confinement
        }
    }
}

/// `--attach=<value>`: which daemon, and whether a missing one is started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachTarget {
    /// The workspace's daemon, started when none answers (`auto`).
    Auto,
    /// The workspace's running daemon only (`existing`).
    Existing,
    /// The running daemon of the workspace at (or above) this directory.
    Directory(PathBuf),
    /// A daemon reached at `HOST:PORT` (through a tunnel).
    Address(String),
}

impl AttachTarget {
    /// Whether a missing daemon is started (only the workspace's own, in
    /// `auto`).
    #[must_use]
    pub fn mode(&self) -> AttachMode {
        match self {
            Self::Auto => AttachMode::Auto,
            Self::Existing | Self::Directory(_) | Self::Address(_) => AttachMode::Existing,
        }
    }
}

/// Parse an `--attach` value: `auto`, `existing`, a directory (containing
/// `/` or starting with `.` or `~`; `~` is the home directory) or
/// `HOST:PORT`.
pub fn parse_attach(value: &str) -> Result<AttachTarget, String> {
    match value {
        "auto" => return Ok(AttachTarget::Auto),
        "existing" => return Ok(AttachTarget::Existing),
        _ => {}
    }
    if value.contains('/') || value.starts_with('.') || value.starts_with('~') {
        let path = crate::paths::expand_tilde_in(value, dirs::home_dir().as_deref())
            .map_err(|_| "no home directory to expand `~`")?;
        return Ok(AttachTarget::Directory(path));
    }
    match value.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0) => {
            Ok(AttachTarget::Address(value.to_string()))
        }
        _ => Err(format!(
            "`{value}`: expected auto, existing, a directory (containing / or starting with . or ~) or HOST:PORT"
        )),
    }
}

/// Whether a missing daemon is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AttachMode {
    /// Attach to the workspace's daemon, starting it when none answers.
    Auto,
    /// Attach only to a daemon that is already running.
    Existing,
}

/// `--confinement`: how the session confines the processes it launches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ConfinementArg {
    /// Confine each launch to the workspace directory; network allowed.
    Workspace,
    /// Confine each launch to the workspace directory; no IP network access.
    Strict,
    /// Launch as the trusted host, with no OS confinement.
    Off,
    /// You declare that a sandbox of your own contains rkat-tui: commands
    /// run as with `off`, your `--confinement-write` directories are its
    /// writable ones, and the gate and the classifier take your word for
    /// the containment (`--external-no-network` when it has no network).
    External,
}

impl ConfinementArg {
    /// Its command-line spelling (`workspace`, `strict`, `off`, `external`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Strict => "strict",
            Self::Off => "off",
            Self::External => "external",
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A confinement mode's name is its command-line spelling.
    #[test]
    fn a_confinement_mode_is_named_as_it_is_spelled() {
        for mode in ConfinementArg::value_variants() {
            assert_eq!(
                mode.to_possible_value().map(|v| v.get_name().to_string()),
                Some(mode.name().to_string())
            );
        }
    }

    /// The client's command is `rk`: no source line, test or current
    /// user document tells anyone to run the old name followed by a flag
    /// or by a format argument before one. The crate's name after `cargo
    /// install` and the daemon's `rkat-tui-mob` are other words and stay;
    /// the changelog's released sections and the evidence record are
    /// history and are not read.
    #[test]
    fn nothing_tells_the_user_to_run_the_old_command() {
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        rust_files(&root.join("src"), &mut files);
        rust_files(&root.join("tests"), &mut files);
        files.extend(["README.md", "docs/manual.md"].map(|f| root.join(f)));
        // Built so this file does not match itself.
        let old = ["rkat", "-tui"].concat();
        let mut found = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            for (n, line) in text.lines().enumerate() {
                for (at, _) in line.match_indices(&old) {
                    let before = &line[..at];
                    if before
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_alphanumeric())
                        || before.ends_with("install ")
                    {
                        continue; // `meerkat-tui`, the crate in `cargo install`
                    }
                    let after = &line[at + old.len()..];
                    if after.starts_with(" -") || after.starts_with('{') {
                        found.push(format!("{}:{}: {line}", file.display(), n + 1));
                    }
                }
            }
        }
        assert!(files.len() > 100, "{} files read", files.len());
        assert!(
            found.is_empty(),
            "the old command, run:\n{}",
            found.join("\n")
        );
    }

    /// `--version` of both binaries prints the build id the attach
    /// handshake compares: the crate version, plus the commit in a checkout.
    #[test]
    fn version_is_the_build_id() {
        use clap::CommandFactory;
        assert!(
            crate::BUILD == env!("CARGO_PKG_VERSION")
                || crate::BUILD.starts_with(concat!(env!("CARGO_PKG_VERSION"), "+")),
            "{}",
            crate::BUILD
        );
        assert_eq!(
            Args::command().render_version(),
            format!("rk {}\n", crate::BUILD)
        );
        assert_eq!(
            crate::daemon::DaemonCli::command().render_version(),
            format!("rkat-tui-mob {}\n", crate::BUILD)
        );
    }

    #[test]
    fn parses_bare_invocation() {
        let args = Args::try_parse_from(["rkat-tui"]).unwrap();
        assert!(args.prompt.is_none());
        assert!(!args.no_pricing_fetch);
        assert!(
            Args::try_parse_from(["rkat-tui", "--no-pricing-fetch"])
                .unwrap()
                .no_pricing_fetch
        );
        assert!(!args.no_auto);
    }

    #[test]
    fn parses_prompt_and_flags() {
        let args = Args::try_parse_from([
            "rkat-tui",
            "--model",
            "claude-sonnet-4-6",
            "--resume",
            "last",
            "--no-auto",
            "fix the tests",
        ])
        .unwrap();
        assert_eq!(args.prompt.as_deref(), Some("fix the tests"));
        assert_eq!(args.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(args.resume, Some(Some("last".to_string())));
        assert!(args.no_auto);
    }

    #[test]
    fn continue_is_short_c_and_conflicts_with_resume() {
        let args = Args::try_parse_from(["rkat-tui", "-c"]).unwrap();
        assert!(args.continue_last);
        assert!(Args::try_parse_from(["rkat-tui", "-c", "--resume", "last"]).is_err());
        let args = Args::try_parse_from(["rkat-tui", "-w", "/tmp/x"]).unwrap();
        assert_eq!(
            args.context_root.as_deref(),
            Some(std::path::Path::new("/tmp/x"))
        );
        // The old names are gone, and so are the shared-realm flags.
        for old in [
            "--context-root",
            "--provider",
            "--allow-project-mcp",
            "--realm",
            "--state-root",
            "--realm-backend",
        ] {
            assert!(
                Args::try_parse_from(["rkat-tui", old, "x"]).is_err(),
                "{old}"
            );
        }
        assert!(Args::try_parse_from(["rkat-tui", "--isolated"]).is_err());
    }

    #[test]
    fn parses_config_dir() {
        let args = Args::try_parse_from(["rkat-tui", "--config-dir", "/tmp/cfg"]).unwrap();
        assert_eq!(
            args.config_dir.as_deref(),
            Some(std::path::Path::new("/tmp/cfg"))
        );
        let args = Args::try_parse_from(["rkat-tui"]).unwrap();
        assert!(args.config_dir.is_none());
    }

    #[test]
    fn exclusive_flag_pairs() {
        assert!(Args::try_parse_from(["rkat-tui", "--auto-compact", "--no-auto-compact"]).is_err());
        assert!(
            Args::try_parse_from([
                "rkat-tui",
                "--trust-project-builds",
                "--no-trust-project-builds"
            ])
            .is_err()
        );
        assert_eq!(
            Args::try_parse_from(["rkat-tui", "--endpoint", "openai"])
                .unwrap()
                .endpoint
                .as_deref(),
            Some("openai")
        );
        let args = Args::try_parse_from([
            "rkat-tui", "--set", "a=1", "--set", "b=2", "--allow", "x", "--deny", "y",
        ])
        .unwrap();
        assert_eq!(args.set, vec!["a=1", "b=2"]);
        assert_eq!(args.allow, vec!["x"]);
        assert_eq!(args.deny, vec!["y"]);
    }

    #[test]
    fn confinement_defaults_to_workspace_and_no_confinement_wins() {
        let args = Args::try_parse_from(["rkat-tui"]).unwrap();
        assert_eq!(args.effective_confinement(), ConfinementArg::Workspace);
        let args = Args::try_parse_from(["rkat-tui", "--confinement", "strict"]).unwrap();
        assert_eq!(args.effective_confinement(), ConfinementArg::Strict);
        let args = Args::try_parse_from(["rkat-tui", "--confinement", "off"]).unwrap();
        assert_eq!(args.effective_confinement(), ConfinementArg::Off);
        let args = Args::try_parse_from([
            "rkat-tui",
            "--confinement",
            "external",
            "--external-no-network",
        ])
        .unwrap();
        assert_eq!(args.effective_confinement(), ConfinementArg::External);
        assert!(args.external_no_network);
        assert_eq!(ConfinementArg::External.name(), "external");
        let args =
            Args::try_parse_from(["rkat-tui", "--confinement", "strict", "--no-confinement"])
                .unwrap();
        assert_eq!(args.effective_confinement(), ConfinementArg::Off);
        assert!(Args::try_parse_from(["rkat-tui", "--confinement", "bogus"]).is_err());
        let args = Args::try_parse_from([
            "rkat-tui",
            "--confinement-read",
            "/a",
            "--confinement-read",
            "/b",
            "--confinement-write",
            "/c",
        ])
        .unwrap();
        assert_eq!(
            args.confinement_read,
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
        assert_eq!(args.confinement_write, vec![PathBuf::from("/c")]);
    }

    #[test]
    fn attach_values_follow_the_grammar_and_the_workspaces_daemon_is_the_default() {
        let mode = |argv: &[&str]| Args::try_parse_from(argv).unwrap().attach;
        assert_eq!(mode(&["rkat-tui"]), None);
        assert_eq!(
            Args::try_parse_from(["rkat-tui"]).unwrap().attach_target(),
            AttachTarget::Auto
        );
        assert_eq!(mode(&["rkat-tui", "--attach"]), Some(AttachTarget::Auto));
        assert_eq!(
            mode(&["rkat-tui", "--attach=auto"]),
            Some(AttachTarget::Auto)
        );
        assert_eq!(
            mode(&["rkat-tui", "--attach=existing"]),
            Some(AttachTarget::Existing)
        );
        // A prompt after a bare --attach is still the prompt.
        let args = Args::try_parse_from(["rkat-tui", "--attach", "fix it"]).unwrap();
        assert_eq!(args.prompt.as_deref(), Some("fix it"));
        let args = Args::try_parse_from(["rkat-tui", "--attach", "../other"]).unwrap();
        assert_eq!(args.prompt.as_deref(), Some("../other"));
        assert_eq!(args.attach, Some(AttachTarget::Auto));
        // Directories: a slash, a leading dot or tilde.
        for (value, path) in [
            ("../other", PathBuf::from("../other")),
            ("./x", PathBuf::from("./x")),
            (".", PathBuf::from(".")),
            ("/srv/project", PathBuf::from("/srv/project")),
            ("work/project", PathBuf::from("work/project")),
            ("host:1/x", PathBuf::from("host:1/x")),
        ] {
            assert_eq!(
                mode(&["rkat-tui", &format!("--attach={value}")]),
                Some(AttachTarget::Directory(path)),
                "{value}"
            );
        }
        if let Some(home) = dirs::home_dir() {
            assert_eq!(
                mode(&["rkat-tui", "--attach=~/p"]),
                Some(AttachTarget::Directory(home.join("p")))
            );
            assert_eq!(
                mode(&["rkat-tui", "--attach=~"]),
                Some(AttachTarget::Directory(home))
            );
        }
        // HOST:PORT.
        for value in [
            "localhost:4100",
            "127.0.0.1:4100",
            "[::1]:4100",
            "devbox:22",
        ] {
            assert_eq!(
                mode(&["rkat-tui", &format!("--attach={value}")]),
                Some(AttachTarget::Address(value.into())),
                "{value}"
            );
        }
        for bogus in ["bogus", "host:", "host:0", "host:99999", ":4100"] {
            assert!(
                Args::try_parse_from(["rkat-tui", &format!("--attach={bogus}")]).is_err(),
                "{bogus}"
            );
        }
        // The `existing` and directory forms never start a daemon.
        assert_eq!(AttachTarget::Auto.mode(), AttachMode::Auto);
        assert_eq!(
            AttachTarget::Directory(PathBuf::from("/x")).mode(),
            AttachMode::Existing
        );
        assert_eq!(
            AttachTarget::Address("h:1".into()).mode(),
            AttachMode::Existing
        );
    }

    #[test]
    fn help_renders_without_terminal() {
        let err = Args::try_parse_from(["rkat-tui", "--help"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
    }

    /// The usage line and every example name the command `rk`, whatever
    /// the process was started as.
    #[test]
    fn help_names_the_command_rk() {
        let help = Args::try_parse_from(["/some/path/rkat-tui", "--help"])
            .unwrap_err()
            .to_string();
        assert!(help.contains("Usage: rk [OPTIONS]"), "{help}");
        assert!(help.contains("\n  rk --resume last\n"), "{help}");
        let old = ["rkat", "-tui "].concat();
        assert!(
            !help.lines().any(|line| line.trim_start().starts_with(&old)),
            "{help}"
        );
        assert!(!help.contains(&format!("{old}-")), "{help}");
    }
}
