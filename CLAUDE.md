# CLAUDE.md

Guidance for agents working in this repository.

## What this is

`rkat-tui` is an interactive terminal coding harness (a ratatui app) built on
the Meerkat agent engine. It is a standalone crate, not part of the Meerkat
monorepo: plain `cargo` is correct here, and none of the monorepo's wrappers,
lanes or environment variables apply. The engine is pulled in as the
crates.io release of Meerkat (`lukacf/meerkat`), one version for every
`meerkat-*` crate in `Cargo.toml`; see "Engine dependency" below.

Product direction: a focused coding application with Claude Code's keys and
feel, hosted on Meerkat's runtime-backed session path. Everything the engine
owns (session lifecycle, persistence, tool dispatch, mobs, confinement) is
used through its public API; the application owns the UI, the approval
policy, the classifier, prompts, tool selection and consent presentation. There are two binaries: `rkat-tui-mob`, the per-workspace daemon that hosts
the agent as a mob member and serves the engine's JSON-RPC over loopback
TCP (the proxy forwards only the engine methods the client uses,
`daemon::protocol::engine::SERVED`), and `rk` (the crate's client binary; `rkat-tui` up to 0.1.15), the interactive TUI,
which is only its client and starts it on demand (`docs/mob-split.md`).
There is no in-process host: the in-process runner and `--no-attach` were
removed on 2026-11-10.

## Build and test

The gate, which CI runs verbatim on Rust 1.97.0:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --lib --bins -- -D warnings
cargo nextest run --all-features --no-fail-fast
RUSTDOCFLAGS="-D warnings -A rustdoc::private_intra_doc_links" cargo doc --no-deps --all-features --document-private-items
```

Every step must exit 0 before a commit. Never commit on red, never loosen a
lint or delete a test to get there. The one exception: a commit that changes
only Markdown files outside `src/` and `tests/` (`README.md`, `CHANGELOG.md`,
`CLAUDE.md`, `docs/*.md`) skips the local gate, since no step reads them;
it still waits for its hosted CI run to end green. Anything else (code,
`Cargo.toml`, `Cargo.lock`, `deny.toml`, `.cargo/`, CI config, test
fixtures, a Markdown file a test or `include_str!` reads) runs the full gate. While iterating, scope the run
(`--lib`, `--test it -E 'test(/^<module>::/)'` for one file of
`tests/it/`, `-E 'test(<substring>)'`), then run the full gate
once. The first clippy run must always be `--all-targets --all-features`; the
second builds the library and binaries without `test-support`, so an
item nothing but the tests use is reported as dead. Put such items under
`#[cfg(any(test, feature = "test-support"))]` rather than making them
public. `cargo fmt --all` fixes formatting. `docs/testing.md` is the full protocol: where each kind
of test lives, the flaky-test history, running from inside the harness.

`.cargo/config.toml` sets the test-thread stack and the SQLite build flags
the engine needs; do not override `RUST_MIN_STACK` or `LIBSQLITE3_FLAGS`.

## Lints

The workspace lints are Meerkat's, copied verbatim: `pedantic`, `cargo` and
`all` at warn, `-D warnings` in the gate, and hard denies on `unwrap_used`,
`expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro`,
`redundant_clone`, `implicit_clone`; `unsafe_code` is denied (the one exception:
the two `unsafe` calls of SQLite's start-up switch in `src/main.rs` and
`src/bin/rkat-tui-mob.rs`, each with its SAFETY comment). Library code
propagates errors with typed enums (`thiserror`) and `?`; a test module
opens with `#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`
when it needs them. The agent's shell is launched only through the engine's
confinement; the only direct `std::process::Command` launches in library
code are the user's own editor (`src/ui/editor.rs`), the user's `!`
shell (`src/user_shell.rs`), the client's start-on-demand of the
`rkat-tui-mob` daemon (`src/client/launch.rs`, through `setsid` when on
`PATH`, else in its own process group; or, for `rk --acp` without
`--detach`, as an ordinary child in the same process group, stopped when
the editor disconnects; output to the realm's log; where a systemd user
manager is reachable, behind `systemd-run --user --scope` with the
`[limits]` properties, which runs it in place, `src/client/scope.rs`), and
the daemon's `ssh` for `/wire ssh://…` (`src/daemon/remote_wire.rs`
`Ssh::spawn`: an argv, never a shell, the host validated and after `--`,
`BatchMode=yes`; only a client's `rkat/wire_ssh` and a stored wire start
it, nothing the agent can call), and they stay the only ones.

## Layout

| Path | Owns |
|---|---|
| `src/main.rs`, `src/cli.rs` | Entry point and `clap` arguments of `rk` (`rkat_tui::COMMAND`) |
| `src/bootstrap/` | The agents' personas (`persona.rs`); where the workspace's realm lives (`realm_home.rs`: manifests, lookup, re-home, the exposure check, the last use the daemon records once it serves, `record_use`, whose moment the instructions' record keeps so another daemon's use of the realm is noticed, `last_use_of`), the start-up model's endpoint list, read after the daemon serves when the realm holds its alias (`LaterListing`), else within `models::START_LIST_BOUND`, the workspace's `tui.toml` layers and realm config (`read_layers`), what the daemon composes over (`assemble`: endpoints, model, the confinement plan `confinement.rs`, with the user's home files it may grant read-only (`HomePaths`: `~/.ssh` under `sandbox.ssh_keys`, `~/.gitconfig` and git's XDG directory under `sandbox.git_config`; `grant_home`, the shell's `GIT_SSH_COMMAND` and signing-off variables `home_environment`, and the agents' line on them `HomeGrants::instruction`), the approval engine, persistence, factory), project trust (`project_trust.rs`), the host trust record (`trust.rs`), the user's skill directories (`<config dir>/skills/`, then `skills.directories`) as skill sources, each read through a converted copy under `<realm>/skills-mirror/` that takes Claude-format skills (`skills/mirror.rs`), the first holder of a name winning over later ones and the project's, the directories the agent may read (`skills.rs` `reach`, granted read-only by `confinement.rs` `ExtraGrants::skills`), the project's `.claude/skills` under `skills.claude_project` (read only while trusted as it is, `project_trust.rs`), the skills a slash call can name (`SkillCatalog::callable`), a skill called as `/name args`: its message and typed form (`skills/call.rs`), and their `/context` report (`skills.rs`), the instruction files, the user's `instructions.files` among them (`instructions.rs`), the MCP servers of the files, the realm config and `--mcp-server` (`mcp.rs`), the MCP servers of other tools' JSON files: `mcp.files`, the shared `mcp/*.json` and, while trusted under `mcp.project_files`, the project's `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json`, with their variables expanded and never an LLM key in a remote field (`mcp_import.rs`), the config directory other tools share, `$XDG_CONFIG_HOME`, whose `mcp/` and `agents/skills/` are read by default (`dirs.rs` `GlobalDirs::shared`), the credential store and its exposure check (`mod.rs` `credential_store`, `check_credentials_private`) |
| `src/config/` | `tui.toml`: every scalar setting declared once (`registry.rs`: key, kind, default, the project rule, when a change applies, flags and commands; the layering, `--set` and the manual's table read it), the schema (`file.rs`), the layering of global, realm, command-line and project files (`layers.rs`), the rules, statements and directories the user's own layers give, at start and on every change of their files (`lasting.rs`), the one writer of the user's and the realm's file (`write.rs`, `SettingsFile`: one key in place, a directory lock) and the pair of them (`persist.rs`, `SettingsFiles`), the settings the UI renders and the daemon applies (`settings.rs`: compaction, the checklist view, helper headers, the theme's name and what the terminal's environment says of colour, `ThemeName`, `ThemeEnv`), which models helpers run on (`helper_models.rs`: `helpers.model`, the allow or deny list, the refusals), the limits on the daemon and the agents' commands, `[limits]`: their values, `off`, the file section, user-only (`limits.rs`) |
| `src/approval/` | The approval engine: the decision path, what should happen then the Stop, attendance and the broker each in one place, and the escalation's phases (`engine.rs`), the user's permission changes and the lasting permissions held from the files, each change one with its file's write (`engine/permissions.rs`), policy tiers and whether the agents have background shell jobs (`policy.rs`, `BackgroundJobs`), rules and their patterns (`rules.rs`), classifier and its prompts (`classifier.rs`, `prompts.rs`), its transcript as stored and restored (`transcript.rs` `StoredTranscript`), plan mode's rule on the review (`prompts::PLAN_RULE`, the route and verdicts in `engine.rs` `plan_route`/`plan_review`, its numbers in `stats.rs`), the review of a run at its checkpoint (`checkpoint.rs`), the classifier slot: its model, the checks, the probe, `/auto model` (`reviewer.rs`), the dispatch admission the daemon installs (`admission.rs`), permission modes (`mode.rs`), attendance and a session's runs (`attendance.rs`), escalation, the desk (`desk.rs`), the grants an approval in `/permissions` makes and the directories they join (`grants.rs`), the calls its Blocked section lists and the approvals once (`blocks.rs`), build trust after a dependency change (`builds.rs`), the kinds of action the user allows (`statements.rs`), the project's git hosts and the hosts the user trusts (`hosts.rs`), the agents' scratch directories (`scratch.rs`), the review numbers (`stats.rs`), the audit lines and the events' outlet (`audit.rs`), the permission corpus and its one evaluation (`corpus.rs`, cases in `corpus/*.toml`) |
| `src/daemon/`, `src/bin/rkat-tui-mob.rs` | The `rkat-tui-mob` daemon: composition over `bootstrap::assemble` with the agents' host, and the figures taken of the start-up model's window that a model list read after the start moves, `WindowFigures` (`engine.rs`), the handles the agents and the local methods share (`core.rs`), the read-ahead of its own binary at start (`read_ahead`, from `main`), its out-of-memory score and its scope's limits in effect, at start (`limits.rs`), the kernel's memory kills noticed: the kill counter (the scope's `memory.events`, else `/proc/vmstat`), the clients' warning and the note to agents and helpers with a run open (`oom.rs`), the note behind a typed message that waited on the agent's tool calls, recalled with it (`waited.rs`), the workspace's mob and the agents' profile (`mob.rs`), the TCP serve loop and the proxy with its method allow-list (`serve.rs`), the `rkat/attach` token handshake (`handshake.rs`), the `rkat/*` local methods (`local/`: the dispatch table and the observer of forwarded requests in `mod.rs`, conversations and leaving `lifecycle.rs`, recall and input fates `inputs.rs`, the user's interrupt bound to its run `interrupt.rs`, `/btw`'s side question and its cancel `btw.rs`, the user's message to a helper from its view, `rkat/helper_send` `direct.rs`, the model, the classifier's model and the permission mode `model.rs`, wires `wires.rs`, `rkat/report`, `rkat/skills`, `rkat/endpoints` (the daemon's endpoints, which the client's model picker and completion follow) and the other reads `report.rs`), the wire types and codes (`protocol.rs`), the user messages the daemon or a client composes and how a stored one reads back (`composed.rs`), the user's words to a helper by the engine's typed route (host human input, requester `user@rkat-tui`, the engine's sender label: `agents/notes.rs` `send_user_input`), or by text under `[the user, directly]` into a run something else started (`local/direct.rs` `deliver_direct`), a helper's first task under the daemon's header naming its caller (`composed::caller_task`), the gate's desk and tool catalogs (`approvals.rs`), consent as durable decisions pushed to clients (`decisions.rs`), this build's instructions on a stored conversation, written into a dormant member's session as it is stored, and the realm's record of the conversations found current, `tui_instructions.json` (`daemon/instructions.rs`), the members' tool policy (`policy.rs`), every setting's layers now and the one path a change takes (`settings.rs`, the hooks and the sync of a changed file in `local/settings.rs`, following the files in `settings_watch.rs`), the smart auto-compaction's prepare instruction and `compact_ready` (`prepare.rs`), `/btw`'s side call: its prompt, record budget and model call (`btw.rs`), the checkpoints of long runs at the engine's turn limit (`checkpoint.rs`: streaks, lines, the one under way; its steps for an agent and a helper in `agents/checkpoint.rs`), `assign`'s helpers, seated beside their caller, fresh or forked through the engine's own `fork_off`, single-use or kept (`assign.rs`), the tools an agent's requests leave out until it searches for them (`deferral/`: what stays when the engine's deferral ships and the members' mob tool surfaces a fork goes through, `ForkRoutes`, in `mod.rs`, the search and reveal state that goes then in `reveal.rs`), the live agents and their seating (`agents/`: the table and its seating rules in `mod.rs`, the names `names.rs`, what the agents are told of each other and how every note reaches an agent `notes.rs`, what the daemon last sent each agent `sent.rs`, runs no client started `triggers.rs`, the notes of the user's direct exchanges with helpers, held for an idle agent until the user's next message `direct.rs`), when an agent is idle (`activity.rs`, pushed as `rkat/idle`), the checklist's tasks (`tasks.rs`), every model call's usage by conversation (`usage.rs`), the agents' schedules (`schedules.rs`) and file watches (`watches.rs`), conversations, and each one's classifier transcript stored with the user's words in `tui_user_words/<session>.json` (version 2) and restored at a seat without reading the session (`conversations.rs`, the engine's `TranscriptStore`, held weakly as `WeakTranscriptStore`), the agents' input gate: every input of ours to an agent passes it for the time of its admission, and a reseat shuts it for its decision (no run open, no input held in the runtime) and its retire and spawn, so no input is lost to a reseat (`seat_gate.rs`), clients, owner and detach state (`lifecycle.rs`), the realm's last use recorded once serving and on every client's attach (`local/mod.rs` `Local::record_use`), the endpoint file (`endpoint.rs`), a full or failing disk under the realm (`storage.rs`: the plain words, the reload of a member the engine left needing one, the low-space warning), a compaction the runtime refused because the agent's session had no runtime placement (`RuntimeBindingAbsent`): the agent seated again on its conversation once idle, once per agent, and what its clients are told (`placement.rs`, pushed as `rkat/compaction_refused`), the agents' Unix sockets and wires to agents of other workspaces (`wires.rs`), wires to agents on other machines over ssh: the line protocol, the ssh argv and launch, the held links (`remote_wire.rs`), the engine's compaction summary call: recognised, measured for the watchers, sent on Anthropic without a cache write (`compaction_call.rs`), the agents' background shell jobs ended with their conversation (a switch, the agent leaving) and awaited in the daemon's stop, through the job store (`shell_jobs.rs`), the engine's tool definitions as we send them: our descriptions, phrase edits, field docs, optional fields dropped, applied in the client decorator and `/context`, each pinned to the engine's text (`tool_texts.rs`), a model reply the engine reads as empty: the engine's rule mirrored, the facts as counts, one warning in the log, pushed as `rkat/empty_reply` under the turn's assistant message id, which the client's error line reads in `ui/failures.rs` (`empty_reply.rs`), the MCP servers' OAuth logins: the realm-less login service the agents' resolver shares, the adapters it retries and applies after a login or logout, `/mcp`'s rows, the needs-login notices and the marking of an imported server by `/mcp login` (`mcp.oauth_servers`, `McpMarks`) (`mcp_auth.rs`), the side pane's file previews: the reader, `rkat/preview`'s outcomes and the agents' `show_file` host with its acks and switch (`preview.rs`; the methods in `local/preview.rs`), when a login is needed, as episodes told once each (`mcp_auth/episodes.rs`), the wrapper of every MCP adapter that notes a call refused for want of authorization and tells the agent to have the user run `/mcp login` (`mcp_auth/guard.rs`) |
| `src/client/` | The TUI as the daemon's client: `--list` (`list.rs`), the runs a turn saw and when it is over, the one rule the runner and `--acp` end a turn by (`runs.rs`: the noted run, runs without an id, the idle notice's `last_run`), the runner (`runner/`: the loop and its reports in `mod.rs`, the connection's lifecycle as one state `conn.rs`, the connection `link.rs`, the turn `turn.rs` with its state and transitions in `turn/state.rs` (its end: `client::runs` plus unanswered interrupts), conversation, agent and workspace switches `switch.rs`, leaving `depart.rs`, the daemon commands `commands.rs`, `/btw` `btw.rs`), the connection (`transport.rs`), the daemon's notifications decoded once (`push.rs`), start-on-demand (`launch.rs`: `start`, `wait`), the capped systemd scope the daemon starts in: the host's facts, the decision, `systemd-run`'s properties and the fallback warning (`scope.rs`), `--attach` targets (`address.rs`), the member's methods (`remote.rs`), catch-up and de-duplication (`catchup.rs`), the approval dialogs over `approval/*` (`approvals.rs`), the helpers' follower view from mob-wide streams (`helpers.rs`), `/new`, `/resume` and the view-only sessions (`sessions.rs`), `/wire` across workspaces and its picker's removal of a wire (`wires.rs`; the remote side of `/wire ssh://…`, `rk --wire-remote`, in `wire_remote.rs`; the runner's side in `runner/wires.rs`), `/auto check` and `--classifier-check` (`check.rs`), `/mcp login`'s loopback redirect, its one-shot callback listener and the pasted address's check (`mcp_login.rs`; the runner's side in `runner/mcp.rs`) |
| `src/acp/` | `rk --acp`, the Agent Client Protocol (v1) on standard input and output for an editor such as Zed, one more client of the daemon (`mod.rs`: the handlers, the shared state, the signals and the leave at the end): the line transport on a stdin thread of its own, each line bounded, nothing but frames on stdout (`wire.rs`), the JSON-RPC loop over it (`rpc.rs`), the protocol's messages we answer or send, written here because the official SDK turns on serde_json's `preserve_order` for the whole binary (`schema.rs`), the daemon found, or started as this process's child (detached with `--detach`), a new agent per session, and the leave as `/quit` or `/detach` (`daemon.rs`), one session's task: the prompt's turn, the streamed updates, the gate's questions as `session/request_permission` tied to their call, cancel as `rkat/interrupt` (`session.rs`), the engine's events as `session/update`s (`translate.rs`), a prompt's answer over the shared runs (`client::runs`): its stop reason, the grace after an idle notice whose run end was not seen, and the runs an answered turn left open (`turn.rs`), the dialog's options and answers (`permission.rs`), a prompt's content as the text a TUI message with `@` mentions carries (`prompt.rs`), the session lifecycle: a session id is its conversation's, new, load (its history replayed), resume and list, attached as `--resume` attaches, the id kept when its agent moves on (`sessions.rs`), a stored conversation's messages as updates (`replay.rs`), a file tool's change as diffs (`diff.rs`), the modes, the model option, the plan and the usage from rkat-tui's own enums and the daemon's lists (`options.rs`), the slash commands: the command table's editor commands and the skills a user may call (`commands.rs`) |
| `src/workbench/` | What the client does on its own side of the agent: the `!` shell, `/remember` and `/memory`, `/export`, `/context`, prices and the cost record, model lists and picker, unsent messages, the app it starts and the terminal session (`app.rs`); `AgentContext` reaches the agent over the connection |
| `src/ui/` | Elm-style UI: `App::update(Msg) -> Vec<Effect>` (`mod.rs`), the turn, the delivery of typed messages and compaction as small states (`turn_state.rs`), split by concern (`turns.rs`, commands held for a turn's end `deferred.rs`, `keys.rs`, peer messages `peer.rs`, `mouse.rs`, `dispatch.rs`, `delivery.rs`, `escalations.rs`, `helpers.rs`, `shell.rs`, the `/btw` side question `btw.rs`, plan mode's "Plan ready" question above the input and the side pane's Plan tab `plan.rs`, a skill call's look-up and what waits for it `skills.rs` (the message is `bootstrap::skills::call`)), rendering (`render.rs`), code blocks drawn from the conversation's left column and each Markdown row's kind (`markdown.rs`), a drag copy that leaves an answer's margin out and joins wrapped rows (`selection.rs` `RowText`), the colour themes: every colour as a role in one table, `/theme` and `ui.theme` (`theme.rs`), the side pane right of the conversation (`sidebar.rs`: `[ui] sidebar`, `/sidebar`, Alt+S/Alt+O, its focus, keys, divider drag and wheel, the Helper tab's list of the panel's helpers (the panel hides while the pane shows) and where a helper's full view opens; its tabs, each a `PaneTab` and a draw function, in `sidebar/draw.rs`), the side pane's file tabs and Files tab (`sidebar/files.rs`, drawn in `sidebar/draw/files.rs`), a previewed file's syntax highlighting onto the theme's `syn_*` roles, off the UI thread (`highlight.rs`), the side pane's images (`images.rs`: the terminal's graphics asked once at start by our own bounded query, written before mouse capture and read one byte at a time to a sentinel under a 1 s deadline; half-blocks in tmux, WezTerm and Konsole; the decode and fit off the UI thread, one in flight a tab, sent again on a new screen epoch after the alternate screen was left), a helper's full view in place of the transcript, with an input of its own that writes to the helper (`helpers.rs` `HelperInputs`, `helper_view_key`, `helper_input_key`; drawn by `render.rs` `helper_input_lines`), the input editor, the command table (`commands.rs`), whose `editor` marker says what `rk --acp` offers, completion, a command's arguments included (`complete.rs`: `/theme`, `/model`, `/auto model`), the modals' state and keys (`modal.rs`) and their drawing (`modal/draw.rs`), the list pickers of `/schedules` and the like (`picker.rs`), the `/mcp login` dialog (`modal/mcp_login.rs`; its URL as OSC 8 links in `modal/draw.rs`), comments on selected text (Alt+C after a drag copy, `/comments`): the held selection, the list, the dialog and the one composition into the next message (`comments.rs`, `compose`), the checklist; `ui/tests/` holds its unit tests split the same way |
| `src/ui/transcript/` | The transcript model: blocks, the event-to-block mapping, helper folds and what it knows of its helpers (`helpers.rs`), the laid-out line counts (`layout.rs`), notices (`notices.rs`), a stored conversation as blocks, a compaction's summary row read for its text alone (`restore.rs`, `summary_row_text`), a tool call as one plain line (`tool_line.rs`), a detached job's outcome, a fork's or a background shell job's (`outcome.rs`), runs of helper messages or of one tool's calls drawn as one folded line (`runs.rs`) |
| `src/tools/` | The file tools the agent gets (the shell is the engine's), their search budget and cancellation (`scan.rs`), the watch tools (`watch.rs`), the agents' `compact_ready` (`compact.rs`), the agents' `show_file` (`show_file.rs`), `assign` (`assign.rs`, over the daemon's host), and `skill_read` over the engine's skill runtime (`skill.rs`) |
| `src/mobs/` | Helpers (`assign`: fresh or forked, single-use or kept) as mob members: the customizer with the members' tool policy and the agents' profile shared so a changed window's threshold reaches later seats (`customizer.rs` `CurrentProfile`), follower, registry, how each helper ends and who is told (`endings.rs`), the user's messages to a helper followed to its answer, and which of its runs is the user's (`direct.rs`), the council mob a `council` call creates (`council.rs`), the fresh helpers' starts under way, recorded until the task is sent and resolved at the next start (`starts.rs`, `<realm>/tui_helper_starts.json`); the engine's `delegate` is not offered |
| `src/memory/` | Notes at user and workspace scope, memory tools |
| `src/endpoints/` | LLM endpoints: the types and `Endpoint`'s kinds (`mod.rs`: built-in, gateway, self-hosted), `endpoint:model` references (`refs.rs`), which endpoints this process has, and a client's as they follow the daemon's (`discover.rs`, `EndpointRegistry::following`), their projection into the realm document (`project.rs`), the start-up plan (`startup.rs`) |
| `src/models.rs`, `src/pricing.rs`, `src/cost.rs`, `src/thinking.rs` | Model listing, price table, token totals by model and their price (the daemon counts them, `daemon/usage.rs`), the per-model `[thinking]` setting |
| `src/mentions.rs`, `src/paths.rs`, `src/overlay.rs`, `src/http.rs`, `src/hex.rs`, `src/text.rs`, `src/user_shell.rs`, `src/error.rs`, `src/late.rs` | `@` mentions and the path index, path expansion and the one atomic writer (`write_atomic`), `--set` overlays, the HTTP client and lenient fields, hex digests, random ids and base64, counts, durations and the one set of text cuts (`one_line`, `head_chars`, `head_bytes`, `tail_bytes`) in messages, the user's `!` shell, the crate's error types, the handles the daemon's start-up binds once (`Late`: a warning the first time one is reached unbound) |
| `src/state_fixtures.rs` | The stored-state guard: opens the files release 0.1.0 wrote (`tests/fixtures/state-0.1.0/`) with this build's readers |
| `tests/` | Integration tests, one binary `it` (`tests/it/main.rs` declares one module per file of `tests/it/`), through the `test-support` feature on the one rig: the real daemon with a scripted LLM (`tests/it/common/rig.rs`: `Setup`, `Attached`, `Running`, `Client`); `tests/it/common/mod.rs` holds the scripted LLM, the workspace and the command lines; the fake OpenAI endpoint can hold a reply until a test releases it (`Reply::Gated`, `tests/it/common/fake_openai.rs`) |
| `docs/` | `testing.md` (protocol), `evidence.md` (what was built, why, with the probes and test names), `mob-split.md` (the architecture, its words, its status and the engine asks), `ux-parity.md` (Claude Code keys and behaviour compared), `state.md` (every stored file, its format and writer) |

The README is the front page; the full user manual is `docs/manual.md`.

## Conventions

- Every behaviour change ships with a test next to the thing it changes
  (`docs/testing.md` says which kind goes where) and a line under
  `## [Unreleased]` in `CHANGELOG.md` when it is user-visible.
- `docs/evidence.md` is the engineering record: a change that took a probe,
  a dead route or a design decision gets a short entry there (what was tried,
  what the engine does, the test names that pin it).
- The UI is Elm-style: state changes only in `App::update`, side effects are
  returned as `Effect`s and run by the client runner. Rendering tests draw into a
  ratatui `TestBackend` and assert on rows; there are no snapshot files.
- Commands are declared in one table (`src/ui/commands.rs`) and `/help` is
  generated from it; the key reference (`KEYS_HELP`) is hand-kept next to
  the keymap and changes with it.
- Paused-clock tokio tests count a task blocked in `spawn_blocking` as idle,
  so the virtual clock jumps; re-check deadlines after any await.
- Commit messages say what changed and why, in sentences. Commits made with
  an agent end with its `Co-Authored-By:` trailer.

## Engine dependency

`Cargo.toml` depends on every `meerkat-*` crate at one crates.io release,
currently 0.9.21, each line pinned exactly (`version = "=0.9.21"`, as
upstream asks of downstreams); there are no git sources. Moving the version is the pin
move: change the version in every dependency line, `cargo update -p
meerkat`, `cargo check --all-targets --all-features`, adapt to API drift by
reading upstream's replacement in the fetched sources under
`~/.cargo/registry/src/`, run the gate, and record the move in the
changelog. A git revision comes back only for a fix the application needs
that is not released yet and has an open upstream PR; then every
`meerkat-*` line names that one revision until a release carries the fix.

Upstream policy: keep upstream work minimal. A gap with no application-side
workaround gets a small, contained PR to `lukacf/meerkat` written as a bug
report with the fix attached (reproducer, measurements, tests), from a branch
on the fork based on upstream `main`. Anything else is worked around here or
recorded as an ask in `docs/evidence.md`. Do not fabricate engine
capabilities the application does not have (for example mob membership for
the main session); keep a limitation explicit and typed instead.

## Upstream

Meerkat Support: https://support.rkat.ai, API key in
`~/.config/meerkat/support/rkat-tui-8e05e3.key` (never put a key in the
repository). Open upstream issues this code waits on:

- lukacf/meerkat#2180: an exact tool catalog for a mob member's
  dispatchers. rkat-tui's own search and reveal
  (`src/daemon/deferral/reveal.rs`) goes when it ships; `tests/it/tool_costs.rs`
  fails on purpose that day.
- #2184: updating a stored mob definition (the agents' override profile,
  `src/daemon/mob.rs` `main_profile`). 0.9.15 ships the update, but each
  member's roster row keeps the override profile it was seated with
  (still so in 0.9.21), so the override stays until a rebuild can drop
  it (`docs/evidence.md`, "Meerkat 0.9.15's fixes for our asks").
- #2126 (upstream's design note, merged 2026-11-09; nothing implements
  it yet): rewinding a session in place under the same identity;
  `/rewind` returns then.
- #2206: a `delegate` call that times out leaves its helper seated.
  #2207: a deadline of `delegate`'s own. #2208: a `delegate` helper's mob
  discoverable after a failed call. #2224: a `delegate` call that times
  out returns an error with no helper identity. Their workarounds (the
  orphan retirement, `default_delegate_wait`, the persona's
  `implicit-<your session id>` line) are gone with `delegate` itself,
  which rkat-tui withdrew on 2026-11-16 (`assign` replaces it); 0.9.19
  fixes the four in code (`delegate` owns its wait), nothing of ours
  waits on them.
- #2225: `member_not_found` from a per-member tool does not say that the
  member is in another mob the caller owns. Its workaround (the #2208 hint
  line) is gone with `delegate`; an open ask.

- #2231: a call that compacts an idle session. The quiet run `/compact`
  starts itself (`daemon::composed::COMPACT_PROMPT`) goes when it ships.
- #2232: a `fork_off` child (an `assign` fork) wired to its parent; #2233: an agent wiring its
  own children, and `auto_wire_parent` across mobs. The daemon wires each
  fork to its parent once it is seated, and holds the fork's calls until
  then (`src/mobs/follow.rs` `wire_to_parent`, `ApprovalGate::waiting_for`):
  both go when #2232 ships. When #2233 ships, `connect_helpers`
  (`src/daemon/connect.rs`, the host's batch wiring for an agent that may
  not wire the workspace's mob itself) can become the agent's own
  `wire_members`, and its refusal of helpers in different mobs goes if
  `auto_wire_parent` across mobs comes with it.
- #2374: a mob shutdown during a `fork_off` result's delivery leaves the
  owner's unregister unfinished (the stop then takes about 30 s). Nothing
  of ours goes when it ships; the tests with forks wait for the result's
  run to end before they stop the daemon because of it.
- #2384: a mob shutdown during a `fork_off` child's first run retires the
  child as failed (the parent reads "finished (failed)" after the restart).
  Nothing of ours goes when it ships; `forks::a_fork_stopped_in_its_first_run_is_retired_and_its_parent_told`
  pins the engine's behaviour and the manual's sentence on it changes then.
- #2234: the OpenAI dialect lowering nested tool schemas. The client
  wrapper `src/daemon/schema_compat.rs` goes when it ships.
- #2388 (filed 2026-11-17): the dialect clients replaying an assistant's
  empty or whitespace-only text (a proxy turns it into a placeholder
  sentence). Our filter `src/daemon/blank_text.rs` goes when it ships.
- #2560 (filed 2026-11-25): the OpenAI dialect clients replaying another
  provider's tool-call id unchanged (a long one is refused: `call_id` max
  64). Our filter `src/daemon/call_ids.rs` goes when it ships.
- #2579 (filed 2026-11-25): a host opt-in that keeps provider-native web
  search for a build with a tool dispatch admission (the engine strips
  every provider-native tool under our gate, so no agent searches).
  `agent.web_search = true` (`src/mobs/customizer.rs` `WebSearch`) sets
  the opt-in when it ships; until then it only leaves the engine's choice.
- #2583 (filed 2026-11-26): extra HTTP request headers on a backend
  (`extra_headers` on `BackendProfileConfig`, applied by the OpenAI,
  OpenAI-compatible and Anthropic clients). Nothing is worked around: a
  user-only `endpoints.<name>.headers` written into the projected backend
  (`src/endpoints/project.rs`), and the same headers on our own listing
  requests (`src/models.rs`), come when it ships.
- #2432 (filed 2026-11-19): a host switch for the comms tools' usage
  section and the preloaded `mob-communication` skill, which teach
  `reply_to_peer`, `send_request`, `send_response` and `peers` to
  members that do not have them. Our filter `src/daemon/comms_text.rs`
  goes when it ships (`send_message`'s description is ours anyway,
  `src/daemon/tool_texts.rs`).
- #2411 (filed 2026-11-18): an empty completion fails a run nobody waits
  on (a peer's message, a daemon-started input), after three retries.
  Our recognition of it by the engine's wording and its quiet line
  (`src/ui/failures.rs`) goes or simplifies when it ships. 0.9.21 types
  the empty natural-stop reply (`empty_provider_response`), which
  `src/ui/failures.rs` reads; the words stay for abnormal stops, retries
  and `RetryExhausted`.
- #2235: a peer message that waits for an idle receiver's next run. The
  roster note's states and "do not message an idle agent with no client"
  (`src/daemon/agents/notes.rs`, the persona) go then.

- #2350: moving a tool call that is already running in the foreground to
  the background (Ctrl-B Ctrl-B). Background shell jobs themselves are
  the agents' from 0.1.19 (`src/daemon/shell_jobs.rs` ends them with
  their conversation and at the stop: the engine ends none; helpers are
  refused, `approval::engine::BACKGROUND_HELPER`).
- #3542 (filed 2026-12-10): a background shell job refused when its command holds
  any value of the shell's configured environment, and its output with
  those values replaced (`configured_redactions` takes every
  `ShellConfig::env_vars` value for credential material; a confined
  shell's hold `HOME`, `USER`, `false`, a digit; unconfined, the scratch
  directory's path). Until it is fixed a confined daemon offers no
  background jobs: `approval::policy::BackgroundJobs::Sandboxed`
  (decided by `ConfinementPlan::background_jobs`), the gate's
  `BACKGROUND_SANDBOXED`, the job tools withheld from every member,
  `tool_texts::SHELL_SANDBOXED` and the personas' sandbox lines; all of
  that goes when it ships, and so does the `$TMPDIR` clause of
  `tool_texts::BACKGROUND_SENTENCE`.
  `shell_jobs::an_unconfined_background_command_naming_the_scratch_path_is_refused`
  fails on purpose that day (`docs/evidence.md`, "Background shell jobs
  on Meerkat 0.9.21").

- #2433 (filed 2026-11-20): engine events for facts we poll for (a
  spawned or forked member listed, wireable and registered; a session
  with no run and no pending input; a session actor live again after a
  reseat; six smaller ones). The polling loops it names
  (`src/mobs/follow.rs` `wire_to_parent`, `src/daemon/connect.rs`,
  `src/daemon/activity.rs`, the helpers' idle decision, the client's
  stream reopen) shrink to one
  await each as its parts ship.

- #2614 (filed 2026-11-27): a mob member's MCP router applying its
  staged operations at a boundary, and a typed authorization refusal.
  Our `apply_staged` after `retry_authorized` and `credential_released`
  (`src/daemon/mcp_auth.rs` `retry_on`, `apply_now`) and the adapter
  wrapper that matches the engine's refusal text
  (`src/daemon/mcp_auth/guard.rs`) go when it ships.
- #2615 (filed 2026-11-27): a public pre-registered MCP OAuth client
  profile (client id, no secret). Nothing is worked around: a server
  without dynamic registration cannot be logged into until it ships.
  Our fix is upstream PR #2618 (opened 2026-11-27:
  `McpOAuthClientProfile::public`, method `none`); when a release
  carries it, per-server settings for the client id, issuer and scopes
  install the profile before `mcp_login_start`.
- #2433 also asks (comment of 2026-11-27) for an event when an MCP
  server starts or stops awaiting authorization; the 2 s look
  (`src/daemon/mcp_auth.rs` `McpAuth::follow`) goes then.
- #2651 (filed 2026-11-30, fixed in 0.9.20): the WorkGraph Flow
  reconciler's busy loop. `src/daemon/engine.rs` still does not start
  it; nothing of ours needs it (`docs/evidence.md`, "An idle daemon at
  100% CPU").
- Meerkat 0.9.20's kickoff notices (`mob.kickoff_starting`,
  `mob.kickoff_started`) wake every wired peer of a member spawned with
  a first message for a model turn each. `assign` therefore seats a
  fresh helper without a first message and sends its task as work
  (`src/daemon/assign.rs` `give_task`), each start recorded until the
  task is sent so a daemon stopped in between is resolved at the next
  start (`src/mobs/starts.rs`). Asked as #3508 (filed 2026-12-09): a
  spawn option for a first message without the notices; the first
  message comes back and the record goes when it ships.
- #3507 (filed 2026-12-09): a host switch for the engine's
  near-compaction notice (`tell_compaction_is_near`) that keeps
  `memory_handover`. Closed 2026-12-10 by upstream PR #3607, merged
  after 0.9.22 was cut (the realm configuration's `[compaction]
  near_notice = false`, read when a session's agent is built); the first
  release after 0.9.22 carries it. The tool is withheld from every member
  (`src/approval/policy.rs` `NOT_OFFERED_UNTIL_3507`), so the notice
  never comes. The owner decided on 2026-12-10 not to offer it once the
  switch ships either (the smart compaction, its summary and
  `memory_search` are enough; a handover carried on every summary is
  unwanted): do not build it into the prepare step without asking
  (`docs/evidence.md`, "`memory_handover` in the prepare step"). When we
  pin that release, rename the constant and set the switch off.
- #3108 (filed 2026-12-06): a sandboxed launch placed in a cgroup, or
  given an out-of-memory score, alone (the launch's init is not dumpable
  and the confined `/proc` is read-only, so a host cannot set one). Until
  then the daemon raises its own score and the client caps a whole
  systemd scope (`src/daemon/limits.rs`, `src/client/scope.rs`); a
  per-command setting replaces the daemon-wide score when it ships. Also
  asked there (comment of 2026-12-06): a host wrapper for the shell's
  result, so a command the OOM killer took can say why; the daemon's
  memory-kill watch (`src/daemon/oom.rs`) stays until then.
- #3110 (filed 2026-12-06): the Linux confinement lowering `deny_read`/
  `deny_write`, nested grants and `unix_connect` (broad reads with a deny
  list, the user's ssh agent). Until then the plan stays an allow-list
  and of the home directory only `~/.ssh` and git's configuration are
  visible to the agents' shell.
- Asked on #3110 (comment of 2026-12-06): the sandbox mapping the user's
  own uid (not 0) in its user namespace, so passwd, `~` and ssh's default user are the user's;
  `GIT_SSH_COMMAND` (`bootstrap::confinement::ssh_command`) and the
  agents' `-F` instruction go then.
- #3109 (filed 2026-12-06): start-path costs (the approval store's
  ancestor syncs on every open, sync counts on seat and realm creation,
  restore time growing with history). Nothing of ours goes when it ships.
- #3540 (filed 2026-12-10): `mob_profile_get`'s description names a tool
  that does not exist (`shell_exec`) in its example. Nothing waits on it:
  the description is ours (`src/daemon/tool_texts.rs`).
- #3539 (filed 2026-12-10): the tool gateway lists every inexact child twice
  (`tool_catalog()` and `tools()`, from 0.9.20), doubling per composition
  level: about 0.5 s CPU per tool call in a debug build, 3.4× a scripted
  turn (`docs/evidence.md`, "A step's cost on Meerkat 0.9.21"). Nothing
  of ours goes when it ships; the rig's step-bounded waits
  (`saw_in_steps`, `until_in_steps`, `prompt_in_steps`) stay.
- #3112 (filed 2026-12-07): a host human input with a requester joining
  an open run that requester-less input started (the text route in
  `src/daemon/local/direct.rs` `deliver_direct` goes when it ships).
  #3113 (filed 2026-12-07): `render_metadata` on a member-send steer
  stored and batched as a plain steer (the daemon's notes could then be
  typed; `docs/evidence.md`, "Only the user's words are the user's in a
  helper").
- Not filed yet (waits for the reporting user's log): a mob member whose
  session runs with no runtime placement, every compaction then refused
  with `RuntimeBindingAbsent`, and a per-member re-placement in the
  public API (draft in `docs/evidence.md`, "A compaction refused for
  want of a placement, repaired by the daemon"). `src/daemon/placement.rs`
  goes when a release fixes it.
- Not filed yet (waits for measured numbers from one real compaction):
  the compaction summary request sent with the agent's tools and cached
  prefix, or with caching off, and the summary call's usage on
  `CompactionCompleted`. `src/daemon/compaction_call.rs`
  `without_cache_write` goes when the first ships
  (`compact::the_summary_request_carries_no_tools_and_its_own_params`
  fails on purpose that day); the `SummaryCalls` tap and the watcher's
  matching go when the usage is on the event.

- #2300: `blob_save_file` and `view_image` taking additional allowed
  directories from the host. The scratch-directory instruction's sentence
  about them (`src/mobs/customizer.rs`, the scratch instruction) goes when it ships.

## Stored state

`docs/state.md` lists every file rkat-tui stores (path, format, writer,
what losing it loses). From release 0.1.0 on these formats are a
contract (nothing older is supported): state a build from 0.1.0 on wrote
must keep opening; a change that would break it needs the owner's
explicit yes. The guard is `src/state_fixtures.rs`: it opens the copies
in `tests/fixtures/state-0.1.0/` (taken from a run of the rig at v0.1.0)
with this build's readers; never edit those copies to make it pass.

## What the mirror refuses

The repository is mirrored into a host that refuses a commit with any of
these (`docs/testing.md`, "What the mirror refuses"); a later commit
cannot repair one:

- a value that looks like a credential, a fake one included (gitleaks,
  default rules; CI's `secrets` job): write secrets in tests, fixtures and
  docs as plainly fake, low-randomness text
  (`sk-EXAMPLE-NOT-A-REAL-SECRET`, all zeros);
- a file over 1 MB: keep every tracked file under about 500 kB
  (`docs/evidence.md` moves its oldest entries to
  `docs/evidence/part-<n>.md`);
- a file named like a shell history (`*_history`).

## Sandbox facts worth knowing

The agent's shell runs under the engine's Linux confinement: an empty
private mount view with the workspace, the temp dir, the Cargo home (only
its `registry/` and `git/` writable, the rest read-only, its credentials
not granted) and a few system directories granted, its own pid namespace with a read-only
`/proc` of its own (best effort: a host that refuses the mount launches
without it), and a seccomp filter. Inside it the command is pid 2 under a
small init, host processes are invisible, and `/etc/alternatives` and `/usr/libexec` are granted so a
Rust toolchain can link. `--no-confinement` runs the shell as the trusted
host. The curated environment passes no provider keys into the sandbox.
By default the sandbox also reads, read-only, the user's `~/.ssh`
(`sandbox.ssh_keys`) and git configuration (`~/.gitconfig`,
`$XDG_CONFIG_HOME/git`; `sandbox.git_config`), as default grants the gate
still reviews reads of. A confined command is uid 0 of its user namespace,
so ssh takes `/root` for its home: the shell gets a `GIT_SSH_COMMAND`
naming the user's ssh files, `BatchMode=yes`, and `GIT_CONFIG_*` turning
commit and tag signing off (no ssh or gpg agent is reachable: the seccomp
filter refuses Unix sockets, lukacf/meerkat#3110); `SSH_AUTH_SOCK` and
`GIT_AUTHOR_*` are not passed. A confined daemon offers the agents no
background shell jobs (an engine limit, see Upstream). Tests use a fake home (`HostPaths::detect`
leaves the home's files out).
The agent's shell is the daemon's; a `!` command is the user's own and
runs in the client as the user, with no sandbox, the user's shell and
whole environment (`src/user_shell.rs`); the client plans no confinement.
The daemon refuses an endpoint file its confined shell could read, and a
confinement plan that reaches the workspace's realm, which
lives outside the workspace in `<config dir>/workspaces/<id>/`
(`src/bootstrap/realm_home.rs`: a `workspace.toml` manifest per realm is
the only authority for which workspace owns it; re-homing is explicit).
Each agent's `/wire` socket lives there too (`<realm>/wire/<agent>.sock`,
0600 in a 0700 directory, `src/daemon/wires.rs`).
The confined shell can still write the workspace's `.rkat/` and `.git/`
(`.git/` only: an engine limit, recorded in `docs/evidence.md`). Tests keep their config directory,
and so the realms, beside the workspace (`common::config_dir_for`), never
in it and never in the user's `~/.rkat`.
