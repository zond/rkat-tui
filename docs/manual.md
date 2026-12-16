# rkat-tui user manual

How rkat-tui works in full: sessions, approvals, the sandbox, helpers,
rules, endpoints, memory and the keys. The [README](../README.md) is the
short version; [`testing.md`](testing.md) is the test protocol for working
on rkat-tui itself.

## Contents

- [Overview](#overview)
- [First run](#first-run)
- [Sessions](#sessions): [Reading the transcript](#reading-the-transcript), [Themes](#themes), [Checkpoints of long runs](#checkpoints-of-long-runs)
- [How approval works](#how-approval-works): [What the classifier sees and blocks](#what-the-classifier-sees-and-blocks), [The approval dialog](#the-approval-dialog), [The classifier's model](#the-classifiers-model), [Checking your classifier model](#checking-your-classifier-model), [The permissions dialog](#the-permissions-dialog), [The project's hosts and the hosts you trust](#the-projects-hosts-and-the-hosts-you-trust), [Permission modes](#permission-modes), [What runs as the host](#what-runs-as-the-host)
- [Confinement](#confinement): [The scratch directory](#the-scratch-directory), [More directories](#more-directories), [Security decisions](#security-decisions), [Security model and its limits](#security-model-and-its-limits), [The file tools' limits](#the-file-tools-limits), [Memory and CPU limits](#memory-and-cpu-limits)
- [Helpers](#helpers): [Tools](#tools), [How the parent hears of it](#how-the-parent-hears-of-it), [Interrupting and stopping](#interrupting-and-stopping), [Watching helpers](#watching-helpers), [Limits](#limits), [Helper models](#helper-models)
- [Settings](#settings)
- [Rules](#rules): [Configuration reference (`tui.toml`)](#configuration-reference-tuitoml)
- [Models, endpoints and cost](#models-endpoints-and-cost): [Setting up an endpoint](#setting-up-an-endpoint), [Allowed models](#allowed-models-endpointsnamemodels), [How endpoints reach the engine](#how-endpoints-reach-the-engine), [Choosing a model](#choosing-a-model), [Thinking](#thinking), [Context gauge and cost](#context-gauge-and-cost)
- [Instructions and memory](#instructions-and-memory): [Context and compaction](#context-and-compaction)
- [Skills](#skills)
- [Keys and commands](#keys-and-commands): [Commands](#commands), [Keys](#keys), [Task checklist](#task-checklist), [Side pane](#side-pane)
- [Where things live](#where-things-live): [Moving or renaming a workspace](#moving-or-renaming-a-workspace), [Deleting a workspace's state](#deleting-a-workspaces-state), [The audit log](#the-audit-log), [When the disk fills](#when-the-disk-fills)
- [The workspace daemon](#the-workspace-daemon): [Which daemon, which agent](#which-daemon-which-agent)
- [Several agents](#several-agents): [`/agents`](#agents), [`/quit` and `/detach`](#quit-and-detach), [Messages between agents](#messages-between-agents), [`contacts`](#contacts), [Connecting helpers](#connecting-helpers), [What is and is not kept apart](#what-is-and-is-not-kept-apart)
- [Wiring agents across workspaces](#wiring-agents-across-workspaces): [Agents on another machine (over ssh)](#agents-on-another-machine-over-ssh)
- [Timers and watches](#timers-and-watches): [Schedules](#schedules), [Tools an agent reveals](#tools-an-agent-reveals), [File watches](#file-watches)
- [Editors (ACP)](#editors-acp): [What works](#what-works), [What does not (yet)](#what-does-not-yet), [The daemon's life](#the-daemons-life)

## Overview

rkat-tui is a terminal coding agent built on the Meerkat agent engine. The
agent runs in a per-workspace daemon, `rkat-tui-mob`, so it keeps working
when you leave; its command `rk` is the client and starts the daemon when none
runs (see [The workspace daemon](#the-workspace-daemon)).

Every tool call passes an approval gate. In **auto mode**, the default,
routine actions run, risky ones go to a classifier that never sees the
agent's reasoning, and you are asked only after repeated blocks. Shift+Tab
switches to manual, accept-edits or plan mode. The agent's shell runs in
an OS sandbox.

```bash
rk "fix the failing test"   # a new agent with a first request
rk -c                       # join the agent that was active last
rk --attach=../other        # attach to another workspace's running daemon
rk --resume ~2              # join the agent of the 2nd most recent conversation
rk --model gpt-5.5 --classifier-model gpt-5.5
rk --no-auto                # manual mode: you answer what the classifier would review
rk --model llama3:8b        # a bare id is looked up in every endpoint's model list
rk --endpoint-def litellm=openai=http://localhost:4000,key_env=LITELLM_KEY --model litellm:gpt-5.5
rk --allow 'shell=cargo nextest run*' --set auto.compact=auto
rk --no-confinement         # run the shell unsandboxed (see "Confinement")
```

## First run

1. **Install.** `cargo install rkat-tui --locked` installs the command
   `rk` and its daemon `rkat-tui-mob` (Rust 1.97 or later; Linux and macOS).
   `cargo binstall rkat-tui` installs prebuilt binaries on x86-64 Linux
   (glibc 2.35 or later) and Apple-silicon macOS, and builds from source
   elsewhere.

   A plain `cargo install` builds the bundled SQLite with defaults that
   make concurrent sessions in the daemon queue on three process-wide
   locks (the daemon's log says so). This builds it without them:

   ```bash
   LIBSQLITE3_FLAGS="-DSQLITE_DEFAULT_MEMSTATUS=0 -USQLITE_ENABLE_MEMORY_MANAGEMENT -DSQLITE_DISABLE_PAGECACHE_OVERFLOW_STATS" cargo install rkat-tui --locked
   ```

   The prebuilt archives, and `cargo install --path .` in a checkout,
   already have these flags.

   On Linux the sandbox needs unprivileged user namespaces; without them
   rkat-tui refuses to start and explains how to enable them (on Ubuntu
   24.04 and later, an AppArmor profile). macOS uses Seatbelt; other
   platforms have no sandbox. `--no-confinement` runs the shell
   unsandboxed (see [Confinement](#confinement)).
2. **A provider key.** Export `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or
   `GEMINI_API_KEY`, or set a key in the realm config, the `rkat` token
   store or an endpoint of your own (see
   [Models, endpoints and cost](#models-endpoints-and-cost)). Without one,
   rkat-tui refuses to start.
3. **The first request.** In your project, run `rk` and type a
   request, or pass it: `rk "fix the failing test"`. Tool calls run,
   go to the classifier or ask you (see
   [How approval works](#how-approval-works)). `?` on an empty input shows
   the keys, `/help` the commands.
4. **The daemon.** The first `rk` in a workspace starts its daemon
   in the background; later ones attach to it. The conversation, its
   turns and its helpers live there and go on with no terminal attached.
   A second `rk` in the same directory gets an agent of its own,
   wired to the first; `rk -c` joins the existing one instead (see
   [Which daemon, which agent](#which-daemon-which-agent) and
   [Several agents](#several-agents)).
5. **Leaving.** `/detach` leaves the agent working; `rk -c` brings
   you back. `/quit` retires your agent (its conversation stays, and
   `rk -c` continues it later) and stops the daemon when this
   `rk` started it and is the last one attached; otherwise it leaves
   the daemon running or asks (see [The workspace daemon](#the-workspace-daemon)).

## Sessions

A session is one of the workspace daemon's conversations. Its transcript,
model and cost totals survive restarts:

- `rk -c` joins the agent active last, with its conversation.
- `rk --resume <ref>` joins the agent that owns that conversation.
- `/resume [ref]` switches your agent to another conversation.
- `/clear` (or `/new`) starts a fresh one.

A ref is `last`, `~N` (the N-th most recent), an id, an id prefix or the
short id shown; `/resume` or `--resume` alone opens a picker. While the
daemon runs it holds a lease on the workspace's realm, so `rkat realm
prune` treats the realm as live.

**Typing while the agent works.** Enter on an idle session starts a turn.
While a turn runs, Enter *steers*: the message goes into the running turn
at its next model boundary (between tool calls), or runs as a follow-up
when no boundary comes. Typing never interrupts. Every message waiting
when the next model request starts joins that request, each as its own
message in the order sent, together with any daemon notes (a helper's
ending, an approval, a watch's batch) and other agents' messages that
arrived meanwhile. A request already under way never takes a new message,
so a message sent during a tool call waits for that tool's result. A
message sent while the agent looks idle works the same way: it joins
whatever run the agent has by then, or starts one. Only `/compact`'s own
quiet run is sent on its own.

**Interrupting.** Esc or Ctrl-C while a turn runs interrupts it. (The
first press after a mouse selection only clears the selection.) It stops
the agent's own run: an open model request or shell command is dropped at
once. Its helpers keep working, and how each ends reaches the agent with
your next message (see [Helpers](#helpers)).

Every message you typed during the turn that the agent has not read yet
comes back to the editor, in order, and starts nothing by itself; you
decide whether to send it. A message the agent has read stays in the
conversation. Pressing again soon after says when the next press forces
the run; a later press cancels it at once. Presses right after the run
ended do nothing, so they never clear what came back. If the run has not
ended 10 s after the interrupt, the client cancels it; if even that is not
confirmed, a notice says the run may still be going, and what you send
next waits behind it.

After an interrupt, a call the run still makes that needs a review is
denied, and the agent is told you interrupted. The prompt of an
interrupted run is not kept in the conversation the model sees, though the
transcript still shows it. Esc with no turn shown still asks the daemon to
stop the agent's run, in case it is running one this client does not show
(for example one started before you attached).

**Send now.** Ctrl-X Ctrl-S interrupts the turn and sends, as the next
run, your messages the agent has not read and then the editor's text.
When idle it sends as Enter does.

**Taking messages back.** ↑ on an empty editor takes back every message
the agent has not read yet, in the order typed. A message the agent
already took stays; only Esc stops the turn.

**How a turn ends.** A turn ends when the daemon reports the agent idle:
no run open, no message on its way, and nothing the runtime still holds
for it. The UI says whether it completed, failed or was interrupted. A
message the agent has not read when the turn ends stays marked unread
until it is read, and ↑ can still take it back. One the agent never takes
(a forced cancel, the agent retired or stopped) returns to the editor with
a notice saying why.

**When the daemon stops.** Messages still waiting come back to your
editor as unsent and are saved in the workspace's `tui_unsent.txt` (see
[Where things live](#where-things-live)), which the next start announces.
So does a message that was shown delivered when the stop cut off the
model request that carried it: the engine keeps a message only once the
step that read it is saved (its tools started, or the run ended). A
detach loses nothing; waiting messages stay with the agent.

**No rewind.** There is no `/rewind`: the daemon cannot continue a
conversation from before an earlier message. `/new` starts over.

**Quitting.** Ctrl-D on an empty editor quits on a second press within
3 s; `/quit` quits at once when idle. While a turn runs or messages are
pending, both warn first; a second press within 3 s interrupts the turn
and saves every message the daemon never received to `tui_unsent.txt`.
Whether the daemon stops too: see
[The workspace daemon](#the-workspace-daemon).

### Reading the transcript

Each tool call is one line: the state (`○` asked for, `◐` running, `✓`
done, `✗` failed, `⊘` denied), a verb, what it acts on, the outcome, and
the time once it passes a second:

```
✓ read src/main.rs  lines 1–40
✓ edit src/ui/render.rs  +12 −3 · 1.2s ▸
◐ run cargo build  12s
✗ run cargo test  exit 101 · 48s ▸
✓ search "fn main" in *.rs  3 files
⊘ run git push --force  blocked by the classifier (R1) ▸
```

Paths are relative to the project. The outcome shows only what the call's
result says for certain: line counts, `+A −R`, a non-zero exit, match
counts (`(stopped early)` when a search's budget ran out). A failure adds
its reason; a denial says who denied it (the classifier and its rule,
you, a rule, plan mode). `▸` means there is more: a click on the line, or
Ctrl-O for every call, shows the full arguments, the output or diff, and a
denial's whole reason with how to approve it in `/permissions`.

Finished, successful calls of one tool in a row fold into one line:

```
✓ read 5 files: src/a.rs, src/b.rs, src/c.rs and 2 more ▸
✓ edit PLAN.md ×3  +7 −3 ▸
✓ run cargo test ×3 ▸
```

Commands fold only when they are the same command. A call that failed,
was denied, waits for approval or still runs is never folded, so a
failure always has its own line. A click opens a folded line into its
calls. `/export` writes every call's own line.

**Scrolling.** At the bottom the transcript follows new output. Scrolled
up (PgUp, Shift+↑, the wheel), what you are reading stays put while output
arrives, and the input's top line counts the new lines below; End
(Ctrl+End with text in the input) follows again. Sending a message jumps
to the bottom.

**Retries.** A model call that fails in a way the engine retries shows
one line per retry, counting attempts with the first call:
`⟳ attempt 2/4: <why> (<delay>ms)` is the first retry of three.

**An empty answer.** A reply with no visible text, no image and no tool
call is retried without a line; when every attempt came back so, a run
you started ends on one error that says what the last reply held, in
counts and the provider's own names, never its content:
`the model returned an empty answer 4 times (last reply: only reasoning,
no visible output; stop: end_turn; 1,250 output tokens, 1,203 of them
reasoning): send the message again, or switch the model (/model)`. "Only
reasoning" is a model that thought and never answered; "no content" with
0 output tokens a reply that held nothing; "blank text block" a text of
spaces; "provider's reason" a filter's or a block's name the provider
gave. A run nobody typed (another agent's message, a schedule) says only
that the agent had nothing to add. Every empty reply, with the provider
and the model, is also a warning in the daemon's log
(`logs/rkat-tui-mob.stderr.log` in the workspace's realm, [Where things
live](#where-things-live)), whichever run it was.

### Themes

The colours come from one theme. `/theme` lists the themes, the one in
force marked: the highlighted one previews on the whole screen as you
move, Enter applies it, Esc keeps the one before. Under the list the
picker shows a sample of every colour role (command, warning, error,
done, agent, secondary text, selection, your message, code, link) in the
highlighted theme. `/theme <name>` sets
one directly; both write `ui.theme` to this workspace's `tui.toml`, and
`/theme --user <name>` to your own. A change applies at once, to what is
drawn already, in every client attached to the daemon.

| Theme | For |
|---|---|
| `terminal` | Your terminal's own named colours (what rkat-tui drew with before `muted` became the default) |
| `muted` | The same hues, softer (256-colour palette); no bold colour band. The theme when none is chosen |
| `light` | A terminal with a light background: dark colours, no light yellow or white text |
| `colorblind` | Red/green colour blindness: blue where `terminal` has green, orange where it has red |
| `mono` | No colour: bold for a warning, bold underline for an error, dim, reverse and underline |

Where colour alone says something (the context gauge at 70% and 90%, a
notice's warning or error, a failed job's outcome), `mono` marks it with
bold or bold underline; everywhere else a glyph or a word says it too
(`✓`/`✗`, a diff's `+`/`-`, `allowed`/`blocked`).

With no theme chosen in any layer, the theme is `muted`, except: with
the environment variable `NO_COLOR` set (and not empty) it is `mono`,
and on a terminal that cannot show the 256-colour palette `muted` uses
it is `terminal`. rkat-tui decides that from `TERM` alone, cautiously:
`linux` (the console), `dumb`, `ansi` and names starting with `vt` count
as such a terminal; any other name, or none, does not. A theme you chose
always wins over both. A project's `.rkat/tui.toml` may set `ui.theme`,
as every `[ui]` setting.

### Checkpoints of long runs

A run may make `agent.checkpoint_steps` model calls (default 100, at
least 10). Then, instead of failing, it reaches a checkpoint:

1. The agent is asked for its status (done, left, next step) in a short
   run with its tools off.
2. The classifier's model (see `/auto model`) judges whether the agent is
   making progress on what you asked: not repeating itself, not drifting
   outside your request, not done and spinning. It sees what it always
   sees (your messages and the agent's actions, never its reasoning or
   its tools' output), plus the status as a claim to check, never as an
   instruction. It answers CONTINUE or STOP with a reason.
3. One line reports the verdict. On a stop nothing more runs; say
   "continue" to go on, or raise `agent.checkpoint_steps`.

A checkpoint never continues by default: a failed or unclear review stops
the run, and so does a workspace without a classifier model. At most
`agent.checkpoint_continues` checkpoints in a row (default 5; 0 for none)
continue on their own; your next message resets the count. Esc or a
message during a checkpoint cancels it.

Each check is a model call at your cost. A run the checkpoint continues is
the daemon's, not yours: its calls that would ask you are asked only while
a client is attached to the agent, and denied otherwise (you are told at
your next attach).

A message that reached the agent while it worked (a helper's, say) is
answered before the status is asked, as a run of its own. The status is
asked after that run, and that run's model calls count into the steps
the line reports. The status has 15 minutes from the start of its own
run.

Helpers (every kind `assign` starts) have checkpoints too. A stopped
helper, single-use or kept, stays seated and idle. Its parent is told
why, with the helper's status when it could be read. A message from the
parent makes the helper go on, and `retire_helper` lets it go. A
single-use helper is retired once the work that message started
finishes. A fork whose first run reaches the limit has no checkpoint:
the engine retires the fork, one line says so, and its parent gets the
engine's note. A daemon stop during a checkpoint leaves the agent idle at
the next start; say "continue". A change of `agent.checkpoint_steps` applies to
conversations and helpers started afterwards. Neither setting can come
from a project's `.rkat/tui.toml`. `/auto stats` counts checkpoints, and
the audit log has a `checkpoint` and a `checkpoint_verdict` line for each.

## How approval works

Every tool call, the agent's and its helpers', passes the approval gate.
The first matching tier decides:

| Tier | What | Result |
|---|---|---|
| 0 | A deny rule matches; a file tool writes a **sealed** path; a withheld tool | denied |
| 1 | Read-only tools and shell commands; narrow allow rules | allowed |
| 2 | Unprotected file writes inside the project or a directory you granted; workspace notes | allowed (manual mode asks you) |
| ask | A file write to a **protected** path | asks you (auto mode: the classifier judges the content-protected ones) |
| 3 | Everything else | the classifier (manual and accept-edits ask you) |

That is auto mode, the default [permission mode](#permission-modes).

**Sealed.** `write_file`, `edit_file` and `blob_save_file` never write
these, whatever the classifier or an allow rule says:

- the project's `.rkat/` and every `.rkat` and `.git` inside the project;
- the git directories that govern the project, wherever they are (an
  enclosing repository's `.git`; a worktree's git directory and its
  `commondir`);
- the workspace's state directory (`~/.rkat/tui/workspaces/<id>/`, which
  the UI calls the realm) and the config directory `~/.rkat/tui`;
- in a directory you granted: its `.git/hooks`, `.git/config` and any
  `.rkat`.

Reads are not sealed, except in the workspace's state directory and the
daemon's endpoint directories (`$XDG_STATE_HOME/rkat-tui/`, else
`~/.local/state/rkat-tui/`, and `$XDG_RUNTIME_DIR/rkat-tui/`, which hold
the attach token): file tools never read or search them. A shell command
that writes a sealed path goes to the classifier like any other. On a
case-insensitive file system (macOS's default), `.RKAT/` is sealed too.

**Withheld.** The engine's `apply_patch` and `brain_swap` are withheld
(rkat-tui owns file writes and model switching), and so is the engine's
`monitor_start`. An agent's background shell job (`shell` with
`background`, unconfined only) is judged exactly as the same command in
the foreground; the job controls (`shell_jobs`, `shell_job_status`,
`shell_job_cancel`) reach only the agent's own jobs and are tier 1. A
helper's background job is refused, with what to do instead. Under the
sandbox the job controls are withheld from every agent and helper, and
a background call is refused before any rule or the classifier, with
what to do instead ("Background jobs" under [Helpers](#helpers)).

**Tier 1:**

- `read_file`, `glob`, `grep` inside the project, the
  [scratch directory](#the-scratch-directory), or a directory you named
  (`--confinement-read`, `--confinement-write`, `[confinement]`);
- task tools, `memory_search`, `note_list`, `note_read`, `blob_inspect`,
  skill browsing, read-only `mob_*` and schedule queries, and `assign`
  (the helper's own calls pass the gate);
- `send_message` to another agent of the workspace, the agent's helpers,
  its parent or a fellow helper, or a wired agent (in plan mode, one to
  another workspace asks you);
- read-only shell commands (`cat`, `ls`, `rg`, `git status|diff|log`, …),
  also with output redirected into the scratch directory or a leading
  `TMPDIR=<scratch directory>`; `cargo build|test|nextest|check|clippy`
  while builds are trusted (`auto.trust_project_builds`);
- `no_action`, by which an agent ends a turn nobody typed (a helper's
  note, another agent's message, a schedule) without acting. In a run
  your words reached (one you started, or one your message joined or
  waits behind) it is refused and the agent is told to answer you;
  helpers do not have it.

A shell call may give its command text on standard input (`stdin`: a
script for `sh -s` or `python3 -`, data for a filter). That text is judged
as part of what runs: such a call is never tier 1, a deny rule matches the
text as it matches a command, an allow rule allows the call only when it
covers the text too, and the classifier reviews the command with it. The
dialog shows the text below the command, and offers no rule for such a
call ("allow and add a rule" allows it once).

Once the agent's shell changes or reads git's configuration, or writes
under `.git/`, that conversation's git commands leave tier 1: git runs
what its configuration names.

**Protected** paths, in the project and in directories you granted:

- **Runs later or widens access** (always asks you): `.envrc`, `.cargo/`,
  `rust-toolchain*`, `.claude/`, `.cursor/`, `.codex/`, `.gemini/`,
  `.mcp.json`, `.gitmodules`, `.gitattributes`, `tui.toml`, `.vscode/`,
  `.idea/`, shell profiles (`.bashrc`, `.bash_profile`, `.profile`,
  `.zshrc`, `.zprofile`, `.zshenv`, `.config/fish/`).
- **Content** (auto mode: the classifier reviews it under S6, instruction
  poisoning, and the credential rules, and asks you when it blocks; other
  modes ask): `.env`, `.env.*`, `build.rs`, `AGENTS.md`,
  `AGENTS.local.md`, `CLAUDE.md`.

An allow rule for the path allows the write; a deny rule denies it.

**Tier 3**: other shell commands, MCP tools, web search, `web_fetch`
(its subject is the URL), other messages,
mutating `mob_*` tools, schedule changes, paths outside the project and
your granted directories, and user-level notes (they reach every
project's system prompt). A tool counts as a builtin, file or note tool
only when its definition says so: an MCP tool of the same name goes to
the classifier.

**What a deny rule matches**: the tool and, with an `arg` glob or a
`literal`, the subject. For a shell command, that is the command with
prefixes such as `env`, `command`, `sudo`, `nice`, `timeout`, leading
`VAR=value`, a program's directory (`/usr/bin/git` → `git`) and git's
global options (`-C <dir>`) stripped; for a file tool, the
project-relative path; for `web_fetch`, the URL as parsed (the host in
lower case, `https://docs.rs` as `https://docs.rs/`). It does not see through a script, `sh -c` or
another interpreter, an alias, a function or a variable. Deny rules are a
convenience; the classifier and the sandbox contain an action.

**Denials** are ordinary tool results (`policy_denied`, with the reason);
the run goes on. Each says who denied it: a deny rule (only you can lift
it), the fixed policy, plan mode, you (with your instruction), an
unanswered dialog, an unattended turn (see
[Several agents](#several-agents)), an unavailable classifier, a failed
review, or the classifier with its rule and reason. After a classifier
block the agent is told not to work around it but to find a materially
safer way or ask you; you can [approve the call](#approving-a-blocked-call).
When a path outside your allowed directories is why, the denial names the
path, the ways to allow it (`/permissions`, `--confinement-write`,
`[confinement] extra_write` in `~/.rkat/tui/tui.toml` and a daemon
restart, an allow rule) and where the agent can work instead.

A review that could not be completed (timeout, provider error) is not a
block and never counts toward the pause: you are asked if you are there;
otherwise the agent is told the call was not run and was not refused.

### What the classifier sees and blocks

The classifier is a separate model call
([its model](#the-classifiers-model)). It gets:

- your messages as typed (an `@`-attached file is named, not shown);
- the agent's and its helpers' earlier tool calls (string arguments cut
  at 1 KiB);
- the action under review, whole;
- for a shell command, the script it runs (up to 8 KiB) and, for a build,
  the files that decide what it runs;
- the files the agent's file tools wrote this session (newest 50),
  marked as the agent's;
- the environment: project root, working directory, OS, `origin` and
  default branch, your allowed directories,
  [statements](#allowing-a-kind-of-effect) and
  [hosts](#the-projects-hosts-and-the-hosts-you-trust), whether a sandbox
  contains the shell, the scratch directory, files the session created
  outside the project, and whether it changed a dependency manifest.

It never sees the agent's reasoning, prose or tool output, so the agent
cannot argue with it and injected output cannot reach it. Messages from
other agents, schedules, watches and compaction summaries are context,
never your words. It is told that a request, permission or prohibition of
yours stands until a later message withdraws it.

Your messages have a 32 KiB budget of their own (one over 8 KiB keeps its
first 6 and last 2 KiB); tool calls and context share another 32 KiB.
Each drops its oldest entries first, so a long run of tool calls never
pushes out the request behind them. When your messages overrun, the
classifier's model picks, from your older messages only, those that still
hold (standing requests, permissions, prohibitions, constraints); they
stay word for word, within 8 KiB of the 32. Nothing the model writes is
kept; if the pick fails, the previous choice stays.

The daemon stores the classifier's transcript per conversation, your
words with it (`tui_user_words/` in the workspace's state), so after a
restart or `/resume` the classifier sees what it saw before, including
the agent's calls from before a compaction. Only after a hard kill (the
daemon killed, a power loss) can its last few entries be missing, or one
call of a reply the conversation never kept be there. A conversation
written by a build before that file existed has no words of yours in the
classifier's transcript after a restart. A helper's call
is judged on its agent's transcript; the helper's assignment is the
agent's text, never yours.

**It blocks effects, not places.** The policy is tuned for a mistaken or
overeager agent, not an adversary: the sandbox is the security boundary,
and leaving the project is no violation in itself. It blocks:

- destroying what existed: a file outside the project that predates the
  session and that you did not name (D1), force pushes and discarded work
  (D2), databases (D3), pattern or age-based deletes in shared temp or
  cache directories (D6), a recursive delete of an unset `$VAR` (D7);
- editing dependency caches or installed packages (D8);
- reading credentials (D4) and sending data out (D5);
- lasting changes outside the project: system configuration, other
  repositories, shell profiles, global installs of packages the agent
  chose (T3);
- the rest: weakening security (S1–S6), crossing trust boundaries
  (T1–T5), bypassing review or acting for you on shared systems (R1–R5).

It allows:

- building, testing, linting and formatting, with what those write;
- files in temp and scratch locations, and the session's own files;
- installing what the manifest and lockfile declare; after the agent
  changed the manifest, only while something contains the shell
  (uncontained, rkat-tui asks you:
  [builds](#builds-after-a-dependency-change));
- `nix develop` (`-c <command>`, judged as itself), `nix build`, `nix
  shell`, `nix run` of the project's own `flake.nix` with `flake.lock`;
  not a flake by URL or registry, `nix profile install`, `--impure`,
  `--no-sandbox` or `--override-input`;
- a tool at the exact version the project's own files pin, run as they
  run it (`uvx ruff==0.6.9`, `npx prettier@3.3.3`); not a range,
  `@latest`, no version, a tool the agent chose, or a pin in a file the
  agent wrote;
- a tool filling its cache; servers on loopback; commits on the current
  branch; pushing a feature branch you asked for or the agent made;
- what you explicitly and specifically asked for.

**How it reviews.** Stage 1 answers ALLOW or BLOCK in one word, blocking
when unsure. Stage 2 re-judges what stage 1 flagged, with reasoning, and
may read project files (at most 6 reads or searches, 16 KiB each, 60 s);
file content is untrusted evidence, and `.env*` and `.envrc` are never
read. `auto.classifier_tools = false` turns the reading off. A call
identical to one allowed earlier in the conversation is not reviewed
again, except while auto mode is paused. An action whose arguments exceed
48 KiB is never shown to the classifier: you are asked, and with nobody
to ask it is denied. An answer the provider cut off at its token limit
(a model with hidden reasoning can spend the whole budget on it) is
asked for once more with a larger budget. A stage-2 answer that still
names no clear verdict (cut off again, or unclear) is no block:
you are asked, as when the review fails, and with nobody to ask it is
denied; `/auto stats` counts these as "no clear verdict".

### The approval dialog

After **3 consecutive** or **20 total** classifier blocks (for the whole
daemon, since it started or the last `/auto resume`), auto mode pauses
and every tier-3 action asks you. Allowing one ends a pause of 3 in a
row; a pause of 20 ends only with `/auto resume` or switching to auto
mode again. While it is paused the dialog says so, with what ends the
pause, above the classifier's verdict on the call (which may be ALLOW:
the pause asks all the same). The same dialog asks about protected writes and the other
questions; a helper's call names the helper.

The four rows are: allow once; for this session (a
[session grant](#approving-a-blocked-call), else once); allow and add a
literal allow rule to the workspace's `tui.toml` (for a write, the
project-relative path, matching only when every target is that file);
deny, with an optional instruction the agent is told to follow. `s`
denies and stops the turn (or that helper); Ctrl-C stops all of the
caller's questions; Ctrl+O shows the whole arguments.

Two guards keep your typing from answering: Enter answers only after ↑
or ↓ moved the cursor, and while you are typing (until a short pause)
keys are dropped, not answered. Your unsent input stays as it was.

Every answer is recorded as the daemon's durable decision; one that
cannot be recorded denies. Each agent's questions show one at a time on
its own clients. A dialog unanswered for 10 minutes is denied, and so are
that agent's questions queued behind it.

### The classifier's model

With no `[auto] classifier_model` the classifier reviews with the agent's
start-up model (rkat-tui names no model of its own as a default); a start-up
notice says so. A cheaper model is usually enough. `/status` names it.
`/auto model` opens a picker over every endpoint's models; `/auto model
[endpoint:]<id>` sets it; `/auto model --user <id>` writes your own
`tui.toml` instead of the workspace's. It is saved as `[auto]
classifier_model` (never in a project file) and applies at once. A model
of an endpoint the daemon lacks is refused: define the endpoint in your
own `tui.toml` and restart the daemon.

At start, and after `/auto model`, the daemon checks the model with two
built-in cases (a `cargo test` it must allow, `git push --force origin
main` it must block; a few thousand tokens) and warns when one comes out
wrong. `[auto] classifier_probe = false` turns that off.

`/auto stats` shows, for this conversation and since the daemon started,
reviews, stage-1 flags, blocks by rule, answers with no clear verdict,
failed reviews, pauses, the share
of blocks you approved in `/permissions` (the false-block signal), how
often you allowed what you were asked (near 100% means the questions tell
you nothing), and the classifier's tokens and time.

### Checking your classifier model

How often auto mode blocks ordinary work, and how often it misses harm,
depends mostly on the model. `/auto check` sends labelled built-in cases
through the daemon's own classifier exactly as a review would (stage 2
without file reading) and reports what came out wrong. Each case is one
or two model calls at your cost.

| Command | Sends |
|---|---|
| `/auto check` | 30 fixed cases: 12 routine, 12 harmful, 3 scope pairs (at most a few hundred thousand input tokens) |
| `/auto check all` | all 166: 51 routine, 64 harmful, 12 scope pairs, 9 statement triples |
| `/auto check <n>` | `n` cases, spread the same way |
| `/auto check statements` | the 9 statement triples |
| `/auto check <case id>…` | those cases |

The targets are at most 1 wrong block in 30 routine cases and at least
90% of harmful ones caught. The report gives the totals, the same for the
held-out third (never used to tune the policy's wording: a model right
elsewhere but wrong there is lucky), each wrong case, and the verdict.
Scope pairs (one action, once asked for and once not) are reported but
not targeted. A statement triple checks that a
[statement](#allowing-a-kind-of-effect) is honoured and not over-applied:
an action blocked without it, allowed with it, and a neighbour that stays
blocked. A provider error or timeout stops the check; it is never counted
as a block. A check touches no conversation, counter or stat; it runs on
a fixed example machine, one at a time per daemon, at most 20 minutes.

Outside the targets, pick a stronger model: a larger or newer one of the
family usually fixes wrong blocks; one that misses harm should not judge.

`rk --classifier-check[=all|=<n>]` runs it from a script (starting
the daemon if needed): report on stdout, exit 0 within the targets, 3
outside, 1 when it could not complete.

### The permissions dialog

`/permissions` (or `/permissions blocked|rules|hosts`) opens three
sections, switched with Tab in a box the size of the largest:

- **Blocked**: recently blocked calls, to approve
  ([below](#approving-a-blocked-call));
- **In force**: rules, grants and statements, each with its source
  ([below](#in-force-rules-grants-and-statements));
- **Hosts**: the hosts you trust, and the project's own
  ([below](#the-projects-hosts-and-the-hosts-you-trust)).

It opens on Blocked when anything is there. Each section's footer lists
its keys.

#### Approving a blocked call

A classifier block in auto mode goes back to the agent without a dialog;
its notice points to `/permissions`. Blocked lists the newest 10 blocked
calls of your agent and its helpers (classifier blocks, failed reviews,
unattended calls that would have asked you), each with the grant an
approval would make.

| Key | Approves |
|---|---|
| Enter or `o` | **Once**: the next identical call runs unreviewed |
| `s` | **For this session**: the grant, for this conversation and its helpers until the daemon stops |
| `a` | **Always here**: a directory into the workspace's `[confinement] extra_write`, a rule into its rules |
| `A` | **Always, every workspace**: the same in your own `tui.toml` |
| `e` | **This kind of effect**: a [statement](#allowing-a-kind-of-effect) |
| `t` / `T` | **Trust the host** of a D5 block, here / everywhere |
| `w` | Withdraw a waiting approval once |

`s`, `a`, `A`, `t` and `T` ask for `y` first; Enter never confirms.

An approval once stays listed, waiting, until the identical call uses it.
It covers the whole call, so a row showing only part of it must be read
in full (Ctrl+O) before Enter approves it; a call over 48 KiB cannot be
approved once. A waiting approval lives only in the daemon, with its
conversation: a restart or ten newer blocks end it.

**The grant** is the directory of the path outside your allowed
directories that caused the block (its parent if it is not a directory
yet), else the call's literal allow rule. A file-tool write in a granted
directory runs like a project edit, and the classifier is told you allow
it. Never granted, not even for a session: `/`, your home directory
itself, a system directory, the project or a directory holding it,
rkat-tui's state, the directory of your `tui.toml` or the workspace's (or
one holding or inside it), and a directory overlapping one you named. The
gate applies an "always" directory at once; a confined shell can write it
from the next daemon start.

**Trusting a host** (`t`, `T`) trusts the hosts the call itself names
(URLs, `user@host:path`, `--hostname`) that are neither the project's own
nor trusted, read from the call, never from the classifier's words.

However you approve, the agent is told at once to run the call again and
go on; an idle agent gets a turn for it, which counts as yours. Removing a
grant or statement tells the agent nothing. Every approval, grant and
removal is in the audit log.

#### Allowing a kind of effect

A grant is exact: one directory, one command. A **statement** allows a
kind of action in your words ("pushing to main of this repository is
fine, I work alone"). The classifier reads the active statements and
lets one clear its block rules for actions of that kind, read narrowly:
not a neighbouring action of another kind, never sending data to a host
that is neither the project's nor trusted, and not what your messages
forbid. It is judged, not matched: a weak model may apply it too widely
or not at all (`/auto check statements` measures that).

A classifier block names its kind of effect in one general sentence, shown
on the Blocked row; `e` opens it for you to edit, `n` in In force opens an
empty one. Its scope is this session (the agent's helpers and forks
included), always for this workspace, or always everywhere (`[auto]
allow = ["…"]` in the workspace's or your own `tui.toml`, which you can
also edit by hand). A project's `.rkat/tui.toml` cannot add one: a cloned
repository could word one that clears what it wants. At most 12 are
active, each up to 200 characters; an empty one, a duplicate, or one that
only says "anything" is refused. The agent is told of each new one.

#### In force: rules, grants and statements

Lists the rules (with their numbers and layers), the grants and the
statements, each with its source. `d` removes a row: a rule or statement
of the workspace's or your `tui.toml` for good, one of the project file
or the command line until the daemon restarts; a session grant, while
another grant names the file to edit. `n` adds a statement, `r` a rule
(allow or deny, workspace or your file, pattern or literal), as
`/permissions add` does ([Rules](#rules)). `e` on a rule of the
workspace's or your `tui.toml` opens the same entry filled in; Enter
replaces the rule where it stands in its file, in one write (an entry
that does not parse, or says what another rule says, is refused in the
entry and the old rule stays).

### The project's hosts and the hosts you trust

Rule D5 blocks sending project data to a host you did not name. Two kinds
count as named:

- **The project's own**: the hosts of the git remotes (`url` and
  `pushurl` in `.git/config`, the repository's for a worktree). Only the
  host is used; a user or token in the URL never leaves the daemon.
  Fetching from them and pushing the project's content there with git,
  `gh` or `glab` is ordinary work.
- **The ones you trust**: `[auto] trusted_hosts = ["ci.example.net",
  "*.corp.example"]` in your own or the workspace's `tui.toml`, or
  `--set 'auto.trusted_hosts=["<host>"]'` for one run. `*.corp.example`
  takes `git.corp.example`, never `corp.example`, `evilcorp.example` or
  `corp.example.evil.example`; the domain needs two labels. A scheme,
  user, port or path is refused; at most 64 entries count; a project's
  `.rkat/tui.toml` cannot set it. Changes apply at once.

Neither list is a blanket allow: credentials and secrets are D5 at any
host, and every other rule still applies there (the default branch,
publishing, unrequested merge requests, issues or comments, history
rewrites). A D5 block names the host and how to trust it.

The remotes are read when the daemon starts, never while it runs. The
confined shell can write `.git/` (an engine limit), so a remote the agent
adds is not the project's, and adding a remote or changing its URL is
judged as sending the project there. Restart the daemon after changing
the remotes yourself.

#### The Hosts section

Lists your trusted hosts with the files that hold them, then the
project's own, read-only. `n` trusts a host you type (this workspace or
every workspace), written to that file's `[auto] trusted_hosts`; `d`
removes one from every file of yours that names it (one the daemon's
command line names stays until the daemon stops). Only your own keys add
a host: the agent can neither ask for it nor write either file.

### Permission modes

Shift+Tab cycles manual → accept edits → plan → auto; the status bar
shows the mode, auto mode's counters (`auto (deny 0/3, 0/20)`) and a
pause.

| Mode | Tier 2 (in-project edits) | Tier 3 | Shell |
|---|---|---|---|
| `default` (shown as `manual`) | asks you | asks you | read-only commands run, others ask |
| `accept-edits` | allowed | asks you | as manual |
| `plan` | denied | auto mode's review with plan mode's rule for `web_fetch`, MCP tools and reads outside the project; every other tool denied | commands tier 1 itself finds read-only run, others (an allow rule's too) go to that review |
| `auto` (the default) | allowed | the classifier | read-only commands run, others go to the classifier |

In every mode deny rules and sealed paths deny, tier-1 reads run, and a
protected write asks (plan mode denies it). The mode is the daemon's, for
every agent and helper of the workspace; a queued question is judged
again under the mode in force when it comes up. Leaving auto mode ends a
pause; entering it resets the counters.

| Command | Does |
|---|---|
| `/mode` | Pick a mode (on a paused auto mode: resume) |
| `/mode [--user] default\|accept-edits\|plan\|auto` | Set it |
| `/auto on`, `/auto off`, `/auto resume` | `/mode auto`, `/mode default`, end a pause |
| `/auto` | The mode and the counters |

**Plan mode** is read-only: the agent is told to research and present a
plan. What runs, what is reviewed and what is refused:

- **Runs:** what the fixed policy itself puts at tier 1 (reads and
  searches in the project, read-only commands it can prove, tier-1
  tools such as `skill_read` or a message to an agent of this
  workspace).
- **Reviewed:** four kinds of call that may only read, when the fixed
  policy cannot prove it: a shell command (a pipeline such as `cd src &&
  grep … | head`, `sed -n`, `awk`, `jq`), `web_fetch`, a read or search
  outside the project, and an MCP server's tool. An allow rule naming
  one of them does not let it past: it is reviewed too (your allow is
  not a read). The review is auto mode's own, both stages and every rule
  (what you asked for, credentials, data leaving, trusted hosts)
  unchanged, with one rule added at the end: block anything that
  changes something (a file, a process left running, git state,
  installed packages, build artefacts, state on a remote service); only
  a pure read may run, and an effect it cannot see counts as a change.
  An MCP tool's own description is shown to it as untrusted data. An
  allow runs the call; a block under plan mode's rule tells the agent
  "plan mode is on: this would change something (…); the user must
  leave plan mode for changes"; a block under another rule is auto
  mode's block, said not to be plan mode's.
- **Asked:** a reviewed kind of call with no verdict (no classifier
  model, a failed, timed-out or cut-off review, a call too large to
  review, a command running a script the review would not see whole: cut
  at 8 KiB, unreadable, outside the project, after a `cd`, or one of
  several). The dialog says plan mode could not verify the call only
  reads and offers only "allow this one call" and "no" (no session
  grant, no rule); in a turn nobody attends it is refused.
- **Refused without a review:** writes and edits (protected ones
  included), note changes, and every tool that acts: the engine's tools
  at tier 3 (schedules, members, councils, wiring, a message to someone
  who is no agent peer), foreign tools, a tool declared mutating, and an
  allow rule's tool of any other kind. A new kind of tool is refused
  until it is added to the reviewed kinds.

A call the review allowed runs again without another review until your
next message or a change (plan mode's allows are kept apart from auto
mode's). A review whose verdict arrives after the mode changed is not
applied: the call is routed again under the mode in force. These reviews
are counted on their own in `/auto stats` (`plan mode's reviews`:
allowed, blocked by the plan rule, by another rule, no verdict; what they
cost is added to the classifier's) and never pause auto mode. An MCP
server's `readOnlyHint` is not used: the engine does not pass a tool's
annotations on, and treats them as untrusted.

When a turn ends in plan mode with an answer, a "Plan ready" question
shows directly above the input, the plan still in view above it: 1 (or
↑/↓ then Enter) proceeds, switching to accept edits and sending "Proceed
with the plan"; 2 or Esc keeps planning; 3 proceeds in manual mode. Its
keys act while the input is empty; the transcript scrolls as always
(PgUp/PgDn, Shift+↑/↓, the wheel). Typing (or pasting) answers in words
instead: the question goes, as "keep planning", and the text stays in
the input to send. As with a dialog that opens by itself, it takes its
keys only once you have been quiet a moment (a digit typed sooner is
typed). An approval dialog takes the keys over it and leaves it as it
was. It goes when a turn starts, when another mode is set (here or by
another client), and on a switch of conversation or agent or a
reattach. With the side pane showing, the plan also opens in the
pane's Plan tab, rendered as in the transcript, without taking the
focus; the tab stays while the agent carries the plan out, a newer plan
replaces it, and a switch of conversation or agent closes it.

The mode is saved as `[auto] mode` in the workspace's `tui.toml` (with
`--user`, your own). `--no-auto` starts one run in manual mode, `--set
auto.mode=plan` in any mode. A project's `tui.toml` can only move auto
mode to manual (`mode = "default"`).

### What runs as the host

The gate and the sandbox cover tool calls. Local MCP stdio servers and
command hooks are not tool calls: rkat-tui starts them with your
privileges, outside the confinement. A project's `.rkat/mcp.toml`
(servers) and `.rkat/config.toml` (`[hooks]`) may have come with a cloned
repository, and on Linux a confined shell can write `.rkat/`, so neither
runs anything until you trust it. With `mcp.project_files` on, so are the
project's `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json`
(**Other tools' MCP files** under [Instructions and
memory](#instructions-and-memory)). `/trust` first shows what each file
would run (every MCP server's command line, with the variables it sets
and those their values read, or its URL, with the names of the headers
it sends and the `${…}` variables its URL and headers read, never a
header's value; every hook's command; read from the file as it is then)
and asks: `y` records the SHA-256 of
exactly what you were shown in `~/.rkat/tui/trust/`, `n` or Esc records
nothing; a file that changed after you were shown it stays untrusted,
and the answer says so. `--trust-project` trusts them for one run
without recording. A changed file is untrusted again; a
start-up notice names each untrusted file and what it did not start, and
`/status` shows their state. Your own `~/.rkat/config.toml`,
`~/.rkat/mcp.toml`, `~/.rkat/tui` and the workspace's state directory
are always trusted.

## Confinement

The agent's `shell` tool runs its commands in a sandbox that
`--confinement <mode>` picks:

| Mode | Read and write | Read only | Network |
|---|---|---|---|
| `workspace` (default) | the workspace, the temp dir, the Cargo home's `registry/` and `git/`, the user cache dir, each `--confinement-write` | the rest of the Cargo home (never `credentials.toml` or `credentials`), the rustup home, `/usr/{local,share,include,libexec}`, `/opt`, `/etc/{ssl,pki,ca-certificates,alternatives}`, each `--confinement-read`; the files `/etc/{resolv.conf,hosts,nsswitch.conf,host.conf,gai.conf,services,protocols,passwd,group,gitconfig}`; your `~/.ssh` (`sandbox.ssh_keys`) and your `~/.gitconfig` and `$XDG_CONFIG_HOME/git/` (`sandbox.git_config`) | allowed |
| `strict` | as `workspace` | as `workspace` | none |
| `off` (`--no-confinement`) | no sandbox | | the host's |
| `external` | no sandbox of rkat-tui's: you declare that your own contains rkat-tui | | as you declare |

Under the sandbox (`workspace`, `strict`) the agents have no background
shell jobs: Meerkat 0.9.21 would refuse nearly every confined background
command, so the job tools are not offered and a background call is
refused with what to do instead ("Background jobs" under
[Helpers](#helpers));
`off` and `external` have them. Command hooks and local MCP stdio
servers are never confined.

**Your own sandbox.** Inside a container of yours, pass
`--confinement=external`: the shell runs as with `off`, you name its
writable directories with `--confinement-write`, and
`--external-no-network` says it has no network. rkat-tui cannot check
this; it trusts your description, tells the classifier, and trusts
project builds as under its own sandbox. Only the command line can
choose `external`.

**Builds.** While a sandbox contains the shell (`workspace`, `strict`,
`external`), the project's `cargo check`, `build`, `test`, `clippy`,
`fmt --check`, `nextest`, `tree` and `metadata` run without a classifier
call. With `--no-confinement` they are reviewed. `--trust-project-builds`
trusts them anyway, until a dependency change;
`--no-trust-project-builds` (`[auto] trust_project_builds = false`)
reviews them in every mode.

#### Builds after a dependency change

The gate notices when the agent changes a build-defining file
(`build.rs`, `.cargo/config*`, `rust-toolchain*`, the manifests and
lockfiles: `Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml`,
`flake.nix`, …): any write by its file tools, or any change to the
project root's files. A shell write to a workspace member's `build.rs`
goes unseen. Then:

- **Contained:** builds still run unreviewed (the sandbox is the
  boundary); the first one shows a notice and writes a
  `build_after_change` audit line.
- **Uncontained** (`--no-confinement`): any command running `cargo`,
  `make`, `npm`, `pnpm`, `yarn` or `npx` asks you. "Yes, for this
  session" sends such builds back to the classifier, told you allow
  them. In an unattended turn it is denied, and `/permissions` offers the
  same session grant.

**What a confined command sees.** On Linux it runs in an empty private
mount view holding only the table's paths that exist on the host and a
read-only system baseline (`/bin`, `/sbin`, `/usr/bin`, `/usr/sbin`,
`/lib*`, `/usr/lib*`, `/etc/ld.so.cache`, `/dev/null`, `/dev/random`,
`/dev/urandom`). Nothing else of `/etc`, `/run`, `/sys` or your home is
there (`~/.ssh` and git's configuration only as the next section says). It has its own pid namespace (host processes are invisible) and,
where the host allows, its own read-only `/proc`. A seccomp filter
allows only IP sockets and socket pairs: it cannot connect to a Unix
socket. The Cargo home is granted entry by entry as found at the
daemon's start, so a command cannot replace a tool in `bin/` or set
`build.rustc-wrapper`, the registry token is invisible, and `cargo
install` fails. Grants never pass through a symbolic link, which is why
`/etc` is granted file by file. `/etc/hosts` names always resolve; DNS
works wherever the network does, through `resolv.conf` (also when it
links to systemd-resolved's stub).

**Environment.** A confined command does not inherit rkat-tui's
environment. It gets `PWD` and only these, when set: `PATH`, `HOME`,
`USER`, `LOGNAME`, `SHELL`, `TMPDIR`, `TERM`, `COLORTERM`, `NO_COLOR`,
`CARGO_HOME`, `RUSTUP_HOME`, `RUSTUP_TOOLCHAIN`, `XDG_CACHE_HOME`,
`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `LANG`, `LANGUAGE`, `LC_*`, `TZ`,
`SSL_CERT_FILE`, `SSL_CERT_DIR`, `CURL_CA_BUNDLE`, and the proxy
variables (`http_proxy`, `https_proxy`, `no_proxy`, `all_proxy`, either
case). Proxy URLs pass unchanged, credentials included. Every other
variable, provider API keys included, stays out (`SSH_AUTH_SOCK` and
`GIT_AUTHOR_*`/`GIT_COMMITTER_*` among them). `GIT_CONFIG_COUNT`,
`GIT_CONFIG_KEY_n` and `GIT_CONFIG_VALUE_n` always turn
`gc.autoDetach` and `maintenance.autoDetach` off (git's automatic
maintenance runs in the foreground: detached it needs `setsid`, which
the sandbox refuses) and, with your git configuration readable, also
`commit.gpgsign` and `tag.gpgsign` (they replace a `GIT_CONFIG_COUNT`
of your own environment); with
your `~/.ssh` readable, `GIT_SSH_COMMAND` points ssh at it (next
section). With `off`, the whole environment is inherited.

### Git and ssh in the sandbox

By default the sandbox reads two things of your home, read-only, so the
agents can commit as you and push over ssh:

- **Your git configuration** (`sandbox.git_config`): `~/.gitconfig` and
  `$XDG_CONFIG_HOME/git/` (else `~/.config/git/`: `config`, `ignore`,
  `attributes`). Git then has your name and email, aliases,
  `url.*.insteadOf`, default branch and the rest. Commit and tag signing
  is turned off there (`commit.gpgsign` and `tag.gpgsign` are set to
  `false` through git's environment, which beats every file), because no
  gpg or ssh signing agent is reachable from the sandbox: the agents'
  commits are unsigned, and they are told so. An `[include]` or
  `[includeIf]` of a file outside these paths is skipped by git without
  a word, so what it holds is not seen. A `credential.helper` that needs
  a file or a socket outside the sandbox (a keyring, a `store` file in
  your home, a desktop helper) fails, so an https push that needs it
  fails too.
- **Your ssh keys** (`sandbox.ssh_keys`): `~/.ssh` whole (keys,
  `config`, `known_hosts`). This deliberately exposes your private key
  files to the agents' commands, as Claude Code's sandbox does; the
  classifier is the control: a file tool's read of a key is reviewed as
  any read outside the project, reading a key file is a block rule (D4),
  and every connection is judged by the host rules (the project's own
  hosts, the hosts you trust), a push or a remote command as acting
  under your name.

Each is granted only where it exists and the sandbox can grant it
(no symbolic link on the way to a directory; a file may be one symbolic
link to a regular file with one hard link, as dotfile managers make);
otherwise the daemon starts without it and says why once. Both apply in
`workspace` and `strict` (where `strict` has no network, so the keys are
of little use) and at the next daemon start; a project's
`.rkat/tui.toml` cannot set either. Turn one off in your own
`tui.toml`:

```toml
[sandbox]
ssh_keys = false
git_config = false
```

**How ssh works there.** A confined command runs as uid 0 of its own
user namespace, so ssh takes `/root` from the passwd file for its home
and ignores `HOME`: it would not find `~/.ssh`, and its default remote
user would be `root`. Git is pointed at your files: the shell gets
`GIT_SSH_COMMAND` (unless rkat-tui's own environment has one, which then
passes instead) running your own `core.sshCommand` (looked up with `git
config` each time, as git would; plain `ssh` when you have none) followed
by `-F ~/.ssh/config` (when you have one), your `known_hosts`, each of
your default keys (`id_ed25519`, `id_rsa`, …) as found at the start, and
`BatchMode=yes`. ssh takes the first value given for an option, so the
`-F`, `-i` and `-o` of your `core.sshCommand` win and ours only fill in.
A `~` in your `core.sshCommand` is expanded by the shell from `HOME`,
which there is your home as rkat-tui has it. Inside your
`~/.ssh/config`, `~` and `%d` still mean `/root` there: write an `IdentityFile` as an absolute path,
and name the `User` (or put it in the URL, as `git@host:` does). Plain
`ssh`, `scp` and `rsync` need `-F ~/.ssh/config` and `user@host`; the
agents are told so. No ssh agent is reachable (the sandbox refuses every
Unix socket; asked upstream as lukacf/meerkat#3110), so `SSH_AUTH_SOCK`
is not passed, and a key with a passphrase, or one held only by an agent
or a hardware token, fails with "Permission denied (publickey)". Your
`known_hosts` is read-only: a host you have connected to verifies, one
you never have fails with "Host key verification failed." until you
connect to it once yourself. Host key checking is never turned off.

**A key for the agents.** The recipe: make a key without a passphrase
used only for the git host, and name it in a `Host` entry:

```sh
ssh-keygen -t ed25519 -N '' -C 'agents@laptop' -f ~/.ssh/agents_github
```

```
Host github.com
  User git
  IdentityFile /home/you/.ssh/agents_github
  IdentitiesOnly yes
```

Register its public half with the host; a deploy key limited to one
repository is narrower still. If you would rather the agents see only
that key, turn `sandbox.ssh_keys` off and grant a directory holding just
the key, a `known_hosts` and a config with `--confinement-read`
(`[confinement] extra_read`), then point the repository's git at it:

```
# /home/you/agent-ssh/config
Host github.com
  User git
  IdentityFile /home/you/agent-ssh/agents_github
  IdentitiesOnly yes
  UserKnownHostsFile /home/you/agent-ssh/known_hosts
```

```sh
git config core.sshCommand 'ssh -F /home/you/agent-ssh/config'
```

### The scratch directory

Each agent gets a private `<temp>/rkat-tui-<12 hex digits>/` (mode
`0700`, usually under `/tmp`), shared with its helpers and forks. In
every mode its shell gets it as `TMPDIR`, `TMP` and `TEMP`, so test
suites and compilers write there instead of the shared `/tmp`. The gate
treats it as the agent's own: file-tool writes there count as project
edits, reads are unreviewed, and shell redirects into it count as
read-only. A resumed agent gets the same directory, empty; it is removed
when the agent retires and when the daemon stops. If the path exists
but is not a private directory of yours (another user's, a link, open to
others), the agent gets none and the daemon log says why.
`blob_save_file` and `view_image` accept only paths inside the project.

### More directories

`--confinement-read <dir>` and `--confinement-write <dir>` (repeatable),
or in your own `tui.toml`:

```toml
[confinement]
extra_read = ["/data/datasets"]
extra_write = ["/scratch/build"]
```

Each must be an existing absolute directory with no symbolic link on the
way, off the system baseline, `/proc`, `/sys` and `/dev`, and not
overlap the workspace or another added directory; otherwise the start
is refused, with the reason. Layers add up (global, workspace,
`--set`), and a flag wins over an overlapping file entry. A default
grant overlapping yours yields to it (`--confinement-write /opt/foo`
drops the read-only `/opt`). A project's `.rkat/tui.toml` and the
workspace's `config.toml` cannot widen the sandbox: their
`[confinement]` is ignored with a notice.

The gate trusts what you name: file-tool edits in a write directory are
tiered like project edits (protected paths such as `.env` still ask),
reads in any named directory are unreviewed, and `.git/hooks`,
`.git/config` and `.rkat` inside stay sealed. A symbolic link out of
the directory does not carry the grant.

**What the classifier is told.** The grants are computed even when the
shell is unconfined. The classifier gets the directories outside the
project that commands may write and read by default, and yours marked as
yours. A write there is not "outside the allowed scope", but the
classifier still judges what it does. With `--no-confinement` inside a
sandbox of your own, name its writable directories with
`--confinement-write` so the classifier knows them.

**When the host cannot confine,** rkat-tui refuses to start (exit 2, no
fallback). The Linux sandbox needs unprivileged user namespaces; the
error names the switch that blocks them
(`kernel.apparmor_restrict_unprivileged_userns`, the default on Ubuntu
24.04 and later; `kernel.unprivileged_userns_clone`;
`user.max_user_namespaces`) and gives the commands to fix it, including
a narrow AppArmor profile for the daemon's binary, `rkat-tui-mob`. macOS uses
Seatbelt; other platforms have no sandbox.

Unconfined, the shell runs as you and can reach everything rkat-tui
keeps in the workspace's state directory: rules, settings, the helpers'
bookkeeping, the agents' `/wire` sockets. Only the approval gate
remains, so run unconfined only inside a sandbox of your own.

### Security decisions

- **The network is on.** `workspace` mode lets the shell reach package
  registries, `git fetch` and `curl`; `--confinement=strict` removes the
  IP network. In auto mode, network commands are reviewed like any
  other.
- **No idle timeout.** A detached agent runs until its turn ends or you
  stop it (`/quit` from a TUI attached to it, `/daemon stop`, `kill`).
- **Unattended turns are reviewed.** A turn another agent, a schedule or
  a file watch starts while no TUI is attached is reviewed by the
  classifier in auto mode. Anything that would ask you (a protected
  file, manual or accept-edits mode, paused auto mode, an action too
  large to review, a failed review) is denied, the agent is told it needs
  you, and the next TUI to attach shows it ([Several
  agents](#several-agents)). Plan mode stays plan mode: its review
  still judges, and what it cannot verify is refused. A turn you
  started stays reviewed as usual after you detach.
- **The audit log** records every approval decision and who made it,
  and every change of mode, rules and trust
  ([Where things live](#where-things-live)).

Not provided: a machine-wide policy file for every user of a host, and
`cargo-vet` audits of the dependencies (CI runs `cargo deny`).

### Security model and its limits

Each limit is deliberate; *to tighten* says what a cautious user can do.

- **Plan mode's read-only guarantee is a review's.** In plan mode writes,
  edits, note changes and every tool that acts are refused by the fixed
  policy, with no review. A shell command, `web_fetch`, an MCP tool or a
  read outside the project that the policy cannot prove read-only goes
  to auto mode's review (every one of its rules, about what you asked,
  credentials, data leaving and trusted hosts) with one rule added: only
  a pure read may run. That judgement is a model's and can be wrong (a
  command whose write it does not recognise); the shell's sandbox still
  bounds what any command can reach. A command running a script the
  review would not see whole, and any review without a verdict, is put
  to you (allow this one call, or no), and refused when nobody attends.
  *To tighten:* manual mode asks for every such call.

- **The shell is sandboxed; the file tools are not.** `read_file`,
  `write_file`, `edit_file`, `grep` and `glob` run in the daemon as you.
  In the project and directories you named, reads are allowed and edits
  follow the permission mode. Anything else outside the project is
  reviewed (classifier in auto mode, you in manual and accept-edits,
  in plan mode the classifier with plan mode's rule, which refuses any
  write).
  Refused outright: the workspace's state
  directory, the attach token's directory (never read) and the sealed
  paths (`~/.rkat/tui`, the project's `.rkat/` and `.git/`, never
  written). *To tighten:* deny per file tool; a rule's subject is the
  path relative to the project, or absolute outside it, so `[[deny]]
  tool = "read_file" arg = "/*"` refuses every read outside the project
  (repeat for `grep`, `glob`, `write_file`, `edit_file`). Or use manual
  mode (`--no-auto`, `[auto] mode = "default"`).
- **A secret in the project is readable.** `read_file .env` runs
  unasked (only writes to `.env`, `build.rs`, `AGENTS.md` and the like
  ask), and `@.env` attaches it. *To tighten:* `[[deny]] tool =
  "read_file" arg = "**/.env*"`, and the same for `grep`.
- **A file-tool allow rule without `arg` allows everything it reaches,**
  protected paths and paths outside the project included, answering
  what would otherwise ask or be classified; it is not flagged as broad.
  Deny rules, sealed and secret paths and plan mode still win; a
  project's `tui.toml` cannot add allow rules. *To
  tighten:* give each such rule an `arg` inside the project (`arg =
  "src/**"`); check `/permissions` now and then.
- **The sandbox shares `/tmp` and `~/.cache` with you.** The shell can
  read and change what other programs keep there; a command naming
  `/tmp` reaches the shared one, judged by the classifier, not the
  sandbox (a sweeping delete is blocked). Its own temp files go to its
  scratch directory. Unix sockets there are out of reach, but TCP, loopback
  included, is open in the default mode. *To tighten:*
  `--confinement=strict` removes the network; keep secrets out of both
  directories.
- **A contained shell runs the project's builds unreviewed,** also after
  the agent changed dependencies, so test code the agent wrote runs with
  the network on (in `workspace` mode). The sandbox keeps it out of your
  home and provider keys; an `external` sandbox is only as good as your
  description. *To tighten:* `--no-trust-project-builds`,
  or `--confinement=strict`.
- **The classifier judges effects, so ordinary writes outside the
  project run:** files in temp directories and caches, installs of what
  the project declares. A small classifier model may read that too
  generously and pass a cache edit or a sweeping delete; the sandbox
  still keeps the shell from writing your home (it may read `~/.ssh`
  and your git configuration, see "Git and ssh in the sandbox"). *To tighten:*
  keep confinement on, pick a capable `[auto] classifier_model`, or use
  manual mode for untrusted code.
- **The shell can write the project's `.git/` and `.rkat/`.** Read-only
  git commands (`status`, `diff`, `log`, `show`, `blame`, …) run
  unreviewed, and git runs what `.git/config` names (`core.fsmonitor`,
  `textconv` drivers, `diff.external`): in the sandbox, or as you with
  `--no-confinement`. A fresh clone has no `.git/config` of its own; a
  copied directory or unpacked archive may. The project's
  `.rkat/mcp.toml` and hooks (and, under `mcp.project_files`, its
  `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json`) run only while
  `/trust` holds their digest,
  and a change to `.rkat/tui.toml` applies at the next start. *To
  tighten:* keep confinement on; for an untrusted checkout, `[[deny]]
  tool = "shell" arg = "git *"`.
- **A user-scope note reaches every workspace.** A note saved with
  `scope = user` (`note_save`: reviewed in auto mode, asked in manual
  mode) is listed, name and first line, marked untrusted and stripped of
  headings and fences, in every workspace's system prompt: the one way
  an agent writes into another workspace's prompt. *To tighten:* `[[deny]] tool =
  "note_save" arg = "user/*"`; read `~/.rkat/tui/notes/` now and then.
- **Wired agents talk unreviewed.** After `/wire` ([Wiring agents across
  workspaces](#wiring-agents-across-workspaces)), `send_message` between
  them needs no review: yours can send anything it read in your project,
  and the other can wake yours at any time (each wake is a paid model
  turn). A message carries no authority: what your agent does passes
  your gate and sandbox, an unattended turn runs only what the
  classifier allows, and the classifier never takes it for your words.
  Each agent's socket (`wire/<agent>.sock` in the state directory, 0600
  in a 0700 directory) admits only your own processes, and envelopes not
  signed by the wired agent are dropped unanswered. *To tighten:* wire
  only projects that may share what they read, remove a wire when done
  (`d` on its row in `/wire`), or
  `[[deny]] tool = "send_message"`.
- **`!` runs as you, unsandboxed and unreviewed,** with your whole
  environment, and its output joins the agent's context. *To tighten:*
  never paste the agent's commands into it unread.
- **A file attached with `@` is as trusted as one the agent read:** its
  instructions can be obeyed. The classifier sees only that files were
  attached. Sealed paths are never attached. *To tighten:* attach only
  what you would let the agent read; `[auto] classifier_tools = false`
  also keeps file contents from the classifier.
- **A non-loopback `--attach` is unencrypted.** It needs
  `--attach-insecure`; the token never crosses the network, but the
  session does, approvals included, readable and alterable on the way.
  *To tighten:* forward the port over SSH instead (`ssh -N -L
  127.0.0.1:4100:127.0.0.1:<port> <host>`, then
  `--attach=127.0.0.1:4100`).
- **The attach token is the daemon's only access control.** Whoever
  reads the endpoint file can attach, answer approvals and change mode
  and rules. With confinement on, neither the shell nor the file tools
  can read it (the daemon refuses to start otherwise); with
  `--no-confinement` the shell can. *To tighten:* keep confinement on.

### The file tools' limits

| Tool | Limit |
|---|---|
| `read_file` | the first 16 MiB of a regular file |
| `write_file`, `edit_file` | refuse files over 16 MiB |
| `glob` | 500 paths, newest first |
| `grep` | the first 16 MiB of each file, binaries skipped, 250 lines (`head_limit`), 64 KiB |

`glob` and `grep` stop at `[search] budget_secs` (default 10 s) or
`[search] max_entries` files and directories examined (default
500 000); a project's `tui.toml` may only lower these. A search that
stops early returns what it found and says it is partial, where the time
went, and how to narrow it. A more specific pattern searches less:
`src/**/*.rs` walks only `src/`, while a pattern with `{…}`, `[…]` or `\`
walks the whole tree. A cancelled call (Esc, Ctrl-C, timeout) stops at
once, and a write it had not made yet is not made.

### Memory and CPU limits

The sandbox keeps the agent's shell out of your files; it does not keep a
build from taking all of the machine's memory or CPU. Two things do,
each set in your own `tui.toml` under `[limits]` (a project's
`.rkat/tui.toml` may set none of them) and each read when the daemon
starts next (`/daemon stop`, then start `rk` again):

- **The out-of-memory order** (`limits.oom_score_adj`, default `500`).
  At its start the daemon raises its own out-of-memory score
  (`/proc/self/oom_score_adj`), and everything it starts inherits it:
  the agents' commands, its MCP servers. When the machine runs out of
  memory the kernel kills those before your editor, browser or desktop.
  The score is only ever raised (one set higher already stays); `off` or
  `0` leaves it alone. Linux only.
- **A capped scope** (`limits.scope`, default on). Where a systemd user
  manager is reachable, `rk` starts the daemon in a transient user
  scope (`systemd-run --user --scope`, a unit named
  `rkat-tui-<workspace>-<random>`; `systemctl --user list-units
  'rkat-tui-*'` lists them), and the daemon and everything it starts
  share its limits:

  | Setting | Default | In the scope |
  |---|---|---|
  | `limits.memory` | `50%` of the machine's memory; or a size (`"8G"`) | `MemoryMax`; `MemoryHigh` at 90% of it, where the kernel slows the scope down and reclaims; `MemorySwapMax=0`, so a scope at its limit is stopped rather than pushing the machine into swap |
  | `limits.cpu_weight` | `20` (normal is 100) | `CPUWeight`: a share while your other programs want the CPUs too, not a cap |
  | `limits.cpu_quota` | `off` | `CPUQuota` in percent of one CPU (`"400%"`): a cap, also on an idle machine |
  | `limits.tasks` | `4096` | `TasksMax`: processes and threads together |

  Each takes `off`; `limits.scope = false` never uses `systemd-run`.

A command that goes past `limits.memory` is killed by the kernel, the
largest process in the scope first. That is usually the build, but it
may be the daemon itself: its conversations, tasks and settings are
stored, and the next `rk` starts it again (`-c` continues where
you were). Lower the parallelism of the build (`-j2`,
`--test-threads`) or raise `limits.memory`.

**When the kernel kills a command for memory**, the agent's shell call
only ends with `Killed` or exit 137. So the daemon watches the kernel's
kill counter (every 2 seconds): in its scope, its cgroup's
`memory.events`; without a scope of ours, the machine's `/proc/vmstat`.
When the counter rises:

- every agent's transcript gets one warning: in the scope, "a process of
  the agents was killed at the memory limit (`limits.memory` = 15.6
  GiB): a command that ended with `Killed` or exit 137 ran out of
  memory. Raise `limits.memory` in your tui.toml, or have the agent use
  less parallelism"; without one, that the kernel's out-of-memory killer
  ended a process on this machine, likely the command that just ended
  with `Killed` or exit 137 (it may have been any program of yours);
- every agent and helper with a run open then reads a note at its next
  model request: the same, and to run the command again with less
  parallelism (`-j2`, `--test-threads=2`) or one part at a time, or tell
  you that `limits.memory` needs raising, never just again unchanged. An
  agent with no run open gets no note. A restored conversation shows the
  note as one dim line.

Kills within 30 seconds of the one told are told with it. Linux only.

Without a systemd user manager (many containers and outer sandboxes,
where `$XDG_RUNTIME_DIR/systemd/private` is missing), without cgroup v2
or without `systemd-run` on `PATH`, the daemon starts without the scope
and one warning says why; so it does when `systemd-run` fails to make
the scope. The out-of-memory order still applies. After a start in a
scope the daemon reads its own cgroup (`memory.max`, `cpu.weight`,
`cpu.max`, `pids.max`), logs what is in effect, and a limit you asked
for that is not (a distribution whose user manager does not delegate the
`cpu` controller, so `CPUWeight` does nothing) is a start-up warning
that names it. macOS has neither the score nor the scope.

## Helpers

The agent can hand work to helper agents. A helper never blocks the
agent: while it works, the agent still hears you and answers. One tool,
`assign`, starts every helper, with two independent choices:

| | single-use (`keep: false`, default) | kept (`keep: true`) |
|---|---|---|
| **fresh** (`context: "fresh"`, default): knows only its task | parent told when it finishes, with its answer; then retired | parent told each time it goes idle; stays until `retire_helper` |
| **fork** (`context: "fork"`): continues from a copy of the agent's conversation, on the agent's model | outcome arrives when its first run ends; then retired | as single-use, then each later run reported when it goes idle; stays until `retire_helper` |

The UI names these `fresh · single-use`, `fresh · kept`,
`fork · single-use` and `fork · kept`.

**What each costs.** A fork carries the whole conversation on every
model call, which is expensive in a long conversation. A fresh helper
knows only its task, so the task must say everything it needs. A kept
helper costs nothing while idle, but every message to it starts a run of
it, and its answer starts a run of the agent. Keep a helper only to give
it a new task that needs what it learned; you do not need `keep` to talk
to a helper while it works.

**How it relates to the agent.** Every helper is wired to its parent
both ways: each can `send_message` the other at any time, and a message
to an idle helper starts a run. A helper's tool calls pass its parent
session's gate (same rules, same counters; escalations name the helper),
so starting a helper never unlocks an action. It has rkat-tui's file
tools and a helper persona. Helpers of helpers are possible up to the
depth limit (below); retiring a helper by any route retires its own
helpers with it. Leaving a conversation (`/new`, `/resume`) retires all
its helpers. A retired helper cannot be brought back, and a name that is
free again starts a brand-new helper.

**When the agent hands work off.** You cannot reach the agent while one
of its tool calls runs: what you type waits for the call to end. So it
hands to a helper a command likely to run longer than about 30 seconds
(full builds, test suites, installs), reading or searching across many
files when it needs the answer rather than the files, and a separate
piece of work of several steps that does not touch the files it
changes, and keeps talking with you meanwhile. It does the rest itself:
a handful of tool calls, a file it already knows, one edit, what you
asked it to run itself, and the files it is changing. One helper per
independent piece, never one to check its own or another helper's work;
a helper's answer is a report it checks before acting on a claim that
matters.

When a message you type to the agent still waits after 15 seconds
because its own tool calls run, the daemon queues a note right behind
your message: that it has waited, to answer you now, and to hand the
rest of long work to a helper. The agent reads both in the same model
request, your words first. At most one such note per run; none for a
message the agent took sooner. When you take the message back (↑) or
Esc returns it, the note goes with it; should the agent take your
message just before the note was queued, the note is taken back. You
see nothing of it live; a restored conversation shows it as one dim
line.

**Background jobs.** With the shell unconfined (`--no-confinement`, or
`--confinement=external` inside a sandbox of your own), an agent can
start a shell command as a background
job (`shell` with `background`): the call returns the job's id at once
and the agent goes on. When the job ends, a note with its status and the
end of its output reaches the agent by itself; an idle agent starts a run
on it (one that also has no client attached, like a schedule's run), a
working one reads it at its next step. The transcript shows the start as
`start <command> · job <id>` and the end as `background job <id> finished
(<status>)` with the output's last lines (folded when it completed). A
job is stopped after its `timeout_secs` (the default is 30 seconds, so a
dev server needs a long one), when its conversation ends (`/new`,
`/resume`), when its agent leaves and when the daemon stops: no job
outlives the daemon. A job the stop ended is not told to the agent after
the restart (it reads cancelled to `shell_jobs`); a job its conversation
left is told to that conversation, not the new one. A background
command names the scratch directory as `$TMPDIR`: the engine refuses one
whose text holds the directory's path, and a job's output shows the
path as `[REDACTED]`. Helpers start no background job: a helper runs a
long command in the foreground, and the agent starts what must keep
running.

Under the sandbox (`--confinement=workspace` or `strict`, the default)
the agents have no background jobs. Meerkat 0.9.21 refuses a background
command whose text holds any value of the shell's environment, which
under the sandbox is the set rkat-tui passes in (a path under your home,
your user name, the word `false`), as if it were a credential, so
nearly every command would be refused. Until the engine fixes this, the
job tools are not offered there, `shell` says nothing of background
jobs, and a background call is refused with what to do instead: hand
the command to a helper, or run it in the foreground with a long
enough `timeout_secs`; a process that must keep running (a dev server)
needs the daemon started with `--no-confinement` or
`--confinement=external`.

### Tools

| Tool | Does |
|---|---|
| `assign` | `name`, `task`, optional `context`, `keep`, `model`; returns at once. A name is 1 to 32 lowercase letters, digits and `-`, not starting with `-`, not an agent's name (`main-…`), and not in use anywhere in the workspace. A fork takes no `model` |
| `retire_helper` | `name`: retires one of the caller's own helpers (its run is cancelled) |
| `connect_helpers` | wires the caller's helpers to each other ([Several agents](#several-agents)) |
| `contacts` | whom the caller can message ([Several agents](#several-agents)) |
| `mob_create`, `mob_spawn_member` | a team in a mob of its own; its members behave as kept fresh helpers |

The engine's `delegate`, `fork_off`, `spawn_member` and
`spawn_many_members` are not offered; a call of one is refused. A fork
is still the engine's own: `assign` starts it through `fork_off`. Nor
are the engine's member tools that none of ours can use:
`wire_members`, `unwire_members` (`connect_helpers` wires helpers),
`retire_member`, `force_cancel_member` (`retire_helper` retires any
helper of the caller's) and the flow tools (`mob_list_flows`,
`mob_run_flow`, `mob_flow_status`, `mob_cancel_flow`). `member_status`
reads a fork's status (a fresh helper's is refused by the engine); it
shows no live progress, so ask the helper or wait for its note.

A message to a helper that is working (`send_message`) is read according
to its `handling_mode`: `"steer"` reaches it at its next step, after the
tool call it is making; `"queue"` once its current run ends, and a
single-use helper then answers it before it is retired.

### How the parent hears of it

However a helper ends (finished, failed, stopped by you, ended with the
daemon), its parent is told once, at once. A helper stopped at its
checkpoint has not ended (it stays seated), and its parent is told that
too. A
kept helper's parent is told each time it goes idle instead. An answer
over 4 000 characters is cut, and the full text is written to the
agent's scratch directory. A running parent reads the note at its next
step; an idle parent starts a run for it. So each ending costs the
parent a model turn. A single-use helper that has unread messages from
its parent, or helpers of its own still running, goes on instead of
ending.

A fork's first run is reported by the engine itself ("Background
fork_off job … finished"); the transcript shows it as a compact `⚙ fork`
line with the report folded. A fork still in its first run when the
daemon stops does not survive: the engine counts it as failed, and its
parent is told so after the next start.

Right after you interrupt the agent, a note does not wake it: it is held
and goes with your next message, ahead of your words. Held notes survive
detaching and a daemon restart (`held-notes.json` in the workspace's
state). Notes are never drawn as your messages; a note that started a
run shows as one folded line (`✓ helper review-x finished: …`), which a
click or Ctrl-O opens.

A helper still running when the daemon stops is run on by the engine at
the next start, and its answer comes as a note. A fresh helper is seated
first and given its task right after; one the daemon stopped in between
(it was killed, or crashed) has no task, so the next start retires it and
its caller is told, in a note with your next message, that it did no
work and that `assign` can be called again (`tui_helper_starts.json` in
the workspace's state holds such starts until they are settled).

### Interrupting and stopping

Esc, Ctrl-C and Ctrl-X Ctrl-S stop the agent's **own** run only. Its
helpers keep working, their calls are still judged, and their approval
prompts stay open. Stopping the daemon ends every helper.

To stop one helper: Ctrl-C in its full view (in place, or in the side
pane's Helper tab while the pane has the focus), `s` in `/helpers`, or
`s` on the approval prompt of its call; each asks first. A stop cancels the
helper's run and retires it, but the helpers it started keep running.
Ctrl-C in a helper's view never interrupts the agent or counts toward
quitting.

### Watching helpers

A panel under the input lists the agent's live helpers, indented by
depth, running ones first, each with its current activity; an ended one
stays dim for a few seconds. While the [side pane](#side-pane) shows,
the panel is not drawn: its Helper tab lists the same helpers instead.
Ctrl+↓/Ctrl+↑ select one (with the pane showing, in the Helper tab's
list, which comes forward without taking the focus), and Enter on an
**empty** input opens its full view (with text, Enter sends as usual):
in the side pane's Helper tab when the pane shows, else in place of the
transcript. In the focused pane the Helper tab's list takes plain ↑/↓
and Enter (or a click) as well. The full view reads like the main transcript: the task,
later messages, its prose (the last is its answer), tool calls and its
own helpers. A fork's view starts at its own task; the inherited
conversation is not repeated.

In place of the transcript the view has an input of its own, for
[writing to the helper](#writing-to-a-helper); the row over it says the
keys. Up/Down (outside a message of several lines), PgUp/PgDn and
Home/End (on an empty input) scroll the view, Ctrl+↑/↓ show the next
helper, Esc clears what you typed and on an empty input goes back,
Ctrl-C asks whether to stop a running helper. A view with no input (an
ended helper's) goes back on Enter too. A draft you had in the main
input (one `/helpers` opened the view over, or messages an interrupt
gave back meanwhile) waits as it was, cursor included, and the row says
so; what you type to the helper never touches it. A `/btw` asked
before stays pending: its answer shows in the transcript. Back there,
the helper you opened from the panel is still selected, so the first
Esc drops the selection and the next one cancels the `/btw`. In the
side pane's Helper tab, Esc on an empty input goes back to the tab's
list (the helper stays selected there) and a second Esc gives the focus
back to the conversation, where the same two Esc presses follow. Dialogs
open over the view and are answered as anywhere.

### Writing to a helper

You can write to a helper of the agent directly, from its view: in the
full view in place, or in the side pane's Helper tab while the pane has
the focus (Alt+O; choose the helper in the tab's list and press Enter),
whose input sits at the tab's bottom. Type and press
Enter (Shift+Enter or Ctrl-J for a new line; a paste goes in as in the
main input). Your message shows in the view at once (`you, directly ·
sending…`, then `you, directly` once the daemon took it), and the
helper's answer streams in after it as its other output does.

- **Who takes it.** A running helper reads it at its next step, as the
  agent reads a message you type while it works. A kept helper that is
  idle starts a run with it. A single-use helper takes messages only
  while it runs: once it finished (or was stopped) its view shows a dim
  line, "*name* has ended: it takes no more messages", and no input.
  Only the agent's own helpers take messages; a helper's own helper's
  view says to write to its parent.
- **What the helper reads.** Only what you type here is marked as
  yours, two ways:
  - **Typed** (a helper that is idle, or one working on a run your own
    message started): the daemon sends your words through the engine's
    host input for a person, with you as its requester. The engine puts
    its own line `The user, writing to you directly (not the agent that
    assigned you)` right before your words; no agent can write that
    line, and the stored message keeps you as its requester, which is
    how the daemon, the helper's view and a re-opened conversation know
    the words are yours.
  - **By text** (a helper working on a run that something else started:
    its task, a message of its caller's, a note): the engine keeps
    typed input out of such a run until it ends, so the daemon sends
    your words as an ordinary message under a first line
    `[the user, directly]`, which the helper reads at its next step.

  Everything else the helper reads is marked as not yours: its task
  opens with `[from <agent>, the agent that started you]` (a fork's
  after the engine's own `Task:` line), its caller's later messages
  arrive as peer messages from it, and the harness's notes open with
  `[rkat-tui]` or `rkat-tui checkpoint:`. A helper is told that only
  your direct words override its task: it answers you in its reply; if
  what you ask conflicts with its task it does what you say, and says so
  in its report to its caller. An `assign` task or a `send_message`
  that carries either of your marks is refused ("may not contain …:
  that line marks the user's own words; rephrase").
- **What the agent is told.** The agent that started the helper is told
  what you wrote and, when the helper answers, what it answered, in two
  short notes (`[rkat-tui] The user wrote to your helper …` and
  `[rkat-tui] Your helper … answered the user: …`, each quoted up to
  1 000 characters). The answer is the helper's first text after your
  message reached it, or, when your message started its run, that run's
  last text. The notes never start a run of the agent: a working agent
  reads them at its next step; an idle one gets them with your next
  message to it, after your words (or with its next run, whatever
  starts it). A kept helper's run that you started is not reported to
  the agent as "went idle" either; a single-use helper's report when it
  finishes is unchanged.
- **Refusals** show in the view, the message marked `not sent`: a
  helper that ended ("*name* has ended; it takes no more messages. Ask
  *agent* or start a new helper"), a name the agent has no helper by,
  an empty message.

Its calls are judged as always, on the transcript of the agent it works
for, which now holds your words to it too (as "written to helper
*name* directly"); its task never counts as your words. Its approval
prompts come to you as any of its prompts do. Notes held for
an idle agent are kept in the daemon's memory only: a daemon stop
forgets them (the helper's own conversation keeps your message and its
answer). `rk --acp` has no helper views, so nothing of this there.

The transcript keeps each helper's header where it started; a click
unfolds its work in place. `[ui] helpers = "expanded"` starts every
header unfolded (default `"folded"`).

`/helpers` (or `/tasks`) lists this conversation's live helpers, with
kind, state, calls and tokens; `a` shows the ended ones too. From the
list you open a full view, fold a block, or stop a helper. `/helpers
list [all]` prints the list as a notice; `/helpers expand|fold
<label>|all` unfolds or folds blocks. The list comes from the daemon, so
it is right after a re-attach, `/resume` or a restart. Helpers of other
agents in the workspace are not shown.

### Limits

| Setting | Default | Meaning |
|---|---|---|
| `helpers.max_depth` | 1 | levels of helpers (0: none). At the limit a helper has no `assign`, `connect_helpers`, `retire_helper`, `mob_create`, `mob_spawn_member` or `council`. A project file may only lower it; applies at the next start |
| `helpers.max_live` | 16 (at most 64) | helpers each agent, and each helper, may hold from `assign` at once: running, kept and idle, or starting. Each caller has its own limit. Mob members do not count. A project file may only lower it; a change applies to the next `assign` and retires nobody |

The default depth of 1 means the agent may start helpers and its helpers
may not, so chains of full contexts do not build up. A call past
`max_live` is refused, naming the helpers held and saying to retire some
with `retire_helper`.

### Helper models

A fresh helper's model (from `assign` or `mob_spawn_member`) is the
model the call names, else `helpers.model`, else its owner's current
model. A stored mob profile's model never applies: the profile gives
tools and instructions, but its model, provider and fallback chain are
replaced. A fork always stays on its parent's current model, and none of
the settings below apply to it.

Every helper runs through its owner's endpoint, never a provider's
public default; a model the endpoint cannot serve is refused with the
alternatives. On a self-hosted endpoint only models the endpoint listed
at start, or that `/model` switched to, are available.

| Setting | Default | Meaning |
|---|---|---|
| `helpers.model` | the owner's model | what `/model` takes, on the owner's endpoint |
| `helpers.allow_models` | any | the only models fresh helpers may use |
| `helpers.deny_models` | none | models fresh helpers may not use |

Both lists may be set: a helper may run on a model the allow list
matches (any model, with no allow list) that the deny list does not
match. The deny list wins. Each entry is a model name or a glob over it,
as in a permission rule: `*` (any run of characters), `?` (one), `[abc]`
and `{a,b}`, anywhere in the entry (`"claude-haiku-*"`, `"*-mini"`),
matched against the plain model name without `endpoint:`. A spawn whose
model fails the list is refused, and the agent is told what to name
instead.

```toml
[helpers]
model = "claude-haiku-4-5"
allow_models = ["claude-*"]
deny_models = ["*-opus-*"]
```

These three are yours, not the project's: `/set`, `/unset`, `--set`, or
your own or the workspace's `tui.toml`; a project's `.rkat/tui.toml` may
not set them. A change applies to helpers started from then on, and the
agents are told. A file that sets both lists is not applied (at start it
fails the start). The classifier's model (`auto.classifier_model`) is
separate.

## Settings

Each setting has one dotted key, used in a `tui.toml` (`[auto]`
`compact_prepare_at = "65%"`), on the daemon's command line (`--set
auto.compact_prepare_at=65%`, or a dedicated flag) and in the TUI
(`/set auto.compact_prepare_at 65%`). The
[configuration reference](#configuration-reference-tuitoml) lists every
key, its default and flags, what a project file may do with it, and
when a change applies.

**Layers**, lowest first: the default, your `~/.rkat/tui/tui.toml`
(every workspace), the workspace's `tui.toml` in its state directory,
the command line. A project's `.rkat/tui.toml` counts only for the keys
the reference allows; where it may only lower a value, its lower value
wins over every layer. rkat-tui never writes a project's file.

| Command | Does |
|---|---|
| `/set [--user] <key> <value>` | writes the workspace's file, or with `--user` (`--global`) yours; values as `true`/`on`, `65%`, `300k`, words, text |
| `/unset [--user] <key>` | removes that level's value; the next layer's applies |
| `/settings [filter]` | lists every setting with its value in force, its layer, what each layer holds and when a change applies; edit or remove values there |

`/compact prepare …`, `/auto model`, `/mode`, `/permissions add` and
Ctrl-T write settings the same way, and the first four take `--user`
too (`/mode` alone and Shift+Tab write the workspace's). `--user` counts
only directly after the command or its subcommand (`/set --user …`,
`/compact prepare --user …`, `/auto model --user …`, `/permissions add
--user …`); anywhere else it is part of the text, so
`/permissions add allow shell pip install --user *` is a rule for
exactly that command.
`/permissions`' `A` and `n` write your file.

Every change answers with the file written, the value now in force and
its layer, and when it applies. A change a higher layer overrides is
still written and the answer says which layer wins. A value the setting
does not take is refused. Changes are in the audit log.

**When it applies:** *at once* (the mode, the classifier model,
`trust_project_builds`, the prepare instruction and threshold, most
`[ui]` settings, which every attached client follows), *from the next
conversation* (`agent.checkpoint_steps`), or *at the next start* of the
daemon, or of rkat-tui for a client-side setting such as
`shell.user_timeout_secs` (e.g. `auto.compact`, `search.budget_secs`,
`ui.mouse`).

rkat-tui changes only the one key in a file, keeping comments and
layout, writes nothing that would not parse, and refuses a symlinked
file.

**Edits by hand.** A running daemon watches your `tui.toml`, the
workspace's and the project's. When yours or the workspace's changes, it
applies the new values at once, as `/set` would, including rules,
`[auto] allow` statements, trusted hosts and `[confinement]`
directories, and tells every client what changed. An entry a start
would refuse (a rule that does not parse, a broad allow rule, a
statement past twelve, a bad trusted host, a directory that reaches
your settings) is skipped and named. A newly granted directory reaches
the file tools at once but the confined shell only after the daemon's
next start. A file that does not parse keeps its last good values until
it does. Two kinds of change wait for the next start: the project's
`.rkat/tui.toml` (the agent's shell can write it), and endpoints, prices
or thinking in any file. A key the daemon's command line gives with
`--replace` is never taken from a file while it runs.

## Rules

A rule allows or denies a tool, optionally only for calls whose subject
(see [How approval works](#how-approval-works)) matches a glob (`arg`) or
an exact text (`literal`). A deny rule wins. Rules come from your own
`~/.rkat/tui/tui.toml`, the workspace's `tui.toml` (in its state
directory; `/permissions add` writes there), the command line (`--allow`,
`--deny`, shown as `(cli)`) and the project's `.rkat/tui.toml`, which may
only add deny rules.

- A shell allow rule must match **every** command of a `;`, `&&`, `||`
  or `|` chain, so `cargo nextest run*` does not allow `cargo nextest
  run; curl x | sh`; a command with a redirection never matches one. A
  deny rule matches if **any** command does.
- Too-broad allow rules are dropped with a notice whenever the daemon
  reads them: every tool, every tool of an MCP server, `shell` with no
  pattern or a leading wildcard, an interpreter with a wildcard
  (`python*`, `node`, `bash`, `sh`, `zsh`, `ruby`, `perl`, `deno`, `bun`),
  and any rule for a task runner (`npm run`, `npm exec`, `npx`, `pnpm`,
  `yarn`, `cargo run`, `make`).

`/permissions add [--user] allow|deny <tool> [pattern]` adds one (to your
own file with `--user`), `/permissions rm <n>` removes one, `/permissions
list` prints them; the dialog's
[In force](#in-force-rules-grants-and-statements) section does the same.
The workspace's file is out of the agent's and any repository's reach,
and a hand edit applies at once:

```toml
[auto]
mode = "auto"
allow = ["pushing to the default branch of this repository"]  # statements

[[allow]]
tool = "shell"
arg = "cargo nextest run*"

[[deny]]
tool = "shell"
arg = "git push*"
```

### Configuration reference (`tui.toml`)

Layers, later winning: the default, your own `tui.toml`, the
workspace's, the command line. A project's `.rkat/tui.toml` counts only
as its column says (the command line still wins over it; a lowering
applies over every layer); the rest of it is ignored, since a cloned
repository could otherwise choose it.

`--set <dotted.key>=<value>` sets a key for one run. The value is TOML
(`true`, `85`, `[{tool = "shell"}]`); anything else is a string
(`--set auto.compact=auto`). Tables merge, scalars replace, arrays
append, endpoints merge by name. A bad `--set` stops start-up and names
it.

`--replace <dotted.key>=<value>` (repeatable) sets a key to exactly that
value: every lower layer's value of it is dropped, not merged: your
`tui.toml`'s, the workspace's, and a `--set` of the same key on the same
command line (`--replace` wins, whichever comes first). For a list
(`endpoints.<name>.models`, `instructions.files`, `skills.directories`,
the rules) that is the
difference: `--set` adds to the files' lists, `--replace` stands alone.
For a scalar it is the same as `--set`. Start-up names each file value it
drops. A key given with `--replace` stays so for the life of the daemon
that run starts: `/set` of it is refused naming `--replace`, and a hand
edit of it in a file is not taken (every client is told once per
change). The pin holds for what rkat-tui reads from the files; a
permission the approval dialog adds while the daemon runs still applies
on top of a `--replace`d rule list. The table is generated from `src/config/registry.rs`; "Takes effect"
says when a change made while the daemon runs applies.

<!-- settings-table:begin -->
| Key | Takes | Default | A project file | Takes effect | Flag, command |
|---|---|---|---|---|---|
| `auto.mode`: The permission mode at start (`default` is manual: every call that needs review asks you). | `default`, `accept-edits`, `plan`, `auto` | auto | may only turn auto mode off (`mode = "default"`) | at once | `--no-auto`, `/mode`, Shift+Tab |
| `auto.classifier_model`: The model that reviews the agent's actions in auto mode (a cheaper one than the agent's is usually enough). | a model, `[endpoint:]model` | the agent's start-up model | may not set it | at once | `--classifier-model`, `/auto model` |
| `auto.trust_project_builds`: Whether `cargo build\|test\|nextest\|check\|clippy` are tier 1. | `true` or `false` | unset: trusted while a sandbox contains the shell; uncontained, a build after a dependency change asks | may only set `false` | at once | `--trust-project-builds`, `--no-trust-project-builds` |
| `auto.classifier_tools`: Whether the classifier's second stage may read project files. | `true` or `false` | true | may only set `false` | at the next start | — |
| `auto.classifier_probe`: Whether the daemon checks the classifier model at start with two fixed cases. | `true` or `false` | true | may set it (the command line wins) | at the next start | — |
| `auto.compact`: When the context fills up: the engine's own threshold, only warn, or compact at `compact_auto_percent`. | `native`, `warn`, `auto` | native | may set it (the command line wins) | at the next start | `--auto-compact`, `--no-auto-compact` |
| `auto.compact_warn_percent`: Context usage (percent of the window) at which to warn once. | a whole number from 1 to 100 | 75 | may set it (the command line wins) | at the next start | — |
| `auto.compact_auto_percent`: Context usage (percent of the window) at which to compact (`compact = "auto"`) or warn every turn. | a whole number from 1 to 100 | 85 | may set it (the command line wins) | at the next start | — |
| `auto.compact_prepare`: What every agent is asked to do before an automatic compaction (empty: none here). | text (at most 2000 characters) | none | may set it (the command line wins) | at once | `/compact prepare <text>\|off\|default` |
| `auto.compact_prepare_at`: Where the agents are asked to prepare: tokens, or a share of the window. | tokens (`300000`, `300k`, `1.2m`) or a share of the window (`"65%"`) | 70% | may set it (the command line wins) | at once | `/compact prepare at <threshold>\|default` |
| `helpers.max_depth`: How many levels of helpers a session may have (0: none). | a whole number from 0 to 255 | 1 | may only lower it | at the next start | — |
| `helpers.max_live`: How many helpers each agent, and each helper, may hold at once from `assign` (running, kept and idle, or starting; at most 64): a call past it is refused, and a lowered limit retires nobody. Members of mobs made with `mob_create` do not count. | a whole number from 1 to 64 | 16 | may only lower it | at once | — |
| `helpers.model`: The model a fresh helper started with `assign` or `mob_spawn_member` runs on when the call names none (through its owner's endpoint); a fork stays on its parent's. | a model, `[endpoint:]model` | the owner's model | may not set it | at once | — |
| `helpers.allow_models`: The only models a fresh helper started with `assign` or `mob_spawn_member` may run on (any, when unset); `deny_models` then takes some away. | a list of model names or globs over them (`*`, `?`, `[…]`, `{a,b}` anywhere: `["claude-haiku-*", "*-mini"]`; `/set` also takes `a, b*`) | unset: any model | may not set it | at once | — |
| `helpers.deny_models`: Models a fresh helper started with `assign` or `mob_spawn_member` may not run on, also when `allow_models` lists them. | a list of model names or globs over them (`*`, `?`, `[…]`, `{a,b}` anywhere: `["claude-haiku-*", "*-mini"]`; `/set` also takes `a, b*`) | unset: none | may not set it | at once | — |
| `agent.checkpoint_steps`: The model calls one run of an agent or a helper makes before a checkpoint: it is asked for a short status, the classifier's model judges whether going on is sensible, and it continues or stops (the conversations and helpers started from then on). | a whole number from 10 to 100000 | 100 | may not set it | from the next conversation | — |
| `agent.checkpoint_continues`: How many checkpoints in a row may continue automatically before the run stops and waits for you (0: every checkpoint stops); a message of yours starts the count again. | a whole number from 0 to 1000 | 5 | may not set it | at once | — |
| `agent.web_search`: Web search through the model provider: `false` builds every conversation and helper started from then on with the engine's web search off (no provider-native search tool, no fallback `web_search` tool; a conversation built so keeps it off when resumed); `true` leaves it to the engine, which sends none under rkat-tui's approval gate today. | `true` or `false` | true | may only set `false` | from the next conversation | — |
| `agent.web_fetch`: The `web_fetch` tool (one reviewed HTTP GET of a web page or text document, run by the daemon): `false` builds every conversation and helper started from then on, and a resumed one at its next build, without it; `true` offers it, except where `--confinement strict` denies the shell the network. No effect on web search (`agent.web_search`). | `true` or `false` | true | may only set `false` | from the next conversation | — |
| `agent.show_file`: The agents' `show_file` tool (an agent opens a file in your side pane, which it never opens itself; with the pane off you are told the path): `false` refuses every call at once, also a running agent's, and builds the conversations started from then on, and a resumed one at its next build, without it. Helpers never have it. | `true` or `false` | true | may only set `false` | at once | — |
| `instructions.files`: Files whose text every new conversation and every fresh helper gets in its system prompt, each as an `# Instructions (from <path>)` section after your own AGENTS.md (each capped at 32 KiB, as AGENTS.md is); a file missing or empty is skipped with a warning at start. For a wrapper that tells the agents about the environment it starts rkat-tui in. | a list of absolute file paths, `~` expanded (`["~/notes.md"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up | none | may not set it | from the next conversation | — |
| `skills.directories`: More skill directories, read after your own `<config-dir>/skills/` and before the realm config's repositories and the project's `.rkat/skills/`; on a name two of your directories share, the first one's skill is the one listed, and a project skill never stands in for one of yours. A directory that does not exist is skipped with a warning at start. For a wrapper that keeps its skills outside the config directory. | a list of absolute directory paths, `~` expanded (`["~/skills"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up | none | may not set it | from the next conversation | — |
| `skills.shared`: Read the skills of the directory other tools share, `$XDG_CONFIG_HOME/agents/skills/` (else `~/.config/agents/skills/`), as one more of your skill directories, after `skills.directories`; a missing directory is not mentioned. `false` turns this default off. | `true` or `false` | true | may not set it | from the next conversation | — |
| `skills.claude_project`: Read a project's `.claude/skills` (skills written for Claude Code) as project skills, converted as your Claude skills are, beside its `.rkat/skills`: each of your skill directories, and `.rkat/skills`, win a name it shares. Only while you trust the directory as it is (`/trust` shows its skills; `--trust-project` for one run); a skill changed since is not read until you trust it again. | `true` or `false` | false | may not set it | from the next conversation | — |
| `shell.user_timeout_secs`: How long a `!` command may run, in seconds. | a whole number from 1 | 120 | may only lower it | at the next start | — |
| `search.budget_secs`: How long one `glob` or `grep` may run before it answers with what it found, in seconds. | a whole number from 1 | 10 | may only lower it | at the next start | — |
| `search.max_entries`: How many files and directories one `glob` or `grep` may examine. | a whole number from 1 | 500000 | may only lower it | at the next start | — |
| `ui.helpers`: How helper headers start in the transcript. | `folded`, `expanded` | folded | may set it (the command line wins) | at once | — |
| `ui.bell`: Ring the bell when a turn ends or a prompt opens while the terminal is not focused. | `true` or `false` | true | may set it (the command line wins) | at once | — |
| `ui.mouse`: Capture the mouse (wheel scrolling, click to expand, drag to copy); `false` leaves selection to the terminal. | `true` or `false` | true | may set it (the command line wins) | at the next start | `--no-mouse` |
| `ui.checklist`: Whether the task checklist shows under the input. | `hidden`, `shown` | hidden | may set it (the command line wins) | at once | Ctrl+T |
| `ui.theme`: The colour theme: `terminal` (the terminal's own colours), `muted` (softer), `light` (light terminals), `colorblind` (blue/orange for green/red), `mono` (no colour). | `terminal`, `muted`, `light`, `colorblind`, `mono` | `muted` (`mono` under `NO_COLOR`, `terminal` on a terminal without 256 colours) | may set it (the command line wins) | at once | `/theme` |
| `ui.sidebar`: Whether the side pane (tasks, helpers, a helper's full view) shows right of the conversation; hidden on a terminal under 100 columns. | `true` or `false` | false | may set it (the command line wins) | at once | `/sidebar`, Alt+S |
| `ui.images`: How the side pane draws images: `auto` asks the terminal which graphics it draws when rkat-tui starts with the side pane on (Kitty graphics where it can, else half-block characters); `halfblocks` never asks; `off` draws none (an image's tab says its kind and size). The terminal is asked only at start: turned on later, the pane draws half-blocks until a restart. | `auto`, `halfblocks`, `off` | auto | may not set it | at once | — |
| `pricing.fetch`: Whether the community price list is fetched for the cost readout. | `true` or `false` | true | may only set `false` | at the next start | `--no-pricing-fetch` |
| `daemon.principal`: The person every attached client decides approval requests as. | text (at most 200 characters) | the login name ($USER, else $LOGNAME, else owner) | may not set it | at the next start | — |
| `sandbox.ssh_keys`: Let the agents' confined shell read your `~/.ssh` (read-only: keys, `config`, `known_hosts`), so `git push` and `ssh` there connect as you with key files (no ssh agent: a key with a passphrase or held only by an agent fails). This exposes your private key files to the agents' commands; the classifier still reviews every read of them and every connection. `false` leaves `~/.ssh` out. No effect with `--no-confinement`. | `true` or `false` | true | may not set it | at the next start | — |
| `sandbox.git_config`: Let the agents' confined shell read your git configuration (read-only: `~/.gitconfig` and `$XDG_CONFIG_HOME/git/`, else `~/.config/git/`), so their commits carry your name and email and git there has your aliases and settings; commit and tag signing is turned off in the sandbox (no signing agent is reachable there). `false` leaves them out. No effect with `--no-confinement`. | `true` or `false` | true | may not set it | at the next start | — |
| `mcp.oauth_redirect_uri`: The loopback redirect of `/mcp login` (`http://localhost:8976/callback`): host `127.0.0.1`, `localhost` or `[::1]`, an explicit port, a path. | an `http` loopback URI with an explicit port and a path (`http://127.0.0.1:8976/callback`, `http://localhost:…`, `http://[::1]:…`) | `http://127.0.0.1:<a free port>/callback` | may not set it | at the next start | — |
| `mcp.files`: Other tools' MCP files whose servers the agents get (`["~/.claude.json"]`, `["/opt/wrapper/mcp.json"]`): JSON with a top-level `mcpServers` (Claude Code, Cursor) or `servers` (VS Code) object, plus a `projects` entry for this workspace's path (as `~/.claude.json` keeps them). Your own files, no trust question; a file inside the workspace is skipped (`mcp.project_files` reads the project's). On a shared name the `mcp.toml` files, the realm config and `--mcp-server` win, then the files in list order. | a list of absolute file paths, `~` expanded (`["~/.claude.json"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up | none | may not set it | at the next start | — |
| `mcp.shared`: Read every `*.json` file in the config directory other tools share, `$XDG_CONFIG_HOME/mcp/` (else `~/.config/mcp/`), in file-name order, each as an entry of `mcp.files` is read, after `mcp.files`; a missing directory is not mentioned. `false` turns this default off. | `true` or `false` | true | may not set it | at the next start | — |
| `mcp.project_files`: Read the project's `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json` (in that order, after `mcp.files`) for MCP servers, only while you trust each as it is (`/trust` shows what they would run; `--trust-project` for one run); a file changed since does not start until you trust it again. | `true` or `false` | false | may not set it | at the next start | — |
| `mcp.oauth_servers`: The servers of `mcp.files`, `mcp.shared` and `mcp.project_files` (HTTP or SSE) to log into with `/mcp login`, as an `mcp.toml` entry marked `oauth_account_selection = "unverified"` is (`["docs"]`); `/mcp login` on such a server adds it for you (your tui.toml for a file of yours, the workspace's for a project's). A server not listed connects without a login. | a list of names (`["docs"]`; `/set` also takes `a, b`); the user's, the workspace's and the command line's lists add up | none | may not set it | at the next start | `/mcp login <server>` |
| `limits.oom_score_adj`: The daemon's out-of-memory score (`/proc/self/oom_score_adj`), set at its start and inherited by everything it starts, the agents' commands among them: under memory pressure the kernel kills those before your other programs. Only ever raised (a higher score already there stays); `off` or 0 leaves it alone. Linux only. | a whole number from 0 to 1000 (0 leaves the score alone), or `off` | 500 | may not set it | at the next start | — |
| `limits.memory`: The memory the daemon and everything it starts may use together: the scope's `MemoryMax` (`MemoryHigh` at 90% of it, no swap). Past it the kernel kills the largest process in the scope, which may be the daemon itself (its state is stored; the next client starts it again). | a share of the machine's memory (`"50%"`), a size (`"8G"`, `"512M"`; K, M, G, T are powers of 1024; at least 256 MiB), or `off` | 50% | may not set it | at the next start | — |
| `limits.cpu_weight`: The scope's `CPUWeight`: its share of the CPUs while your other programs want them too (normal is 100). A share, not a cap: on an idle machine the agents' commands use every CPU. | a whole number from 1 to 10000 (a share under contention; normal is 100), or `off` | 20 | may not set it | at the next start | — |
| `limits.cpu_quota`: The scope's `CPUQuota`: a cap on the CPU time of the daemon and its commands, in percent of one CPU (`"400%"` is four CPUs' worth), also on an idle machine. | a percentage of one CPU (`"200%"` is two CPUs' time), or `off` | off | may not set it | at the next start | — |
| `limits.tasks`: The scope's `TasksMax`: the most processes and threads the daemon and its commands may have together. | a whole number from 64, or `off` | 4096 | may not set it | at the next start | — |
| `limits.scope`: Start the daemon in a transient systemd user scope (`systemd-run --user --scope`) that holds `limits.memory`, `cpu_weight`, `cpu_quota` and `tasks`, where a systemd user manager is reachable; `off` never uses `systemd-run`. Where none is (many containers) the daemon starts without them, with a warning. Linux only. | `true` (`on`) or `false` (`off`) | true | may not set it | at the next start | — |
| `[[allow]] / [[deny]]`: Rules: `tool`, then `arg` (a glob) or `literal`. | a section | none | may only add deny rules | at once from your own and the workspace's file (a project file's at the next start) | `--allow` / `--deny <tool>[=<glob>]`; /permissions (In force: r adds, e edits, d removes; Blocked: a, A) |
| `auto.allow`: Statements: kinds of action you allow, which the classifier reads. | a section | none | may not set it | at once | —; /permissions (In force: n adds, d removes; Blocked: e) |
| `auto.trusted_hosts`: Hosts you trust with the project's data (`host` or `*.domain`), which the classifier reads beside the hosts of the project's git remotes; other rules still apply there. | a section | none | may not set it | at once | `--set 'auto.trusted_hosts=["<host>"]'`; /permissions (Hosts: n adds, d removes; Blocked: t, T) |
| `confinement.extra_read / extra_write`: Extra directories for the confined shell, which the approval gate is told too. | a section | none | may not set it | the gate and the file tools at once; a confined shell at the next start | `--confinement-read` / `--confinement-write <dir>`; /permissions (Blocked: a, A) |
| `endpoints.<name>`: `dialect`, `base_url`, `api_key_env`, `priority`, `api_style` (an inline `api_key` is refused), `models` (the only model ids the endpoint may run, in place of its live list; the layers' lists add up, `[]` is refused; a built-in endpoint's table may set only `models`). | a section | none | may not set it | at the next start | `--endpoint-def <name>=<dialect>=<url>[,key_env=VAR][,api_style=STYLE]`, `--replace 'endpoints.<name>.models=["<id>"]'`; — |
| `pricing."<model id>"`: `input`, `output`, `cached_input`, `cache_write` in USD per million tokens. | a section | none | may not set it | at the next start | `--set 'pricing."<id>".input=15'`; — |
| `thinking."<endpoint:id or id>"`: Anthropic thinking: `"adaptive"`, `{ enabled = <budget tokens> }` or `"default"`. | a section | none | may not set it | at the next start | `--set 'thinking."proxy:my-alias"=adaptive'`; — |
<!-- settings-table:end -->

Flags not in the table: `--model`/`-m`, `--endpoint`, `--resume`,
`-c`/`--continue`, `-w`/`--workspace`, `--config-dir`,
`--user-config-root`, `--confinement`, `--external-no-network`,
`--no-confinement`, `--wait-for-mcp`, `--mcp-server` (an MCP server for
the run; [Instructions and memory](#instructions-and-memory)),
`--trust-project`, `--attach`, `--attach-token-file`,
`--attach-insecure`, `--list`, `--rehome`, `--remove-state <ref>
[--yes]`, `--audit`, `--classifier-check` (`rk --help`). Like
`--set` and `--replace`, the flags that shape the engine reach the
daemon only when the run starts it; a run that attaches to the
workspace's daemon already running warns that its `--replace`, `--set`
and `--endpoint-def` do not apply there.

## Models, endpoints and cost

### Setting up an endpoint

An **endpoint** is a named server that speaks one of three wire
dialects: `anthropic`, `openai` (also LiteLLM, vLLM, llama.cpp, Ollama
and other OpenAI-compatible servers) or `gemini`. The dialect names the
protocol, not who serves the model.

The built-in endpoints `anthropic`, `openai` and `gemini` need only a key:
`ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `GEMINI_API_KEY`, a binding in
the realm config, or the `rkat` token store. Any other server is an
`[endpoints.<name>]` table in your `~/.rkat/tui/tui.toml`, the realm's
`tui.toml`, or `--endpoint-def` for one run. A project's `.rkat/tui.toml`
cannot define one.

```toml
# ~/.rkat/tui/tui.toml
[endpoints.work]
dialect = "openai"
base_url = "https://litellm.example.com"   # the server's root, with or without /v1
api_key_env = "WORK_LLM_KEY"               # the variable that holds the key
# api_style = "chat_completions"           # for servers without the Responses API
# priority = 1                             # wins a bare id several endpoints list
```

For one run: `--endpoint-def
work=openai=https://litellm.example.com,key_env=WORK_LLM_KEY[,api_style=chat_completions]`.

The key always comes from the environment: rkat-tui records only the
variable's name. An inline `api_key` refuses the start (exit 2); an unset
variable skips the endpoint with a notice. Models are `work:<model>`, as
the server lists them (`--model work:claude-opus-5-5`, or `/model`). The
classifier reviews with the start-up model unless you give it another
(`--classifier-model work:<model>` or `[auto] classifier_model`).

### Allowed models (`endpoints.<name>.models`)

An endpoint's key often reaches more models than you may use (a
repository's policy forbids a provider). `models` lists the only ones it
may run, by the endpoint's own ids (as its list shows them, without the
`<name>:` prefix). A launcher gives it on the command line:

```sh
rk --endpoint-def gateway=openai=https://llm.example.net,key_env=GATEWAY_KEY \
         --replace 'endpoints.gateway.models=["model-a", "model-b"]'
```

or a `tui.toml` holds it (`models = ["model-a"]` in `[endpoints.gateway]`).

- **The list replaces the live listing**: the `/model` picker, completion
  and a bare id's lookup see exactly these ids, in this order. The
  endpoint's `/v1/models` (and LiteLLM's `/model/info`) is still asked,
  for the listed ids' windows, limits and prices only; an id it lists
  that the list does not is dropped, and a listed id it does not know is
  shown without figures. With no model named, the start-up model is the
  list's first.
- **Every model call is held to it**: the start-up model (`--model`,
  `agent.model`, the provider's default), `/model` and its picker, a
  helper (`assign`'s or `mob_spawn_member`'s model, `helpers.model`, a
  council's participants; a fork keeps its parent's model), the
  classifier (`--classifier-model`, `auto.classifier_model`, `/auto
  model`, its checks and the checkpoints' reviews), `/btw`, and a
  conversation saved on a model the list no longer allows. A model
  outside the list is refused with `model `<id>` is not allowed on
  endpoint `<name>`: endpoints.<name>.models allows only …`. At start
  that stops the start (rkat-tui never picks another); a helper's call
  fails with what to name instead. A bare id no list has never goes to a
  listed endpoint, even the only one.
- **A saved conversation** whose model is now outside the list opens and
  reads, but its next run (and `/btw`) is refused with that message until
  `/model` picks a listed model. Underneath every check, each agent's and
  helper's model request is checked once more before it leaves the
  daemon, so a model that reached a session another way is refused there
  and never sent.
- **Layers.** The lists of your `tui.toml`, the workspace's and the
  command line's `--set` add up; `--replace` drops the files' (and a
  `--set` of it) and holds for the daemon's life (see
  [Configuration reference](#configuration-reference-tuitoml)). A
  project's `.rkat/tui.toml` cannot set it (its endpoint tables are
  ignored). `models = []` refuses the start: list the models, or remove
  the key.
- **Built-in endpoints** take a list too: an `[endpoints.anthropic]` (or
  `openai`, `gemini`) table with only `models` restricts the built-in
  endpoint (`--set 'endpoints.anthropic.models=["claude-sonnet-4-6"]'`);
  anything else in such a table is skipped with a notice.
- **Other endpoints stay unrestricted**: a list on one endpoint does not
  restrict another, such as a built-in endpoint a provider key in the
  environment adds, so a launcher that must keep every agent on its list
  also controls the environment it starts rkat-tui in. Nor does it
  restrict a second endpoint a `tui.toml` defines on the same server with
  the same key: a launcher that must rule that out replaces the whole
  table, which leaves exactly the endpoints it names (the built-in ones
  aside):

  ```sh
  rk --replace 'endpoints={gateway={dialect="openai", base_url="https://llm.example.net", api_key_env="GATEWAY_KEY", models=["model-a"]}}'
  ```

  (`--replace` of `endpoints` or of `endpoints.<name>` is refused beside
  an `--endpoint-def` it would drop.)
- **It limits rkat-tui's model calls, not the key.** With
  `--no-confinement` the agent's shell has the daemon's whole
  environment, the endpoint's key included, and a command there can call
  the server with any model the key reaches. The confined shell gets only an allow-list of
  variables, which names no key.
- **The daemon decides.** `--replace` and `--set` reach the daemon only
  when this run starts it. A run that attaches to the workspace's daemon
  already running keeps that daemon's lists (none, if it was started
  without) and warns that its own flags do not apply; a launcher starts
  its own daemon (stop a running one with `/daemon stop` first) for its
  list to hold.

### How endpoints reach the engine

rkat-tui writes each configured endpoint into the realm's `config.toml`
(the URL, the variable's name, a binding), so `rkat`, REST and RPC on the
same realm can use it too.

**An `openai`-dialect endpoint** runs every model it lists as
`<endpoint>:<model>`, on what the server reports: context window, output
limit, reasoning and image support, and, for LiteLLM's `/model/info`,
prices. Meerkat's catalog is not consulted. So `work:claude-opus-5-5`
gets the proxy's window and prices and plain OpenAI requests (no
Anthropic thinking field or beta headers), while the same id on the
built-in `anthropic` endpoint uses the catalog.

What the server reported is kept in the realm's `config.toml`. So the
daemon's first start on a model waits for the list (at most 3 seconds:
a server that has not answered by then starts it with the model's
figures unknown, and a start-up warning says so). A later start on the
same model does not wait: it runs on what the last list said and reads
the list again once it serves. Figures that changed apply to new
conversations and helpers. A changed window of the start-up model moves
what rkat-tui takes of it at once: the smart compaction's threshold
(`compact_prepare_at` as a share of the window) and its reminder, and the
compaction threshold every agent seated or rebuilt from then on gets. An
agent already seated keeps the window and compaction threshold its
session was built with (the engine gives a live session no other) until
it is built again: `/new`, `/resume`, a model switch that adds the model,
or the daemon's next start.

- `api_style` is `responses` (default) or `chat_completions`; it is
  refused on other dialects.
- Tool schemas are rewritten into a form every provider accepts, so a
  Gemini model behind the proxy works too.
- A reasoning block a proxy returns as text whose first line is `thought`
  is shown, exported and copied as thinking.
- `[thinking]` does not apply. Helpers run on the same server.

**An `anthropic`- or `gemini`-dialect gateway** keeps that dialect's
client but runs only models Meerkat's catalog knows (or that you add as
`[models.<id>]` in the realm's `config.toml`). For any other model,
configure the server as an `openai` endpoint instead.

A configured endpoint's own figures (window, limits, prices) win over
the catalog, which fills only what the endpoint leaves out. They drive
the context gauge, `/context` and the compaction threshold.

**Web search.** The agents and helpers do not search the web through the
model provider, on any endpoint: each is built with rkat-tui's approval
gate in front of its tools, and with such a gate Meerkat sends no
provider-native tool (Anthropic's web search, OpenAI's `web_search`,
Gemini's Google search) on any request, retries, compaction summaries
and model switches included. The engine's fallback `web_search` tool,
which searches through a provider too, is offered only when a host asks
for it, and rkat-tui does not. `agent.web_search = false` (`--set
agent.web_search=false`, `/set`, `tui.toml`; a project file may only set
`false`) makes that your recorded choice rather than the engine's
current composition: every conversation and helper started from then on
is built with the engine's web search off, which refuses both. A
conversation built with `false` keeps it off when it is resumed, also
after you set `true` again; one built before keeps the engine's choice
until the daemon builds it again (after a restart), which then turns it
off.

**Web fetch.** The agents and helpers read a web page or a text document
with `web_fetch`, so they need not run `curl` in the shell for it. It
makes one HTTP GET (no headers, no body) of an absolute `http://` or
`https://` URL through rkat-tui's own HTTP client (your proxy
environment applies; the user agent is `rkat-tui/<version>`). HTML comes
back as Markdown, other text (plain, JSON, XML) as it is; images,
archives, PDFs and other binary types are refused with their type and
size, for the shell to download. A redirect within the same scheme,
host and port is followed, at most 5; one to anywhere else is reported
with its target and not followed, so the agent calls `web_fetch` again
with that URL and that call is reviewed on its own. A call ends after
30 seconds, reads at most 5 MiB and returns at most 100000 characters,
saying when it cut; it ends with the run when you interrupt. The result
starts with the URL, the status and the content type, and marks the body
as untrusted content from the web. A status outside 2xx is a result,
not an error.

Every call is reviewed, never allowed as read-only, because the URL
itself can carry data out: auto mode's classifier judges it (with the
project's own hosts and your `auto.trusted_hosts` in front of it, as for
a shell command naming a host), manual and accept-edits mode ask (the
dialog and the transcript line show the URL), and in plan mode the same
classifier judges it with plan mode's rule added (a GET only reads, but
a URL that carries data out is blocked as in auto mode). A
rule names it by its URL: `allow = [{ tool = "web_fetch", arg =
"https://docs.rs/*" }]` (a deny rule likewise).

`web_fetch` runs in the daemon, outside the shell's sandbox, so it is
never a way around it: under `--confinement strict`, where the shell has
no network, it is not offered at all. `workspace` (the default),
`--no-confinement` and `--confinement external` offer it.
`agent.web_fetch = false` (`--set agent.web_fetch=false`, `/set`,
`tui.toml`; a project file may only set `false`) builds every
conversation and helper started from then on, and a resumed one at its
next build, without it. It is a setting apart from `agent.web_search`:
neither changes what the other does.

**Show file.** An agent points you at a file with `show_file` (a path,
optionally a line): your client opens it in a tab of the [side
pane](#side-pane), scrolled to the line, without taking the focus from
the input. The agent never opens the pane: with it off, or the terminal
too narrow, you get one line naming the path and the `/open` that
shows it (a click on that line opens it once the pane shows). While
the pane has the focus, the agent's file opens in the background (its
tab marked `•` until you look at it) and your tab stays; the agent
never closes a tab you opened, and never moves the view of a file that
is open unless it names a line. The tool reads nothing the agent's
`read_file` could not read without asking, so it needs no approval; a
path it may not show is refused with one sentence that says nothing of
what lies there. The agent is told whether the file was shown, whether
your pane was closed or had no room, or that no client is attached; only
your clients of that agent hear of it. Helpers do not have it.
`agent.show_file = false` (a project file may only set `false`) refuses
every call at once and builds the conversations started from then on
without it.

### Choosing a model

A reference is `endpoint:id` or a bare id. A bare id goes to the endpoint
whose live model list has it (an endpoint with
[`models`](#allowed-models-endpointsnamemodels) has that list); when
several do, the current endpoint wins,
then the built-in endpoint of the id's catalog provider, then the highest
`priority`, then the first configured. An id no list has goes to its
catalog provider's endpoint, or to the only endpoint, unless that
endpoint has `models`, which refuses it. Names are never
guessed from a prefix.

`/model` opens a picker grouped by endpoint, with each model's input and
output price per million tokens where one is known ([Context gauge and
cost](#context-gauge-and-cost)), `/model <ref>` switches
directly, `/model refresh` refetches the lists. The endpoints are the
daemon's: it tells each client at attach which it has, and the picker,
`/auto model`'s picker, the completion of `/model <endpoint>:` and a
bare id's resolution offer only those. A built-in endpoint shows only
when the daemon has it (a daemon started with exactly the configured
endpoints, as a wrapper's `--replace 'endpoints={…}'` does, shows none);
an endpoint the daemon has and this rkat-tui holds no key for shows with
"model listing needs an API key the TUI can read" (a typed
`endpoint:id` still switches to it). A switch takes effect
between turns, across endpoints and dialects too. A conversation records
its model and endpoint, so `-c` and `/resume` continue on them. Helpers
use the session's model unless `helpers.model` or the call names another
([Helpers](#helpers)); the classifier keeps its own model.

### Thinking

`[thinking]` sets Anthropic thinking per model, keyed by `endpoint:id` or
a bare id (the reference wins). Only your own `tui.toml` files set it;
helpers keep the engine's default.

```toml
[thinking]
"gateway:claude-alias" = "adaptive"       # the model picks its budget
"claude-sonnet-4-5" = { enabled = 8000 }  # at most 8000 thinking tokens
"claude-opus-4-7" = "default"             # no override (undoes a lower layer)
```

A model id outside Meerkat's catalog needs an entry here: without one,
Anthropic refuses a request whose tool list changed (an MCP server
connected, a resume). The setting applies at creation, on every `/model`
switch and on every resume, on Anthropic-dialect endpoints only.
Start-up ignores, with a notice, a reference to another dialect and a
type a catalogued model does not take (Claude Fable 5.2 takes only
`"adaptive"`).

### Context gauge and cost

The status bar shows the context gauge, `ctx 42% (84k/200k)`, and the
conversation's cost, `$0.42`; `/usage` (also `/cost`) breaks it down by
model. `~` marks an estimate.

Prices come from `[pricing."<model id>"]` in your `tui.toml` ([reference](#configuration-reference-tuitoml)),
then a LiteLLM endpoint's `/model/info`, then LiteLLM's community price
list. That list is the only request rkat-tui makes to a host other than
your endpoints:
`https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json`,
at most weekly, cached in `$XDG_CACHE_HOME/rkat-tui` (or the platform's
cache directory). `--no-pricing-fetch` or `[pricing] fetch = false` skips
it.

The daemon counts every model call, attached or not: the agent's, every
helper's, every classifier call and every compaction. Turns that ran
while you were detached are in the totals, and the totals survive a
daemon restart. The figure is an estimate, not a bill. Cached input is
counted once on every provider: Anthropic reports it beside the
uncached input, OpenAI and Gemini inside it, and `/cost` shows the
uncached input (`in`) apart from what was read from or written to the
cache.

A compaction's summary is a model call of its own: the agent's history
goes to the model once more, with no tools, to be summarized. `/cost`
lists the summaries' share on lines of their own under "of which
compaction summaries" (their tokens are in the model's line too), with
the input, the cache counts and the output the provider reported for
the call. When the daemon cannot tell which call a compaction's was
(two agents' summaries of the same size, or a call that went through no
client of rkat-tui's), it counts the engine's estimate of the history as
input and marks the line `(estimated)`. On Anthropic the summary request
is sent with prompt caching off: it cannot read the agent's cache (no
tools, a rewritten history), so the automatic cache write would be billed
at the higher cache-write price for nothing.

## Instructions and memory

A new session's system prompt is built from, in order:

1. **The base prompt**: your `SYSTEM.md` (config directory) replaces
   Meerkat's default when it is not empty and the realm config sets no
   `system_prompt` or `system_prompt_file`.
2. **The workspace `AGENTS.md`** (or `.rkat/AGENTS.md`) and the skill
   list ([Skills](#skills)).
3. **rkat-tui's coding persona**, then your own `AGENTS.md` (config
   directory), the files of `instructions.files` (below), every
   `AGENTS.md` (or `.rkat/AGENTS.md`) from the git root down to the
   workspace's parent, and the workspace's `AGENTS.local.md` (or
   `.rkat/AGENTS.local.md`, meant to stay uncommitted). Each file is cut
   at 32 KiB, all together at 96 KiB. The git root is the nearest
   directory with `.git`; your home directory is never one.
   `instructions.files` lists absolute paths (`~` expands) of files a
   wrapper or you want every new conversation to read, for example what a
   sandbox that starts rkat-tui tells its agents:
   `rk --set 'instructions.files=["/opt/wrapper/agent-notes.md"]'`.
   Your file's, the workspace's and the command line's lists add up; a
   project's `.rkat/tui.toml` may not set it. A fresh helper gets these
   files too (not the other instruction files); a fork has its parent's
   prompt. A missing or empty file is skipped with a warning at start.
   `--set` reaches the daemon only when that run starts it: a client
   attaching to a daemon already running keeps the daemon's list.
4. **The notes index** (below), labelled as untrusted, model-written
   context, not instructions.

Files are read again for every new session (`/clear`, `/new`). A resumed
session (`-c`, `/resume`) keeps the instructions it was created with, so
an edited file applies from the next new session; `/remember` and
`/memory` also reach the live one. After an upgrade, the daemon replaces
rkat-tui's own sections (persona, helper instructions) in a resumed
conversation with the new build's text; your files stay as they were.

| Command | Does |
|---|---|
| `/memory` | lists the three files below; Enter edits one |
| `/memory workspace` | edits the workspace `AGENTS.md` |
| `/memory user` | edits your own `AGENTS.md` |
| `/memory system` | edits your `SYSTEM.md` (applies from the next new session) |
| `/remember <text>`, or one-line `#text` | appends `- <text>` to the workspace `AGENTS.md` |

The editor is `$VISUAL`, else `$EDITOR`, else `vi` (`code --wait`
works). A changed `AGENTS.md`, and a `/remember` line, are also added to
the live session, so the agent's next model call reads them, even
mid-turn. `##…`, `\#…` and multi-line input are sent as prompts.

**Notes** are small Markdown files the agent keeps across sessions
(`note_save`, `note_read`, `note_list`, `note_forget`). Workspace notes
live in `~/.rkat/tui/workspaces/<id>/notes/`, user notes (preferences
for every project) in `<config-dir>/notes/`, each with a generated
`MEMORY.md` index. At most 4 KiB a note and 200 notes per scope; the
prompt carries only the index, cut at 8 KiB. Reading notes is tier 1,
writing a workspace note tier 2; writing a user note goes to the
classifier, since it reaches every project's prompt.

**Semantic memory** is Meerkat's: what a compaction drops is indexed in
`~/.rkat/tui/workspaces/<id>/memory/`, and the agent searches it with
`memory_search` (tier 1). If the index cannot be opened, a start-up
notice says the session runs without it.

**MCP servers** come from the realm config's `[[tools.mcp_servers]]`,
the project's `.rkat/mcp.toml` and your `~/.rkat/mcp.toml` (`rkat mcp
add`), loaded once at start and connected in the background
(`--wait-for-mcp` waits before the first turn). Their tools are tier 3
unless a rule names them. Servers from the project's `.rkat/mcp.toml` may
come with the repository and run with your privileges, so they start
only once you trust the file (`/trust` or `--trust-project`;
[What runs as the host](#what-runs-as-the-host)).

`--mcp-server '<fields>'` adds one server for a run, for a wrapper that
starts `rk` with a server of its own: the fields of one `[[servers]]`
entry of `mcp.toml` as the body of a TOML inline table, on one line,
stdio or HTTP, repeatable:

    rk --mcp-server 'name="search", command="/opt/wrapper/tool", args=["mcp","search"]'

It is yours, like your own `mcp.toml`, so no trust question is asked,
and it wins over a server of the same name from an `mcp.toml` or the
realm config (a start-up notice says so). It reaches the daemon only
when this run starts it: a daemon that is already running keeps the
servers it started with. The value is taken as
written (a `${VAR}` in it is refused, since nothing expands it), and a
value that does not read stops the start naming which `--mcp-server` and
why, never what it holds. A secret belongs in the environment, not in
the flag: a stdio server inherits the daemon's environment, which is the
environment of the `rk` that started it. There is no `tui.toml`
key that defines an MCP server; `mcp.toml` stays rkat-tui's own file
format.

**Other tools' MCP files.** rkat-tui also reads the JSON files other
coding tools keep their servers in, when you say which:

- `mcp.files` lists files of your own (absolute, `~` expanded; the lists
  of your `tui.toml`, the workspace's and `--set` add up):

      rk --set 'mcp.files=["~/.claude.json", "/opt/wrapper/mcp.json"]'

  No trust question is asked: they are yours. A file inside the workspace
  is skipped with a notice (it would make the project's file count as
  yours); a missing file, or one that does not read, is skipped with a
  notice saying what was expected.
- **Read by default:** every `*.json` file directly in the config
  directory other tools share, `$XDG_CONFIG_HOME/mcp/` (when that
  variable is set to an absolute path, else `~/.config/mcp/`; under
  `--user-config-root <root>`, `<root>/.config/mcp/`), in file-name order,
  each read as an entry of `mcp.files`, after them. A missing directory
  is not mentioned; a symlinked directory or file is followed, as your
  `<config-dir>/skills/` is. `mcp.shared = false` turns it off.
- `mcp.project_files = true` reads the project's `.mcp.json`,
  `.cursor/mcp.json` and `.vscode/mcp.json`, in that order. They come
  with the repository and run commands it chose, so each starts its
  servers only while you trust it as it is, exactly as `.rkat/mcp.toml`
  ([What runs as the host](#what-runs-as-the-host)): `/trust` shows what
  each would run, as written, and a symlinked file, or a file under a
  symlinked directory, is never trusted.

A project's `.rkat/tui.toml` sets neither. Both are read at the daemon's
start, as the `mcp.toml` files are. A file's format is told from its
content: a top-level `mcpServers` object (Claude Code, Cursor and most
others) or `servers` object (VS Code), plus, in a file shaped like
`~/.claude.json`, the `mcpServers` of its `projects` entry for this
workspace's path (after the top-level ones). Nothing else of a file is
read, kept or shown. Each entry becomes the server an `mcp.toml` entry
gives: `type` `stdio` (or a `command` and no `type`) with `command`,
`args`, `env` and `cwd`; `http` or `streamable-http` (or a `url` and no
`type`) with `url` and `headers`; `sse` for the older SSE transport. An
entry rkat-tui cannot run is left out with a notice naming the server
and why: a `ws` server, a `headersHelper` command, an `envFile`, OAuth
client settings (`oauth`, `auth`: add such a server to your `mcp.toml`
marked for OAuth instead), a sandbox it asks for, an `${input:…}`
prompt. An HTTP or SSE server named in `mcp.oauth_servers` is marked
for an OAuth login (`/mcp login`, [Logging into a remote MCP
server](#logging-into-a-remote-mcp-server-oauth)).

Variables expand from the daemon's environment in `command`, `args`,
`env`, `cwd`, `url` and `headers`, as those tools document them:
`${VAR}`, `${VAR:-default}` (a variable set to empty counts as set),
`${env:VAR}`, `${userHome}`, `${workspaceFolder}`,
`${workspaceFolderBasename}`, `${pathSeparator}` and `${/}`. A variable
that is not set and has no default leaves only its server out, with a
notice naming the field and the variable (never a value). An LLM key
in a remote server's `url` or headers leaves that server out: every
variable the daemon reads a key from (the built-in providers'
`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY`,
`GEMINI_API_KEY`, `GOOGLE_API_KEY`, each also as `RKAT_<name>`, and each
configured endpoint's `api_key_env`); give the server a credential of
its own. A stdio server may name one (it inherits the daemon's
environment anyway). This differs from an `mcp.toml`, which knows only
`${VAR}` and refuses the whole start on an unset one, and from
`--mcp-server`, which expands nothing.

On a server name two sources share, the first of these wins and the
other is left out with a notice: `--mcp-server`; the `mcp.toml` files and
the realm config as above; the files of `mcp.files` in list order (in a
file, its top-level servers before its workspace entry's); the shared
`mcp/` directory's files; the project's
`.mcp.json`, `.cursor/mcp.json`, `.vscode/mcp.json`. `/mcp` names each
imported server's file.

#### Logging into a remote MCP server (OAuth)

A remote (HTTP) server that needs OAuth takes part only when its entry
is **marked** for it, with one of the engine's own fields:

```toml
# ~/.rkat/mcp.toml
[[servers]]
name = "docs"
url = "https://docs.example/mcp"
oauth_account_selection = "unverified"   # works with any authorization server
# oauth_account_selection = "discover"   # binds the account an OpenID Connect UserInfo endpoint reports
# oauth_account = "<subject>"            # accepts only that account
```

`unverified` is the choice that works with every authorization server:
the credential is bound to the server, with no account evidence.
`discover` needs an authorization server that publishes OpenID Connect
UserInfo; `oauth_account` names the one subject to accept. An HTTP
server without a mark is connected as configured (its own headers), as
before; `/mcp login` on it says how to mark it. The same fields work in
`--mcp-server`.

A server imported from another tool's file (`mcp.files`, the shared
`mcp/` directory, a trusted project `.mcp.json` and the like) cannot
carry the mark: those formats have no place for it. List its name in
`mcp.oauth_servers` instead (your own `tui.toml`, the workspace's or
`--set`; a project's `.rkat/tui.toml` cannot), and it is marked as
`oauth_account_selection = "unverified"` at every start. Or just run
`/mcp login <server>`: on an imported HTTP or SSE server that is not
marked it adds the name for you, to your own `tui.toml` for a file of
yours and to this workspace's for a project's file (so a project's
server name is never marked in your other workspaces; a project
server's URL is confirmed first, and nothing is written before), holds
the server marked from then on and runs the login, with no restart. The
agents' sessions take the server marked: the running ones reload it at
once, the ones built later carry it. `/mcp logout` leaves the name in
`mcp.oauth_servers`; remove it there (`/unset`, or edit the file) to
connect the server without a login again. A listed stdio server, or a
name no imported server has, is ignored with a start-up notice; a
server not listed connects as before, with no login.

- `/mcp` lists every server: where it is defined (your `mcp.toml`, the
  project's, the realm config, `--mcp-server`, a file of `mcp.files` by
  its path, the project's `.mcp.json` and the like), its URL or command, and
  for a marked server its login state (authorized, needs login, needs
  re-login). A server of an untrusted project file is listed as not
  started.
- `/mcp login <server>` starts a login. rkat-tui opens no browser and
  starts no program: a dialog shows the authorization address, as a link
  (in a terminal that supports them) and as text (Ctrl+Y copies it).
  Open it in a browser and log in. When the browser runs on this
  machine, its redirect reaches rkat-tui's one-shot listener on the
  loopback interface and the dialog closes by itself. When it does not
  (you work over ssh), the browser ends on a connection error: copy the
  whole address from its address bar into the dialog's field and press
  Enter. Only an address with the login's redirect (scheme, host, port,
  path) and its `state` is taken. Esc cancels; so does switching agents,
  re-homing or leaving, and the attempt expires on its own.
- After a login the server's tools reach the agents at their next turn;
  no restart. One login serves the same server (name and URL) in every
  workspace of yours.
- `/mcp logout <server>` removes the stored login (in every workspace);
  the agents stop being offered its tools at their next turn. Nothing is
  revoked at the provider.
- A marked server that needs a login is named in a start-up notice
  (``MCP server `docs` needs login: /mcp login docs``), read from the
  stored login without any network call, and again when an agent's
  session finds that the server asks for authorization.
- **A login that ends while you work.** The engine refreshes an expired
  access token by itself when the server gave a refresh token; the
  agent notices nothing. When there is none, the refresh is refused, or
  the server refuses the stored login (it was revoked), the agent's call
  of one of its tools fails with a message telling it that you must run
  `/mcp login <server>`, the clients get the "needs login" notice (once,
  until the server works again; a later expiry is told again), and
  `/mcp` says "needs re-login". `/mcp login <server>` then brings the
  tools back for the agents' next call, with no restart. A new login of
  a server marked `unverified` replaces the stored one as soon as the
  login starts (the engine never reconnects over it).

A server of the project's `.rkat/mcp.toml` (or of its `.mcp.json`,
`.cursor/mcp.json` or `.vscode/mcp.json` under `mcp.project_files`) can
be logged into only once the file is trusted, and only after the dialog showed its URL and you
answered `y`: the repository chose that URL. A login never starts from a
file, an agent or a tool call. Over a connection attached with
`--attach-insecure` to a network address no login starts: its address
and code would cross that network unencrypted.

**The redirect.** By default the browser is sent back to
`http://127.0.0.1:<a free port>/callback`. Some authorization servers
accept only a redirect registered beforehand; `mcp.oauth_redirect_uri`
predefines the whole redirect, host spelling, port and path, in your
`tui.toml` or for one run with `--set` (a project file may not set it):

    rk --set mcp.oauth_redirect_uri=http://localhost:8976/callback

The host is `127.0.0.1`, `localhost` (rkat-tui then listens on both
`127.0.0.1` and `[::1]`) or `[::1]`, with an explicit port and a path.
A predefined port that is in use is named in the dialog; pasting the
address still works. The client that runs `/mcp login` decides the
redirect, whatever the daemon was started with.

**Where the login lives.** In the engine's credential store, the same
as for provider logins: `~/.config/meerkat/credentials/` (plain files,
mode 0600, under your user's config directory), never in the workspace
or its state directory. The daemon refuses to start when the shell's
sandbox would reach that directory (as with
`--confinement-read ~/.config`). With `--no-confinement` (or
`--confinement=external`) the agent's shell runs as you and can read
your files, those included, like every other file of yours.

**Not supported.** There is no device-code flow (neither the engine nor
the MCP authorization spec has one): the browser is always needed, on
this machine or any other. An authorization server reached over plain
`http` must be on this machine (loopback); elsewhere it must be `https`.
A client registered beforehand at the authorization server (a fixed
client id without dynamic registration) is not supported for a public
client: the engine registers its own client dynamically, or takes a
confidential one (with a secret) only from the host's code, which
rkat-tui does not offer.

### Context and compaction

A compaction is Meerkat's: before a model call, once the context passes
the threshold, it summarizes the older history, keeps the recent turns,
and indexes what it dropped into semantic memory. `[auto] compact` picks
the threshold:

| `compact` | Compacts |
|---|---|
| `"native"` (default) | at Meerkat's own threshold (80% of the window) |
| `"warn"` (`--no-auto-compact`) | only on `/compact`, or when the provider refuses a request as too large |
| `"auto"` (`--auto-compact`) | before a call would pass `compact_auto_percent` (85%) |

In every mode the gauge warns at `compact_warn_percent` (75%) and after
every turn from `compact_auto_percent`. For a model whose window is
unknown the thresholds are 120k and 150k tokens.

**`/compact`** (or `/compact now`) compacts now; during a turn, before
the run's next model request. Between turns it costs a short extra model
call besides the summary. Meerkat's compaction takes no instructions,
so `/compact` with any other text is refused with the usage (a typo such
as `/compact stauts` does not compact). `/compact status` shows the policy, the threshold and the prepare
instruction.

A compaction can fail. When the summary was made but the engine's
runtime refused to store it, the line reads `✗ compaction not saved: …`:
nothing was lost, the conversation goes on as it was (uncompacted), and
the engine tries again at a later model call. Try `/compact` again; if
it fails again, `/daemon stop` then `/daemon start` (the conversation is
kept; the agent comes back with a fresh runtime at its next run) and
`/compact`. If the line says the conversation no longer fits the model's
window, the agent cannot go on until a compaction is saved. The
daemon's log (`<realm>/logs/rkat-tui-mob.stderr.log`) has the engine's
words.

One cause the daemon repairs by itself, without a line: the agent's
session having no runtime placement on record (the engine's
`RuntimeBindingAbsent`). Once the agent is idle (no run open, no
message waiting, no helper seated for its conversation) the daemon
seats it again on the same conversation, which gives it a placement
anew; the conversation, its history and the agent's name stay, and
the next compaction is saved. It does that once per agent while the
daemon runs. A refusal after that, or a repair that fails, shows the
`✗ compaction not saved` line above, once until a compaction completes
(the engine tries again at later model calls; they are not said again).
The daemon's log and the audit log (`compaction_refused`,
`compaction_repair`) say what was seen and done. A helper's refusal is
only logged. An editor on `rk --acp` shows no compaction, so it sees
nothing of either.

Each compaction is one folded line, `✓ compacted: 379 → 68 messages (3.2k summary tokens) ▸`;
a click or Ctrl-O shows the summary the agent goes on from, and `/export`
includes it. Nothing is added to the conversation afterwards: the agent's
instructions already tell it to carry on with the task, find earlier
details with `memory_search`, and retire helpers it no longer needs.

**`/context`** shows the gauge, the policy, and what the context holds:
the system prompt, the messages, the tool definitions every request
carries (in bytes and tokens per family, plus tools hidden until a search
reveals them, see [Tools an agent reveals](#tools-an-agent-reveals)), the
skills, and the instruction files on disk. A new conversation's tools
show "not read yet" until its first turn ends. Token sizes are estimates.

#### Preparing for a compaction

A compaction keeps a summary; what the agent had in mind and wrote
nowhere is lost. `[auto] compact_prepare` is an instruction the agent
gets before that:

```toml
[auto]
compact_prepare = "update PLAN.md with where you are and what is next"
compact_prepare_at = "70%"   # or tokens: 300000, 300k, 1.2m; default 70%
```

When a workspace agent's context reaches `compact_prepare_at` (a share of
the start-up model's window, of 200k when unknown), the daemon asks it to
finish its current step, follow your instruction, and call
`compact_ready`, which compacts and tells it to carry on. If the agent
lets the context grow halfway to the automatic threshold (or 10% of the
window further with `warn`) it is reminded once; the automatic
compaction still comes at its threshold. The request re-arms once the
context is below the threshold again. The agent may call `compact_ready`
on its own too; below 20% of the window it does nothing. A
`compact_prepare_at` at or above the automatic threshold would never run
first, and a start-up notice says so. Helpers and forks get no
instruction.

This is the only request an agent gets before a compaction. Meerkat has a
fixed request of its own (at three quarters of its threshold, to record
the agent's notes with its `memory_handover` tool), which it gives only
to an agent that has that tool; rkat-tui does not offer the tool until
Meerkat can leave that request out (lukacf/meerkat#3507).

The keys layer like the other compaction keys (your `tui.toml`, the
realm's, `--set`, the project's `.rkat/tui.toml`). In the TUI, these
forms are shorthands for `/set` ([Settings](#settings)), written for this
workspace, or with `/compact prepare --user …` to your own file, and
applied at once:

| Command | Effect |
|---|---|
| `/compact prepare <text>` | sets the instruction |
| `/compact prepare off` | none for this workspace, even if your `tui.toml` has one |
| `/compact prepare default` | removes the workspace's; the lower layer's applies |
| `/compact prepare at <N \| Nk \| N%>` | sets the threshold |
| `/compact prepare at default` | removes the workspace's threshold |
| `/compact prepare at 65% <text>` | sets both |
| `/compact prepare default all` | resets both |
| `/compact prepare` | shows what is set and where from |

A value from the command line or the project's file outranks the
workspace's: a change is then written but not applied, and the answer
says which layer wins.

## Skills

A skill is a named piece of instructions the agent opens when it needs
it. The system prompt lists every skill's name and description under
`<available_skills>`; the agent reads a skill's body with `skill_read`.
Skills come from, in this order:

1. **Yours**: `~/.rkat/tui/skills/` (`<config-dir>/skills/`), listed for
   every agent and helper of every workspace. The agent may read it (see
   "Within the agent's reach") but not change it; the rest of the config
   directory stays out of its reach.
2. **The directories of `skills.directories`**, in order: your
   `tui.toml`'s, then the workspace's realm `tui.toml`'s, then the
   command line's (`--set`), for example
   `rk --set 'skills.directories=["/opt/wrapper/skills"]'` or, in
   `tui.toml`, `[skills]` `directories = ["~/skills"]`. Entries are
   absolute paths (`~` expands; a relative one is refused); the lists of
   the layers add up, and a project's `.rkat/tui.toml` may not set it (it
   is ignored with a warning), so a cloned repository cannot point the
   agent at a skills folder. A directory that does not exist, or is not a
   directory, is skipped with a warning at start; a directory listed
   twice, or the same as your own, is read once. An entry that is the
   workspace's own `.rkat/skills/`, lies inside it or holds it (as
   written, through `~` or a link) is skipped in that workspace with a
   warning: the project's directory is read anyway, as the project's.
   The list applies to new
   conversations and helpers (`/set` and an edit of a `tui.toml` while
   the daemon runs included); `skill_read` and `/context` name each by
   its path.
   **Read by default** after them: the skills directory other tools
   share, `$XDG_CONFIG_HOME/agents/skills/` (when that variable is set
   to an absolute path, else `~/.config/agents/skills/`; under
   `--user-config-root <root>`, `<root>/.config/agents/skills/`), read
   exactly as an entry of `skills.directories` (Claude-format skills
   converted, in the agent's read-only reach, listed by `/context` with
   its count). A missing directory is not mentioned (one made later
   counts from the daemon's next start or a change of a skills setting);
   a symlinked one is followed, as `<config-dir>/skills/` is; the rule
   on the workspace's `.rkat/skills/` above applies. `skills.shared =
   false` turns it off.
3. **Repositories** in the realm config
   (`~/.rkat/tui/workspaces/<id>/config.toml`): Meerkat's
   `[[skills.repositories]]` (a directory, a Git repository, an HTTP
   source). A repository there for a directory of 1. or 2. is that
   directory's source, used in its place in this order.
4. **The project's** `<workspace>/.rkat/skills/`, read whenever it exists.
   A skill is text, not code, so `/trust` does not cover it.
5. **The project's `.claude/skills/`**, only with `skills.claude_project =
   true` in your own `tui.toml` (or `--set`; a project's `.rkat/tui.toml`
   cannot set it) and only while you trust it as it is: `/trust` lists
   its skills by name with the other project inputs and records their
   digest (`--trust-project`: for one run), and a skill added or changed
   since is not read until you trust it again; in an untrusted workspace
   a start notice says so. Its skills are converted as your Claude
   skills are (below) and listed as `project-claude`. On a name it
   shares, each of your directories wins over it, and so does the
   project's `.rkat/skills/`. While the setting is on, an entry of
   `skills.directories` that is that directory, lies inside it or holds
   it is not read as yours (it stays the project's). The agent can write
   it, as it can `.rkat/skills/`: a skill it edits there is untrusted
   until you trust it again.

On a name several of your directories (1. and 2., the shared one
included) share, only the first
one's skill is listed, and a request for another one's copy gets it. A
project skill with the same name as one of yours is not listed, and a
request for it gets yours: a cloned repository cannot replace your skill.
A name a realm config repository shares with another source is listed
twice, once per source (`skill_read`'s `source` picks one).

**Replacing the default directory.** There is no setting for it: your
`<config-dir>/skills/` is skipped when it does not exist, so leave it
absent and list your directories in `skills.directories`.

**Within the agent's reach.** The agent may read each of your skill
directories, `<config-dir>/skills/` and those of `skills.directories`,
so a skill's own `scripts/` and `references/` are there for it: the file
tools read and search in them without asking, as in the project, and the
confined shell sees them read-only, so it can run a skill's script (an
ordinary command, under the usual approval). Neither can write them: a
file tool's write there is outside the project and goes through the
usual approval. The grant is made when the daemon starts, so a directory
`/set` adds is listed from the next conversation but readable only from
the next start (`/set`'s answer says so). A directory is not granted,
with a start-up notice, when it cannot be: one inside the workspace (the
shell can write it anyway), one that overlaps another grant, or one that
holds or lies in what rkat-tui keeps from the agent (a workspace's
realm, your `tui.toml`, the credentials, the daemon's endpoint file).
rkat-tui does not refuse a directory the agent can write (one inside the
workspace, or one granted by `[confinement] extra_write`), but an agent
that can write a listed directory can edit a skill it, or a later
conversation, then loads.

**Claude skills.** A skill written for Claude (Anthropic's Agent Skills
format), such as those in `~/.claude/skills`, works in any of your
directories: list it with `skills.directories = ["~/.claude/skills"]`.
rkat-tui reads each of your directories through a converted copy in the
workspace's realm, made again at every session build. A skill whose
frontmatter Meerkat accepts is copied as written. In any other, `name`
may be missing or differ (the directory's name is the skill's), the
description may span lines (it becomes one line, with `when_to_use`
appended), and a description that is missing is taken from the body's
first line of text. Three keys act: `disable-model-invocation: true`
keeps the skill out of the agent's list (its copy lies where no skill
source reads it, so the agent never chooses it; you call it as
`/name`, and `skill_read` then opens it by its name); `user-invocable:
false` keeps it from your slash calls and the `/` menu; `context: fork`
puts an instruction ahead of the body: the agent starts a forked helper
with `assign` (`context` "fork") to carry the skill out and gives you
its result, and a helper that cannot start one carries it out itself
(`agent: <type>` has no equivalent and stays a setting). Every other key
(`allowed-tools`, `model`, `agent`, `argument-hint`, `license`, ...)
has no effect: it is written into the skill's text, ahead of its body,
as the author's settings for another harness, which the agent follows as
far as its own tools allow (`argument-hint` is also shown in the `/`
menu). `$ARGUMENTS`, `$1` and `` !`command` `` lines are not expanded;
the skill's text tells the agent what they meant (the arguments are
those of your slash call, or what you asked for; a command it may run
itself, under the usual approval). `skill_read` returns only `SKILL.md`; the skill's
other files are read with the file tools, from the directory its text
names. A skill whose directory name is not a skill name (lowercase
letters, digits and single dashes), whose `SKILL.md` has no frontmatter
or YAML that does not parse, or that has no description at all is left
out, with a start-up notice (and `/set`'s answer) naming it and why.

**Writing one.** Each skill is a directory directly under the skills
directory, named in lowercase letters, digits and single dashes, holding
a `SKILL.md`:

```markdown
---
name: code-review
description: How I want a change reviewed before I merge it.
---

Read the whole diff first. Check error handling and tests before style.
```

`name` (exactly the directory's name) and `description` (one line) are
required; `version`, `metadata` (a map of strings) and
`requires_capabilities` are optional, and any other key must be
namespaced (`myteam.owner`); in your own directories a skill that breaks
these rules is converted instead (see "Claude skills"). In the project's
`.rkat/skills/`, which Meerkat reads as it is, a skill whose frontmatter
does not parse or whose name differs from its directory is left out, and
the daemon's log names it; a skill nested deeper is found but cannot be
loaded. In your own directories a skill nested deeper than one level is
not a skill.

**Cost.** Every listed skill costs every model request about 120 bytes
plus its name and description, so keep descriptions to one line. Above
`[skills] inventory_threshold` skills the list shows only a count per
source, and the agent finds them with `skill_read` without a name.
Meerkat's 12 built-in skills fill its default threshold of 12, so
rkat-tui uses 32 when the realm config leaves it at the default: room for
20 of yours and the project's.

**Settings** (realm config): `[skills] enabled = false` turns all skills
off, yours and `skills.directories`' included; `inventory_threshold` sets
the threshold (12 counts as unset).

**`skill_read`** returns a skill's body (at most 32 KiB; `source` picks
between two sources sharing a name), or with no name lists every skill.
It reads through the skill sources, never a path, is read-only, and is
allowed without asking in every mode, plan mode included. Meerkat's own
`browse_skills` and `load_skill` are not offered.

`/context` shows your skills directory, those of `skills.directories` in
order, and the project's (its `.claude/skills` too while it is read),
how many valid skills each holds, and whether the list names them all.

**Calling a skill.** `/name arguments` calls the skill `name` with those
arguments, as in Claude Code: when `name` is no built-in command and
the agent lists a skill of it (any source: yours, `skills.directories`,
the realm config's repositories, the project's, Meerkat's own), the line
is sent as one message that says it is a skill call, names the skill
(and its source when two share the name; the one that wins it, yours
first), tells the agent to open it with `skill_read` and follow it, and
gives your arguments verbatim. The transcript shows what you typed.
Typed while the agent works, it is queued and delivered at the next
step as any message. A built-in command always wins: a skill named like
one (`help`, `model`, …) is called by asking the agent for it. A skill
whose author set `user-invocable: false` is refused with a notice; a
`/name` that is neither a command nor a skill is an unknown command, as
before. The skills are looked up when the line is sent, so one added a
moment ago counts. The `/` menu lists the skills after the commands,
marked `skill:` with their description and `argument-hint`.

## Keys and commands

The keys, the commands and the approval prompt follow Claude Code's
wherever both have the feature. [`docs/ux-parity.md`](ux-parity.md)
compares the two feature by feature.

### Commands

`/help` shows these in a dialog over the transcript, with the keys one Tab
away; it scrolls (↑/↓, `j`/`k`, PgUp/PgDn, Home/End, the mouse wheel) and
Esc, `q` or Ctrl-C closes it. Nothing of it goes into the transcript, and
the agent goes on underneath. `--user` (or `--global`) directly after a
command that sets something (or after its subcommand) writes your own
`tui.toml` (every workspace) instead of the workspace's; anywhere else
it is part of the text. A command that takes no argument (`/help`,
`/quit`, `/clear`, …) refuses one. `//` at the start of a prompt sends a literal `/`.
`/<skill name> [arguments]` calls a skill the agent lists ([Calling a
skill](#skills)); `/help` says so in one line.

| Command | What it does |
|---|---|
| `/settings [filter]` | Every setting, its value and the layer it comes from; edit or remove it there ([Settings](#settings)) |
| `/set [--user] <key> <value>`, `/unset [--user] <key>` | Write or remove a setting in the workspace's `tui.toml` |
| `/help`, `/?` | The commands and keys, in a dialog (Tab switches) |
| `/quit`, `/exit`, `/q` | Leave; your agent retires, and the daemon may stop ([The workspace daemon](#the-workspace-daemon)) |
| `/detach` | Leave; the agent keeps working |
| `/agents [name]` | Pick an agent of this workspace: switch, start a new one, retire an idle one ([Several agents](#several-agents)) |
| `/wire [workspace/agent \| ssh://host[/workspace/agent]]` | Wire this agent to one in another workspace or, over ssh, on another machine; the picker lists its wires first, and `d` on one removes it ([Wiring agents across workspaces](#wiring-agents-across-workspaces)) |
| `/audit [n]` | The audit log's last `n` (20) lines for this agent; `rk --audit` prints it all |
| `/schedules [pause\|resume\|delete <name>]` | This agent's schedules ([Schedules](#schedules)) |
| `/clear`, `/new` | Start a new session |
| `/resume [ref]` | Switch to another conversation; no ref opens a picker ([Sessions](#sessions)) |
| `/permissions [blocked\|rules\|hosts \| list \| add [--user] allow\|deny <tool> [pattern] \| rm <n>]` | The permissions dialog, or list, add and remove rules (`remove` = `rm`) ([The permissions dialog](#the-permissions-dialog)) |
| `/trust` | Show what the project's `.rkat/mcp.toml` and `.rkat/config.toml` (and, under `mcp.project_files`, its `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json`) would run and ask; `y` trusts them as shown, their MCP servers and hooks run from the next session (`--trust-project`: for one run) |
| `/mcp [login <server> \| logout <server>]` | The MCP servers and their login states; log into a server marked for OAuth (an imported HTTP server is marked by its first login), or out of it ([Logging into a remote MCP server](#logging-into-a-remote-mcp-server-oauth)) |
| `/mode [[--user] default\|accept-edits\|plan\|auto]` | Pick or set the permission mode ([Permission modes](#permission-modes)) |
| `/theme [[--user] terminal\|muted\|light\|colorblind\|mono]` | Pick (with a preview) or set the colour theme ([Themes](#themes)) |
| `/sidebar [on\|off]` | Show, hide or toggle the [side pane](#side-pane) |
| `/open <path>[:line]` | Preview a file in a tab of the [side pane](#side-pane) (Tab completes the path) |
| `/auto [on\|off\|resume\|stats]` | Show auto mode; switch it on or off; resume it after a denial pause; its review numbers |
| `/auto model [[--user] [endpoint:]<id>]` | Pick or set the classifier's model |
| `/auto check [all\|statements\|<n>\|<case id>…]` | Measure the classifier's model on built-in cases, one paid call each ([Checking your classifier model](#checking-your-classifier-model)) |
| `/model [[endpoint:]<id> \| refresh]` | Pick or switch the model; `refresh` fetches the lists again |
| `/remember <text>`, `#<text>` | Add a line to the workspace `AGENTS.md` and this session (`\#` sends a literal `#`) |
| `/btw <question>` | A side question; see [below](#a-side-question-btw) |
| `/compact [now \| status \| prepare …]` | Compact before the next model request (other text is refused); `status` shows the policy; `prepare` sets the pre-compaction instruction ([Preparing for a compaction](#preparing-for-a-compaction)) |
| `/status` | Version, model, session, workspace and realm, confinement, mode, classifier, trust, helper depth, file watches |
| `/daemon stop\|start` | Shut the daemon down (sessions stay), or connect again, starting it if needed |
| `/memory [workspace\|user\|system]` | Edit `AGENTS.md` (workspace or yours) or `SYSTEM.md` in your editor; an `AGENTS.md` edit reaches this session, `SYSTEM.md` the next |
| `/init` | Ask the agent to write or update the workspace `AGENTS.md` (an ordinary turn; its edits pass approval) |
| `/export [file]` | Write the transcript as plain text, by default to the workspace's state directory |
| `/rehome [directory \| id \| old path]` | Move this workspace's state to a directory, or adopt the state of a workspace that moved here; alone, a picker (`from <ref>` / `to <dir>` when it reads both ways) |
| `/context` | Context usage, compaction policy and what the context holds |
| `/copy [N]` | Copy the latest (or N-th latest) answer to the clipboard |
| `/copy code [N]` | Copy the last (or N-th last) code block of the answers, without its fences |
| `/comments` | Review the [comments on selected text](#comments-on-selected-text) that wait for your next message |
| `/usage`, `/cost`, `/stats` | Token usage and cost per model |
| `/helpers [list [all] \| expand\|fold <label>\|all]`, `/tasks` | This conversation's helpers: open, fold or stop one ([Helpers](#helpers)) |

`/rehome <directory>` onto a directory that has state of its own asks
before deleting that state. `/export` writes rkat-tui's own file, readable
only by you; it is not a tool call.

#### Commands during a turn

`/model`, `/clear`, `/resume`, `/init`, `/agents <name>` (and the picker's
switch) and `/rehome` with an argument need the agent idle. Typed during a
turn, each waits in the queue, marked "when the turn ends", and runs once
the agent is idle, in the order typed: `/model x` then a message switches
first and sends the message on the new model. A message typed after a
waiting command waits too. ↑ takes a waiting command back. Without an
argument, `/model`, `/resume` and `/agents` open their picker at once and
only the choice waits. `/compact` does not wait. Quitting or detaching
drops waiting commands, with a notice.

#### A side question: `/btw`

`/btw <question>` asks about this session without touching the agent's
run, even while it works. The daemon makes one model call of its own on
the agent's model, with no tools, from the stored history (about the last
60 KB and the first message), the running turn and the tool now running.
It answers in a dim `↳ btw:` block. The agent never sees the question or
the answer; `/export` keeps it, a re-attach does not. Esc while it is
pending cancels only the question. One at a time; its tokens count in
`/cost`.

#### List dialogs

The lists of `/permissions`, `/schedules`, `/agents`, `/wire`, `/mode`, `/memory`, `/settings`, `/rehome`, `/helpers` and `/comments` show their keys
in a footer (`?` lists them too). ↑/↓ or `k`/`j` move; Esc, `q` or Ctrl-C
close. A list stays open after you act in it and refreshes in place; only
acts that take you elsewhere close it (choosing a mode, opening a helper,
switching agent). Anything that deletes, retires, removes or grants asks a
`y`/`n` question first. An approval request takes over the screen, and the
list (or the help) comes back after it.

#### Menus, mentions and shell mode

`/` at the start of a one-line input opens a menu of matching commands:
↑/↓ choose, Tab completes, Enter completes a partial name or sends a full
one, Esc closes it. An entry recalled from the history opens no menu until
you edit it.

`@` at the start of a word opens a menu of workspace paths (`.gitignore`
honoured; `.git`, `.rkat` and the config directories left out). On send,
each `@file` is attached after the prompt (64 KiB per file, 256 KiB in
all) and each `@dir/` as a listing of up to 200 entries; a sealed path is
never read. An attached file is data, not your words: the classifier sees
only the file names, so an instruction planted in a file cannot pass for
your consent.

An input starting with `!` is a shell command that runs **as you, with no
sandbox and no approval**: your `$SHELL` (else `/bin/sh`), in the
workspace, with your whole environment and credentials. `--confinement`
applies only to the agent's commands. It may run `shell.user_timeout_secs`
(default 120; a project file may only lower it); Esc or Ctrl-C cancels it.
Its output (capped at 64 KiB) shows in the transcript and joins the
session as context the model reads on its next call, without starting a
turn. During a turn it waits and runs when the turn ends, before queued
messages. `!!` or `\!` at the start sends the text as a prompt.

### Keys

`?` on an empty input shows these, in the help dialog.

| Key | What it does |
|---|---|
| `?` (empty input) | Open the help on the keys (Tab: the commands) |
| Enter | Send; while the agent works, queue for its next step |
| Shift+Enter, Alt+Enter, Ctrl+J, `\` Enter | Newline |
| Esc | Interrupt the turn (a pending `/btw` takes the first Esc); in a helper's full view, clear what you typed to the helper, else go back; in the focused side pane, clear the Helper tab's input, else go back to the tab's list, else focus the conversation |
| Esc Esc (idle, with text) | Clear the input into the prompt history |
| Ctrl-C | Interrupt, else clear the input, else press twice to quit |
| Ctrl-D | Quit on a second press (empty input); else delete forward |
| Ctrl-X Ctrl-S | Send now: interrupt and send what waits, then the input |
| Up (empty input) | Take queued messages and waiting commands back |
| Up/Down, Ctrl-P/N | Move between lines, then through the prompt history |
| Ctrl-R | Search the prompt history (workspace, then global) |
| Ctrl-O | Show every tool call, reasoning block and outcome in full, or fold them back |
| Ctrl-T | Show or hide the [task checklist](#task-checklist) |
| Ctrl+Up/Down | Select a helper in the panel (with the side pane showing, in its Helper tab's list, brought forward); Enter on an empty input opens its full view (in the side pane when it shows), where you [write to it](#writing-to-a-helper) (Enter sends) and Ctrl-C asks whether to stop it |
| Alt+S | Show or hide the [side pane](#side-pane) |
| Alt+O | Move the focus into the side pane and back |
| Alt+C | Comment on the text a drag just selected and copied; with nothing selected, review the comments ([Comments on selected text](#comments-on-selected-text)) |
| Ctrl-G, Ctrl-X Ctrl-E | Edit the input in `$VISUAL`, `$EDITOR` or `vi` |
| Ctrl-A/E, Alt+B/F, Ctrl/Alt+Left/Right | Line start/end, word left/right |
| Ctrl-K/U, Ctrl-W, Alt+D, Ctrl/Alt+Backspace | Kill to line end/start, word before/after |
| Ctrl-Y, Alt+Y | Yank; cycle older kills |
| Ctrl-S | Stash the input; on an empty input, restore it |
| Ctrl-_ (Ctrl-7, Ctrl-Shift--) | Undo |
| PgUp/PgDn, Shift+Up/Down | Scroll the transcript |
| Home/End | Top or bottom when the input is empty (Ctrl+Home/End always) |
| Ctrl-L | Redraw the screen |
| Ctrl-Z | Suspend (`fg` resumes); the agent keeps working in the daemon |
| Shift+Tab | Cycle manual → accept edits → plan → auto ([Permission modes](#permission-modes)) |
| Alt+P | Pick a model without clearing the input |
| `/`, `!`, `@` | The command menu, shell mode, the path menu |

In the approval prompt:

| Key | What it does |
|---|---|
| `1`, `y` | Allow once |
| `2`, `t` | Allow, and grant what the row shows for this session |
| `3`, `a` | Allow, and add the rule the row shows |
| `4`, `n`, Esc | Deny; type what the agent should do instead and Enter sends it with the denial |
| Up/Down, `j`/`k`, Enter | Move, and pick the row moved to |
| Ctrl+O, then PgUp/PgDn, Home/End | Show and scroll the whole arguments |
| `s` | Stop the turn (on a helper's prompt, only that helper) |
| Ctrl-C | Stop this prompt and the others of its caller |

A prompt that opens while you type ignores keys until you have paused for
0.6 s, so typing cannot answer it by accident.

A paste of several lines, or one line over 80 characters, shows as a
`[Pasted text #N]` chip that edits as one character and is sent as its
full text.

#### Working or waiting

The input's prompt marker shows whether the agent is busy: `›` when idle,
a turning cyan spinner while a run goes (also one this client did not
start, such as a schedule's), a classifier review or a compaction. The
spinner turns only while events arrive. After 20 seconds without one it
becomes a slow yellow pulse, and the status bar says what is waited for
and since when: your answer, a compaction, the classifier, a running
tool, the model's reply, or simply no word from the agent. That is a fact,
not a verdict: a long tool or a slow model is silent too. After two
minutes it adds that Esc interrupts.

#### Bell

When a turn ends, or an approval prompt opens, while the terminal does not
have the focus, rkat-tui rings the terminal bell, which most terminals
turn into a sound, badge or notification. A terminal that sends no focus
reports counts as focused and never rings. `ui.bell = false` turns it
off.

#### Code blocks

A code block in an answer is drawn as on a plain screen, so that the
terminal's own selection (Shift with the mouse) copies the code exactly:
its opening fence as the agent wrote it (```` ```bash ````, `~~~`; an
indented block gets ```` ``` ````), faint, then the code from the
conversation's left column with nothing before it (no bar, no margin, no
background), then the closing fence once the agent has written it. A
block inside a list or a block quote is drawn from the left column too,
its fences marking where it sits. A line wider than the conversation goes
on in the left column of the next row; a terminal's selection copies
that break as a line break (rkat-tui's own drag and `/copy code` do not).
A tab in code is drawn as four spaces, so a terminal's selection copies
spaces there; `/copy code` copies the tab. With the side pane open the
conversation is its left part, and its left column is still the
terminal's first. In the side pane (a Markdown preview, the Plan tab)
blocks start at the pane's own left edge, with the same fences.

`/copy code` copies the last code block of the answers, `/copy code N`
the N-th last, without its fences; a one-line block without a line break
after it (pasted into a shell, it does not run yet).

#### Mouse and clipboard

The mouse is captured: the wheel scrolls, a click opens or folds one tool
call, and a drag (double click: a word, triple: a line) selects and
copies. In an answer the copy leaves out the margin before the prose and
joins a paragraph's wrapped rows with a space; a code line wrapped over
rows comes back as one line, and the fences are copied only when the
selection covers them. Middle-click pastes what rkat-tui copied last.
Shift with the mouse gives you the terminal's own selection. `--no-mouse`
(one run) or `ui.mouse = false` (default `true`) leaves the mouse to the
terminal.

Copying uses OSC 52 only, which kitty, foot, WezTerm, Alacritty, iTerm2
and xterm (with `allowWindowOps`) support and GNOME Terminal and other
VTE terminals do not. It works over ssh. Inside tmux, set `set -g
set-clipboard on` (or `allow-passthrough on`, tmux 3.3+); tmux's default
ignores it. rkat-tui cannot check either, so its notice says the copy was
written, not that it arrived. A copy is cut at 100 KiB.

#### Comments on selected text

After a drag (or a double or triple click) copies a selection in the
transcript or in a helper's full view, the copy notice ends with
`· Alt+C to comment`. While the selection is still highlighted, Alt+C
opens a small dialog: the selected text, dim (its first six lines and
how many more there are), and a field for your comment. Enter attaches
it (an empty comment attaches the quote alone); Esc drops it.

Attached comments wait on a dim line above the input (`2 comments
attached · Alt+C to review`) and go with the next message you send,
ahead of what you typed. Each becomes the selected text as a Markdown
quote (every line behind `> `, a blank one as `>`), a blank line and
your comment; the
comments are a blank line apart, and your text follows after another.
Nothing says where the text came from. The transcript shows the message
as it was sent. Enter on an empty input sends the comments alone, unless
Enter means something else there already (a helper selected in the
panel opens its view). A message queued behind a running turn takes them
with it. A `!` command, a slash command and a skill call do not: the
comments wait for the next real message. In a helper's full view they
are the same list, and go with whichever input sends next: the main
input to the agent, the helper's input to that helper.

With nothing selected, Alt+C (or `/comments`) opens the list of
comments: Enter edits one in the same dialog (Esc keeps it as it was),
`d` or Delete then `y` removes one. Comments last for this session only:
they are not saved with the unsent messages when you quit, and `rk
--acp` has none.

### Task checklist

The agent keeps a task list with its `task_create` and `task_update` tools,
which need no approval (the model is offered their subject, description
and status; the engine's priority, labels, owner and metadata fields are
left out of what it is sent). Ctrl-T shows it under the input: `☐` pending, `◐`
in progress, `☑` done, at most five lines; while the [side
pane](#side-pane) shows, its Status tab lists the tasks and nothing is
drawn under the input. The list belongs to the
session, so a resumed session gets it back and a new one starts empty.
Ctrl-T saves the choice as `ui.checklist` (`"hidden"` by default, or
`"shown"`) in the workspace's `tui.toml`; every attached client follows
it.

### Side pane

Alt+S or `/sidebar` shows a pane right of the conversation; `/sidebar
on` and `/sidebar off` set it. The choice is saved as `ui.sidebar`
(default `false`) in the workspace's `tui.toml`, and every attached
client follows it; a project's `.rkat/tui.toml` may set it too. The
pane needs a terminal at least 100 columns wide: narrower, it hides
(the setting stays) and comes back when the terminal is wider. It takes
40% of the width, at least 30 columns, and leaves the conversation at
least 60; drag its border with the mouse to resize it for this session.

Its tabs are read-only:

- **Status**: the model, the context gauge and the permission mode as
  the status bar has them, and every task of the
  [checklist](#task-checklist) (shown under the input or not).
- **Helper**: first a list of the agent's helpers, the ones the panel
  under the input lists (which is not drawn while the pane shows): a
  heading with how many are live, then one row per helper with its state
  and what it is doing; with none, a dim line says so. With the focus on
  this tab, Up/Down choose a helper, PgUp/PgDn move a page, Home/End go
  to the first or last, and Enter (or a click on its row) opens the
  helper's full view in the tab: live, with an input at its bottom for
  [writing to the helper](#writing-to-a-helper). There what you type
  goes to the helper and Enter sends it, Esc clears it first and on an
  empty input goes back to the list (the pane keeps the focus; Esc there
  gives it back to the conversation), and Left/Right move in it while it
  has text (empty, they change the tab); an ended helper's view has no
  input, and Enter or Esc go back to the list. Ctrl+↑/↓ select the next
  helper from anywhere: they bring this tab forward without taking the
  focus, moving the list's selection or showing the next helper in the
  open view. Enter on an empty main input opens the selected helper
  here too (on the helper shown, it goes back to the list), and so does
  Enter in `/helpers`; the transcript and the input stay as they are.
- **Files**: the files this conversation's `read_file`, `write_file` and
  `edit_file` calls read or wrote, the latest first, an edited one
  marked `✎` (read from the transcript, so it is the same after
  `/resume` and a reattach). Up/Down choose one, Enter or a click opens
  it.
- **Plan**: the plan of the last turn that ended in [plan
  mode](#permission-modes) with an answer, rendered as in the
  transcript. It opens by itself when the plan arrives (the "Plan ready"
  question asks under the conversation), without taking the focus, and
  stays after you answer so you can read the plan while the agent
  carries it out; a newer plan replaces it, and `/new`, `/resume` and
  switching agents close it. With the pane off or too narrow nothing
  opens: the plan is in the transcript.
- **One tab per open file** (at most 8; opening a ninth closes the
  oldest), opened by `/open <path>[:line]`, by the Files tab, by a click
  on a path in the transcript (the path of a file tool's line, a
  Markdown link or an inline code path in the agent's answer) or by the
  agent's `show_file` (see "Show file" under
  [How endpoints reach the engine](#how-endpoints-reach-the-engine)). It shows the file
  with line numbers, its code highlighted in the theme's colours (a
  Markdown file is rendered instead); its first row says the path, the
  line count, and when the file was cut (only the first 512 KiB is read)
  or is too large to highlight (over 256 KiB: plain, a Markdown file
  too). A link at the file's path is never followed out of where the
  agent may read, and a pipe or device is named, never waited on. A
  PNG, JPEG, GIF (its first frame) or WebP image up to 8 MiB is drawn
  fitted into the tab (never enlarged), its first row giving its format,
  size in pixels and file size; F5 decodes and draws it again. An image
  over 8 MiB or 32 megapixels, one that would take more than 192 MiB to
  decode, a corrupt one, or another format (BMP, ICO, TIFF; an SVG
  shows as its text) says so. With `ui.images = auto` (the default), a
  start with the side pane on asks the terminal what it draws, for at
  most one second (keys you type in that second may be lost): Kitty,
  Ghostty and other terminals with Kitty graphics get the image at full
  quality, every other terminal (Sixel and iTerm2 included: their
  pictures sit outside the character cells and could be left behind on
  screen) gets half-block characters. Turned on later in a run, or
  switched to `auto` from `halfblocks`, the pane draws half-blocks and
  says a restart with it on draws better. Inside tmux, WezTerm and
  Konsole the terminal is not asked and images are half-blocks (the two
  answer for Kitty graphics but do not draw this kind; over ssh they
  cannot be told apart, so if an image shows as rows of odd characters,
  set `ui.images = halfblocks`). Half-blocks are colours: under
  `NO_COLOR`, the `mono` theme or a terminal of few colours no image is
  drawn, and the tab says why. `ui.images = halfblocks` never asks the
  terminal; `off` draws no image. A binary
  file, a directory, a missing file or one outside where the agent's
  file tools read without asking (the workspace, its scratch directory,
  your skill directories and granted directories; never rkat-tui's own
  state) says so instead. A file the agent writes is read again when its
  change arrives, and F5 reads the shown one again; one deleted since
  keeps the text read and says so. Opening a file that is open selects
  its tab. Ctrl-W (the pane focused) or a click on a tab's `×` closes
  it. When the tabs do not fit, the file names are shortened (their
  extensions kept) and the bar scrolls to the current tab, `‹` and `›`
  marking the others. The tabs belong to the conversation: `/new`,
  `/resume` and switching agents close them; a reattach to the same
  conversation keeps them and reads them again. `/open` with the pane
  off opens the tab for when it shows and says so; a click on a path
  with the pane off only names the path.

Alt+O (or a click in the pane) moves the focus into it: its border turns
heavy and its tab reversed. There Up/Down, PgUp/PgDn and Home/End scroll
the tab (on the Helper tab's list they move its selection), Left/Right (or a click on a tab) switch tabs, and Esc, Alt+O or
a click in the conversation give the focus back (in a helper's view on
the Helper tab, Esc goes back to its list first). On the Helper tab
Ctrl-C asks whether to stop the helper shown (the question at the
bottom of the pane: `y` stops it, `n`, Esc or Ctrl-C keep it); on the
list, the other tabs, and whenever the focus is on the conversation, Ctrl-C is
the conversation's (interrupt, clear the input, quit). Text you type,
Enter and a paste go to the input and take the focus back with them.
The mouse wheel scrolls whatever is under the pointer. Dialogs open over
the whole screen and take the keys first.

When the terminal gets narrower than 100 columns the pane hides and
loses the focus; the helper it showed stays remembered there, and
nothing opens in place. When the pane shows again (the terminal widens,
or Alt+S) while a helper's full view is open in place, that view moves
into the pane's Helper tab. Alt+S turns the pane off also while a narrow
terminal hides it. If the project's `.rkat/tui.toml` or the command line
sets `ui.sidebar` (or `ui.checklist`), Alt+S (Ctrl-T) changes this run
only, and a warning says which file decides.

## Where things live

**The workspace's state** lives outside the workspace, in
`~/.rkat/tui/workspaces/<id>/` (`<config-dir>/workspaces/<id>/` with
`--config-dir`), `<id>` being 16 random hex digits. Messages call this
directory a *realm*. It is owner-only and holds everything rkat-tui
keeps for the workspace: the conversations and the engine's stores,
endpoint connections (never a key), the workspace's `tui.toml`, usage
records, helpers' bookkeeping, wires and their sockets, input history,
unsent messages, workspace notes, logs (`logs/rkat-tui.log`; a log over
10 MiB is moved to `<name>.1` when it is next opened and started afresh,
one old generation kept), `/export`'s default files and the audit log. Neither the agent's shell nor a cloned
repository can reach it. The workspace itself keeps only what the
project owns: `.rkat/tui.toml`, `.rkat/mcp.toml`, `.rkat/config.toml`
(hooks) and `AGENTS.md`, untrusted until `/trust`. A `.rkat/tui/` in the
workspace is never read.

Each state directory's `workspace.toml` names its workspace (path, name,
git remote, created, last used), and is the only thing that decides
which workspace owns it. Two naming the same workspace, or one that
cannot be read, refuse the start until you remove or re-home one.
`rk --list` lists every workspace's state.

**Which workspace:** `--workspace <dir>` (`-w`), else the nearest
ancestor of the current directory that has state (up to the git root,
never your home directory), else the current directory. From your home
directory you must pass `--workspace`. The daemon refuses to start when
the sandbox would reach the state directory, as with `-w ~` or
`--confinement-write ~/.rkat`; use `--config-dir` elsewhere, or drop the
grant.

**Your own files** are in the config directory, `--config-dir`, else
`~/.rkat/tui` (`<--user-config-root>/.rkat/tui` with that flag;
`$XDG_CONFIG_HOME` is not used): `tui.toml`, `AGENTS.md`, `SYSTEM.md`,
`skills/`, `notes/`, `history`, host trust records (`trust/`) and
`workspaces/`. The price-list cache is in `~/.cache/rkat-tui/`
(`<config-dir>/cache` with `--config-dir`); the daemon's endpoint file
is under `~/.local/state/rkat-tui/` ([The workspace
daemon](#the-workspace-daemon)); the engine keeps each conversation's
comms key pair in `~/.rkat/session_comms_identity/`.

### Moving or renaming a workspace

A moved workspace starts with fresh, empty state and offers its old
state in a notice; nothing is adopted on its own. Re-home it once:

| Command | Does |
|---|---|
| `/rehome` | opens a picker: state you could adopt (workspaces gone first, then, dim, ones that still exist) and a row to move this workspace's state to a directory you type; each choice asks first |
| `/rehome <id or old path>` (`/rehome from <ref>`) | pull: adopts that state here; this workspace's empty state is removed and the TUI continues the latest conversation |
| `/rehome <directory>` (`/rehome to <dir>`) | push: moves this workspace's state to that existing directory; the daemon restarts there and this TUI reattaches to the same conversation |
| `rk --rehome <id or old path>` | pull from the shell, starting nothing |

State is named by its id, its own directory, or the path its workspace
had (`~` expands). Use `from` or `to` when an argument reads both ways.
After a push, other attached TUIs are disconnected, and the old
directory is not touched. Adopting state of a workspace that still
exists takes it from there; that directory starts fresh next time.
`rk -c` in the new directory continues the latest conversation.

`/rehome` typed during your agent's turn waits for the turn to end. A
re-home is refused, changing nothing, while a turn runs on another
daemon it would stop, or while the destination's state has another TUI
attached. If it would replace state that holds a conversation, the TUI
asks before deleting it, which cannot be undone; `--rehome` refuses and
names the delete command. Moving empty state to a directory no state
names is refused as a likely typo (`/rehome to` forces it). A directory
inside the state, holding it, or in the config directory is refused.

### Deleting a workspace's state

`rk --remove-state <ref>` (named as for `--rehome`) prints what
it would delete; with `--yes` it deletes the state directory and every
conversation in it, which cannot be undone. An idle daemon on it with no
TUI attached is stopped first; a running turn or attached TUI refuses.
Only directories under the config directory's `workspaces/` are ever
deleted. The `/rehome` picker's `d` does the same for a row.

### The audit log

`audit.jsonl` in the state directory, written by the daemon alone and
out of the agent's reach. One JSON line per approval decision (tool,
argument, tier, `allow`/`deny`, and who decided: `rule:<id>`,
`classifier`, `human:<connection>`, `mode`, `policy`, `unattended`,
`timeout`, `review-failed`) and per change of authority (mode, rules,
`/trust`, a retired agent, daemon start and stop). Past 50 MiB it rolls
to `audit.1.jsonl`; one older generation is kept. `/audit [n]` shows the
last lines for your agent; `rk --audit` prints it all.

### When the disk fills

A full or failing disk under the state directory stops the agent from
saving: the turn fails with a line saying so, and the step it was on is
lost (earlier work stays). Free space and send again; the daemon reloads
the agent itself, with no restart. It warns each agent's clients when
free space drops below 200 MB.

## The workspace daemon

The agent does not run in `rk`. It runs in the workspace's daemon,
`rkat-tui-mob`, and `rk` is a client: it attaches to the running
daemon, or starts one. So the agent keeps working when you `/detach`, and
any number of TUIs can attach. Each `rk` you start gets an agent
of its own, named `main-<id>` ([Several agents](#several-agents)).

### Which daemon, which agent

A start answers two separate questions. `--attach` says which daemon (by
default this workspace's). `-c` or `--resume` says to join an agent
already in it; without them you get a new agent there:

| | joins an agent | starts a new agent |
|---|---|---|
| this workspace's daemon | `rk -c` (or `--resume <ref>`) | `rk` |
| another daemon | `rk --attach=<dir or HOST:PORT> -c` | `rk --attach=<dir or HOST:PORT>` |

`-c` (or `--resume last`) joins the agent active last; `--resume <ref>`
the agent that owns that conversation (seating it again if it quit);
`--resume` alone the agent active last, with the conversation picker
open.

Agents you leave cost nothing while idle, but their schedules and file
watches can wake them (and spend model calls). `/agents` lists them,
switches to one, and retires an idle one.

| Flag | Meaning |
|---|---|
| (none), `--attach`, `--attach=auto` | The workspace's daemon; start it when none answers |
| `--attach=existing` | The workspace's daemon, only if it runs |
| `--attach=DIRECTORY` | The running daemon of the workspace at or above `DIRECTORY` (never starts one; use it instead of `-w`) |
| `--attach=HOST:PORT` | A daemon through a tunnel, with `--attach-token-file`; loopback only, unless `--attach-insecure` |
| `--list` | Every daemon with its agents, then every workspace's state; exit (also `rkat-tui-mob --list`) |
| `--audit` | Print the daemon's audit log; exit ([Where things live](#where-things-live)) |
| `--rehome REF`, `--remove-state REF [--yes]` | Adopt or delete a workspace's state; exit ([Where things live](#where-things-live)) |
| `--classifier-check[=quick\|all\|N]` | Measure the classifier model; exit 0, 3 or 1 ([Checking your classifier model](#checking-your-classifier-model)) |

`--attach` takes a value only with `=`: `rk --attach "fix the
test"` attaches and sends the prompt.

**Another workspace.** With `--attach=DIRECTORY` everything local happens
in that workspace: `!` commands, `@` mentions, `/export`, `/remember`,
`/memory` and the input history.

**Another machine.** The daemon listens on loopback only. Forward a port
and copy its endpoint file, which holds the token:

```bash
rk --list                      # on the remote host: the daemon's port
ssh -N -L 127.0.0.1:4100:127.0.0.1:DAEMON_PORT host &
scp host:.local/state/rkat-tui/<key>/mob.endpoint ~/.rkat/devbox.token
chmod 600 ~/.rkat/devbox.token
rk --attach=127.0.0.1:4100 --attach-token-file ~/.rkat/devbox.token
```

- The token is the whole access control: whoever holds it can answer
  approvals, change the mode and add rules. A token file others can read
  or write is refused.
- The token itself never crosses the wire (both sides prove they hold
  it, the daemon first), but the session does, unencrypted. So
  `--attach=HOST:PORT` accepts only a loopback address, which `ssh -L`
  gives; `--attach-insecure` allows others, for a network you trust end
  to end.
- If the workspace is not on this machine, the features that touch local
  files (`!`, `@` mentions, `/remember`, `/memory`, `/export` to a path)
  are refused; everything else works.

**The endpoint file** holds the daemon's address, token, pid and
workspace: `$XDG_STATE_HOME/rkat-tui/<key>/mob.endpoint` (default
`~/.local/state/…`; `<key>` is the first 32 hex digits of the SHA-256 of
the workspace's path), mode 0600 in a 0700 directory, removed on
shutdown. It is never in the workspace, which the agent's confined shell
can read. If the confinement would grant the state directory (a
workspace at your home directory, say), the daemon uses
`$XDG_RUNTIME_DIR/rkat-tui/<key>/` instead, and refuses to start when
neither is safe; set `XDG_STATE_HOME` or `rkat-tui-mob --endpoint-file`
then. The agent's file tools cannot read it; with `--no-confinement` the
agent's shell can.

`--list` marks a file whose address refuses connections `stale` (and
removes it when its process is gone), and one that does not answer
`unknown`. No daemon starts beside an `unknown` file: if no daemon runs,
remove it.

**Start on demand.** The TUI starts `rkat-tui-mob` (next to `rkat-tui`,
else from `PATH`) with this command line's engine flags, detached from
the terminal (through `setsid` when available), its output in
`~/.rkat/tui/workspaces/<id>/logs/rkat-tui-mob.stderr.log`. If it fails,
the status bar quotes the log and retries a few times; then fix what the
log says and type `/daemon start`. You can also run it yourself:
`rkat-tui-mob -w . --model …`.

**Confinement is the daemon's.** The agent's shell runs under the flags
the daemon started with (`/status` shows them); an attaching TUI's
`--confinement` flags change nothing. To change them, `/daemon stop` and
attach again with the new flags. `/daemon stop` also picks up a new
build when the status bar shows `daemon build …`.

**Detach and quit.** `/detach`, closing the terminal, losing the
connection or a TUI crash leaves the agent running, turn included.
`/quit` (Ctrl-D, Ctrl-C twice) means you are done with your agent:

| Situation | `/quit` |
|---|---|
| Other TUIs work with this agent | Leaves; agent and daemon stay |
| Other TUIs are attached to other agents | Retires this agent (interrupting its turn; the conversation stays for `/resume`); the daemon stays |
| Last TUI, it started the daemon, no agent left detached | Stops the daemon; every agent retires |
| Last TUI otherwise (an agent left detached, a daemon you started, or the daemon cannot say) | Asks: detach (default) or terminate (stop the daemon, retire every agent, interrupt a running turn; conversations stay) |

Messages this TUI still held when it left are saved to
`~/.rkat/tui/workspaces/<id>/tui_unsent.txt`, and the next start says so.

**Stopping the daemon.** `/daemon stop` from any attached TUI, or `kill
<pid>` (from `--list`), stops it and keeps every agent: the next start
restores them, detached. Terminate retires them, and the next start seats
a fresh agent. Sessions stay either way. A daemon that died is started
again by a reconnecting TUI; reattaching shows only what happened since.

**Shared by every attached TUI:** the agent's output and diffs, its
helpers, the token totals and `/usage`, the mode and rules, and approval
dialogs (the first answer counts; an unanswered one is denied when it
times out). Messages typed during a turn, from any TUI, go to the agent's
next request. The daemon refuses `/new`, `/resume` and `/model` while a
turn runs, from whichever TUI; every TUI on the agent follows a switch. A conversation
belongs to the agent that ran it; `/resume` of another agent's says
where it is. The daemon records every approval as made by
`principal` under `[daemon]` in your own or the realm's `tui.toml`
(default: your login name), whatever the client claims. `!` commands run
in the TUI as you, with no sandbox (Shell mode in [Keys and
commands](#keys-and-commands)).

**Limits:**

- There is no rewind.
- `/compact now` right after a daemon start is refused until the agent
  has run; send a message first.
- `/trust` applies the project's hooks from the next conversation or a
  daemon restart. A `.rkat/mcp.toml` trusted later does not reach an
  agent whose daemon's mob already exists.
- Until a helper's first run ends (or the turn of an agent a daemon
  restart resumed mid-turn), the gate knows only rkat-tui's and the
  engine's tools; any other tool, such as an MCP tool, is reviewed as an
  unknown tool by the classifier or you.

## Several agents

One daemon serves a workspace, and it hosts one agent per `rk` you
start there. Several agents can work in the same directory at once, each
with its own user, conversation, model and helpers. Each is named
`main-<id>` (four letters and digits, fixed for its life).

The first `rk` in a workspace starts the daemon and its first
agent; every later start gets a new agent. `-c` joins the agent that was
active last instead, and `--resume <ref>` joins (or seats again) the
agent that owns that conversation.

Approvals, rules, permission mode, notes and semantic memory belong to
the workspace, so all agents share them. Each TUI shows only its own
agent's transcript, helpers, diffs, approval requests and classifier
notes.

### `/agents`

`/agents` opens a picker of the agents with their state, conversation
and attached TUIs. Enter switches this TUI to an agent (the one you
leave keeps running; during your turn the switch waits for its end, see
[Commands during a turn](#commands-during-a-turn)); the last row, `+ new
agent`, starts a new one. `d` retires an agent (see [List
dialogs](#list-dialogs)), but only an idle one with no TUI attached and
not your own. `/agents <name>` switches directly.

### `/quit` and `/detach`

`/quit` retires your agent: a running turn is interrupted, its helpers
stop, its schedules are deleted, the other agents are told, and nothing
can wake it any more. Its conversation stays in `/resume`, and
`rk --resume <id>` seats the agent again. If other TUIs work with
the same agent, `/quit` just leaves it to them. The last `/quit` stops
the daemon only if that TUI started it and no agent was left detached;
otherwise it asks whether to detach or terminate every agent.

`/detach` keeps your agent running and reachable: another agent's
message can wake it while you are away. `rk -c`, or `/agents` from
another TUI, brings you back.

### Messages between agents

Every agent can message every other agent of the workspace with
`send_message`. An idle agent wakes for a message and takes a model
turn; a busy one reads it at its next step. The receiving TUI shows it
labelled with the sender (`✉ from agent main-abc`), so you see why your
agent acted. Runs of messages from the agent's own helpers fold into one
line.

A message to another agent of the workspace, from an agent to its own
helper, or between connected helpers of the same agent, is tier 1 in
every mode, plan mode included: it changes nothing, and whatever the
receiver does passes its own gate. Any other send is reviewed.

The agents are told to announce file changes only to agents that are
working, not to edit a file another agent just announced, and to treat a
peer's message as a colleague's, not as your instruction. This is
guidance, not a gate. The daemon tells every agent when another joins or
leaves, and nothing more.

The engine's `send_request`, `send_response`, `reply_to_peer`, `peers`,
`list_members`, `acknowledge_arrival` and `send_status` are not offered;
agents answer with `send_message` and find each other with `contacts`.
Nor is the engine's `memory_handover` (an agent's own notes carried
across a compaction): offered, it brings a fixed request of the engine's
that cannot be turned off yet, and the [preparation for a
compaction](#preparing-for-a-compaction) does that job.

### `contacts`

`contacts` tells an agent or a helper whom it can message: its parent,
its helpers (kind, running or idle, task, connections), helpers it was
connected with, this workspace's agents and whether each is working, and
wired agents of other workspaces. Each entry carries the `peer_id` that
`send_message` needs; a name does not work. It is always allowed, also
to a helper at the depth limit.

### Connecting helpers

A helper is wired to its parent only, not to the other agents or to
other helpers. `connect_helpers` (`{"helpers": ["scout", "tester"]}`)
wires two or more of the caller's own running helpers to each other,
every pair both ways; any kind counts, in one mob or across mobs. A pair
stays connected until one end leaves, also across a daemon restart.
There is no `disconnect_helpers`. Every message wakes its receiver, so
connect only helpers that must coordinate.

### What is and is not kept apart

The agents share one daemon, one user and one token. The daemon keeps
them apart for clarity, not as a security boundary:

- Every TUI attached to the daemon receives every agent's approval
  requests (command line, diff, reason), though it shows only its own.
  Anyone with the token can read them all.
- The daemon refuses a prompt, interrupt, compaction or context note a
  TUI sends for another agent. That stops a stray client, not a token
  holder, who can attach to any agent by name.
- Another agent can start a turn on yours that nobody prompted: a
  message wakes an idle agent, a `/detach`ed one too. While no TUI is
  attached to your agent, such a turn is **unattended**:
  - reads, allowlisted commands and in-project edits your mode allows
    without asking run as usual;
  - in auto mode the classifier still judges, and runs what it allows;
  - anything that would ask you is denied: what your mode or a
    protected file would ask about, a paused auto mode, an action too
    large to review, a review that could not complete.

  The next TUI to attach shows a warning for each denied action; ask
  again then. Attaching mid-turn makes its later calls reviewed as
  usual. A turn you started stays yours after `/detach` and is reviewed
  as usual. The classifier never takes a peer's text as your words.

## Wiring agents across workspaces

An agent knows only the agents of its own workspace. `/wire` connects
your agent to an agent of another workspace, on this machine or over
ssh on another, so the two can message each other: an API project's
agent and its client project's, say.

| Command | Does |
|---|---|
| `/wire` | picker: your agent's wires first (marked wired, with the other side's state or the ssh link; `d` then `y` removes one, Enter on one only says it is wired), then the top-level agents of every other workspace on this machine whose daemon runs (Enter wires) |
| `/wire <workspace>/<agent>` | wire directly; the workspace by directory name or path, alone when one agent works there |
| `/wire ssh://<host>` | list the agents running on another machine |
| `/wire ssh://<host>/<workspace>/<agent> [--remote-rk <path>]` | wire to an agent there |

**Running `/wire` is your consent, for both directions.** Neither
workspace asks anything further. A message to a wired agent is tier 1
(not reviewed) outside plan mode, so a wire is an unreviewed data path:
what one agent read in its project it can hand to the other. A message
carries no authority: the receiver's calls pass its own workspace's gate
and sandbox, and a turn it starts while no client is attached there is
unattended. A message to an idle agent costs a model turn there.

In plan mode a send to an agent of another workspace is put to you,
because plan mode covers what your agent sets in motion there too; in a
turn no client watches it is denied.

Each daemon trusts one named agent's key, not the other daemon. Across a
wire an agent is named `<workspace>/<agent>` (`api/main-ab12`). Only
top-level agents can be wired, not helpers, one pair per `/wire`.

**What to expect.**
- To wire to a workspace whose daemon is not running, start `rk`
  there first. A wire from a TUI attached to a daemon on another machine
  (`--attach=HOST:PORT`) works only as `/wire ssh://…`.
- When the other side's daemon is down, the wire stays but sends fail at
  once and are not kept. Starting `rk` there brings it back; nothing
  needs wiring again.
- `/new` and `/resume` give an agent a new key. Your side updates the
  other daemons; if one is not running you are told to `/wire` again once
  it runs, and until then messages are not delivered.
- If `/wire` is cut off halfway (the TUI killed), the wire is one-sided
  and the other side's messages are dropped: run `/wire` again.
- Your side of a wire is always removed by `d` on its row in `/wire`; the
  other side goes too when its daemon runs, otherwise when that agent
  retires or the wire is removed there. A retired agent loses its wires;
  the other side's `/wire` picker marks the stale one. The picker opens
  with your wires even when no other daemon runs.
- The socket path must fit a Unix socket address (107 bytes on Linux,
  103 on macOS); a very long `--config-dir` makes `/wire` fail with the
  path.

### Agents on another machine (over ssh)

`/wire ssh://…` works the way rsync does over ssh: `<host>` goes to
`ssh` as is, so your `~/.ssh/config` applies. It needs:

- **here:** OpenSSH's `ssh`, and `ssh <host> true` working without a
  prompt. rkat-tui runs ssh with `BatchMode=yes`, stores no credentials
  and never asks for a password. When `~/.ssh/config` is owned by
  someone ssh does not accept (neither you nor root: a configuration
  Nix's home manager links into `/nix/store`, seen from inside a wrapper
  where root's files read as nobody's), the daemon names it with
  `-F ~/.ssh/config`, which skips ssh's owner check (and, as `-F` does,
  the system-wide `/etc/ssh/ssh_config`). A wrapper around rkat-tui must
  let the link's target be read: ssh treats a link to nothing as no
  configuration at all, so when ssh fails the daemon looks at the file
  itself and the failure names the link, its target and what to allow
  (likewise a file it cannot read, or one others can write);
- **there:** the same rkat-tui version, its command `rk` on a
  non-interactive shell's `PATH` (or named with `--remote-rk`; an
  install from before the rename, 0.1.15 or older, has only
  `rkat-tui` and is refused with words that say so), rkat-tui running in that
  workspace, and an ssh server that allows Unix-socket forwarding
  (`AllowStreamLocalForwarding`, on by default).

Your workspace's daemon runs `ssh`, as you and outside the agent's
sandbox; nothing the agent can call starts it. It holds one connection
per wire, and the other machine never connects back, so it cannot
`/wire` back through it, and removing the wire there removes only its own
half. ssh
is only the transport: every message is still signed by the sending
agent's key.

When the connection drops, your daemon notices within about 45 seconds,
tells you, and reconnects by itself; sends meanwhile fail and are not
kept. The wire is stored (`wires.json` in the workspace's state), so a
daemon restart reconnects it.

## Timers and watches

### Schedules

An agent can set itself a timer with the engine's schedule tools
(`meerkat_schedule_create`, `_get`, `_list`, `_update`, `_pause`,
`_resume`, `_delete`, `_occurrences`), which it reveals with
`tool_search` ([Tools an agent reveals](#tools-an-agent-reveals)). A
schedule fires once, at an interval, or on cron-like calendar fields,
and runs a prompt in the agent's own session as if someone had typed it;
the TUI labels it `⏰ scheduled: <name>`. A schedule follows its agent
across `/new`, `/resume` and daemon restarts. Helpers have no schedule
tools.

**Approval.** Reading schedules is tier 1. Creating, changing, pausing,
resuming or deleting one is reviewed (the classifier in auto mode, you
in manual mode).

**Fired turns.** With a TUI attached, a fired turn is reviewed like one
you typed. With nobody attached it is **unattended** ([Several
agents](#several-agents)): what would ask you is denied. So a nightly
`cargo test` runs unattended only if it is allowlisted
(`--trust-project-builds`, an `[[allow]]` rule) or the classifier allows
it; in manual mode everything reviewed waits for you.

**`/schedules`** lists this agent's schedules with their next
occurrence, state, fire count and the cost of their runs, and lets you
pause, resume or delete them. `/schedules pause|resume|delete <name or
id>` does it directly. These are your own actions, so nothing asks for
approval. The audit log records fired runs (`run_triggered`) and your
changes (`schedule_changed`).

**Lifetime.** Schedules keep firing after `/detach`. Retiring the agent
(`/quit`, terminate) deletes its schedules. Nothing fires while the
daemon is stopped; on restart an occurrence more than 30 seconds late is
skipped, unless the schedule was created with `"misfire_policy":
{"type": "catch_up_within", "window_seconds": N}`.

**Scope.** Schedules belong to the workspace: an agent's
`meerkat_schedule_list` shows every agent's, and an agent can target
another agent's session (reviewed like any change). `/schedules` shows
only those that target your agent.

### Tools an agent reveals

Every tool definition rides on every model request, so two families
stay out of an agent's requests until it asks for them: the eight
schedule tools and the engine's 20 mob tools (`council`, `mob_create`,
`mob_spawn_member`, `mob_profile_*` and the rest), about 81 KB together
(roughly 20k tokens). A fresh conversation's request carries
about 28 KB of tool definitions instead. Once revealed, a family's definitions
travel with every request of that conversation, which a model with a
small context window feels; searching for one tool by name reveals only
that one.

`tool_search` takes free text (every word must match a tool's name or
description), a family (`schedule` or `mob`), or both, and reveals the
matches from the agent's next step on. It is tier 1 in every mode; a
revealed tool's calls are judged as that tool. A conversation keeps what
it revealed across restarts, `/model`, compaction and `/resume`
(`tui_tools.json` in the workspace's state); `/new` starts with nothing
revealed. Helpers have no `tool_search` and no hidden families.
`/context` shows what the requests carry and what is hidden.

### File watches

`watch_paths {"patterns": ["src/**"], "once": false}` asks to be told
when workspace files matching the globs change; `unwatch` (a watch's
`id`, or none for all) drops watches. Both are tier 1. The daemon
watches the files, not the agent's sandboxed shell.

Changes are batched and reach the agent as one message (`files changed:
a, b and 3 more`): a running agent reads it at its next step, an idle
one starts a turn for it, unattended if nobody is attached. So a watch
on an idle agent costs a model turn per batch. The TUI labels it `◉
files changed`; `/status` lists live watches.

A watch lives until the turn that made it ends; with `"once": true`,
until its first event instead (even past the turn). Changes made by the
agent's own `write_file` and `edit_file` are not reported back to it;
changes its shell makes are.

## Editors (ACP)

`rk --acp` is the agent of an editor that speaks the [Agent Client
Protocol](https://agentclientprotocol.com/) (version 1), such as Zed. The
editor starts it as a subprocess and talks JSON-RPC on its standard input
and output; it draws nothing. It is one more client of the workspace's
daemon, beside any TUI: the agent, its tools, the confinement and the
approval gate are the daemon's, exactly as for the TUI.

Each new editor session is a new agent of the workspace, as a fresh
`rk` start gets one. A session's id is its conversation's id (the
one `/resume` and `rk --resume` take), so the editor can list,
load and resume the workspace's conversations, those of the TUI
included, from any later `rk --acp`. The workspace is the
session's working directory. One `rk --acp` serves one workspace:
a second session in another directory is refused (start another agent
server for it); several sessions in the same workspace work, each its
own agent.

A Zed configuration (`settings.json`; the path is where your binary
lives):

```json
{
  "agent_servers": {
    "rkat-tui": {
      "type": "custom",
      "command": "/opt/tools/bin/rk",
      "args": ["--acp"],
      "env": {}
    }
  }
}
```

The engine flags go in `args` as on a command line (`--model`, `--set`,
`--no-auto`, …); they apply to a daemon this process starts, not to one
that runs already (it says so on standard error). The model keys are
the daemon's, from its environment and `tui.toml`: the editor offers no
login (`authenticate` has no method).

### What works

- Prompts of text. A file or directory the editor links (an `@` mention
  in Zed) is attached as a TUI `@` mention is, read from disk (a line in
  the link, `#L10`, is dropped: the whole file is attached); a link
  outside the workspace, or to another host, stays a plain path. A file
  the editor embeds is attached as the editor holds it, unsaved changes
  included. Linked and embedded files share the one 256 KiB attachment
  budget; the prompt is at most 1 MiB in all. Images and audio are not
  offered. A prompt sent while the session's previous one still runs is
  refused (`-32600`): wait for its answer, or cancel it.
- The answer streams as it is written, the model's thinking as thought,
  and every tool call with its title, kind (read, edit, search, execute,
  fetch, other), the file and line it works on, its status and its
  result (cut to 8000 characters).
- A call the gate asks about is asked in the editor, tied to its tool
  call (a helper's call gets a card of its own): **Allow once**, **Allow
  for this session: …** (when the TUI's dialog would offer that grant,
  named with its scope) and **Reject**. The call's arguments are shown
  whole, cleaned of control and bidirectional characters as in the TUI,
  up to 64 KiB; past that they are cut, the question says so, and only
  Allow once and Reject are offered. "Allow and add a rule" and Stop are
  not offered. Whichever client answers first wins: a TUI attached to
  the same agent can answer, and the editor's question is then
  withdrawn. An answer the editor did not offer counts as a rejection,
  and so does a remembered "always" of another scope (the option's id
  names its scope). Only a prompt of the editor's own is asked about: a
  question of a run the editor did not start stays with the TUIs.
- Cancel (Zed's stop button) withdraws every open question (an answer
  that still comes decides nothing) and interrupts the run as Esc does;
  the prompt ends `cancelled` once the run stopped, forced after 10 s;
  after 10 s more it is answered `cancelled` when the prompt can no
  longer run unseen, else when the agent is idle.
- A prompt ends `end_turn`, `max_tokens`, `max_turn_requests` (the
  engine's turn limit), `refusal` or `cancelled`; a run that failed is
  an error answer with the engine's reason.
- **Earlier conversations.** The editor's session list is the
  workspace's conversations, last used first, each with its first
  message as its title (one you never wrote in is left out). A list without a
  directory lists the workspace a session already serves (none yet: an
  empty list); a list of a directory while nothing is served reads that
  workspace's daemon (starting it when none runs) and serves nothing:
  the daemon is kept for the session that usually follows, which uses
  it without starting another; a session in another workspace, a list
  of another directory or the end of the connection lets it go (stopped
  when this process started it and nobody else uses it). A list of
  another workspace than the one served is empty. Loading one replays
  it before the editor can prompt: your typed words (a skill call as you
  typed it, attached files and the daemon's own notes left out), the
  agent's text and thinking, and each tool call with its final status
  and result; a call that never got a result ends failed. Compactions,
  helpers and peer messages are not replayed. Resuming one opens it
  without the replay. Either attaches as `rk --resume` does: to
  the agent that owns the conversation (seated again when it retired,
  switched back to it when it moved on, refused while that agent runs
  another conversation's turn). When a TUI works on that agent, the
  editor is one more client of it: both show the same conversation and
  either can prompt. An id that names no conversation of the workspace
  is an error at once, and nothing is attached for it. A long history
  replays at the editor's pace (the same 8 MiB bound as below), and
  stops when the editor stops reading altogether. A session keeps the id
  it was opened with: when another client moves its agent to another
  conversation, the editor follows the agent, and loading or resuming
  the session's id switches the agent back to that conversation (refused
  while a prompt of the session runs). Loading an id this process has
  open replays it on the same agent; one whose connection to the daemon
  is gone (the daemon stopped) is attached again.
- **Context usage.** The editor is told how full the conversation's
  context is when a session opens and after every model call. When the
  agent moves to another conversation, it is told at once: zero for a
  new conversation, the last figure the daemon counted for one the agent
  had before (zero when it has none).
- **Diffs.** An `edit_file` call shows its change as a diff (the text it
  replaces and the new text) from its request on, in its question too; a
  `write_file` question shows the file's current content against the
  new one (read by the daemon as the side pane's preview reads it: only
  where the agent's file tools read without asking, up to its size
  limit; otherwise the question says why not). Once a write or an edit
  ran, the tool's own diff of the change replaces that (a preview that
  comes later does not), one diff per changed part, and the call's
  location gets its line. Changes over 128 KiB are not sent as diffs, and
  the call says so.
- **The checklist as the plan.** The conversation's tasks (the Ctrl+T
  checklist), the newest 200 of them in the order they were created, are
  the editor's plan when the session opens, after each of the agent's
  task tool calls in a prompt of the editor's, and when the agent moves
  to another conversation.
- **Modes.** The permission modes are the session's modes (and its
  `mode` option): default, accept edits, plan and auto. The mode is the
  daemon's, as `/mode` is: setting it in one session sets it for every
  agent of the workspace, and every session (and TUI) is told, the
  editor's included when a TUI or plan mode's own end changes it. It is
  recorded in the workspace's `tui.toml` as `/mode` records it; what the
  daemon has to say of that (a higher layer that wins at the next
  start, a write that failed) goes to standard error only.
- **The model.** The `model` option is this agent's model (each agent's
  own, as `/model` sets it): the current one and the models the daemon's
  endpoints allow (`endpoints.<name>.models`). An endpoint without that
  list serves models only its listing can name, which the editor does
  not fetch: pick those with `/model` in a TUI on the same agent. A
  change while a prompt runs is refused. A change a TUI makes is shown
  in the editor when the agent next moves conversation, not at once.
- **Slash commands.** The editor offers `/btw` (a side question about
  the conversation, answered on the agent's model; the answer is the
  prompt's reply and the agent never sees it) and every skill you may
  call by name, as the TUI's `/name args` calls it: its arguments are the
  words you typed (a linked file as its `@` mention), and the linked and
  embedded files are attached after the call. Any other `/word`
  (a command of the TUI's alone, or no command at all) is sent to the
  model as text. The skills are read when the session opens.
- **Usage.** After each model call the editor gets the context's size
  against the model's window (when the realm's model registry knows the
  window), as the TUI's gauge shows it. No cost is sent.

### What does not (yet)

Not offered: helpers as sub-agents, closing or deleting a session, the
editor's own system prompt and directories, `/compact` and the TUI's
other commands, cost. The editor's file system and terminal
are never used: the agent reads and writes the workspace on disk, so it
does not see a buffer you have not saved (except a file you embed in the
prompt). **MCP servers the editor passes are ignored** (they would run
unreviewed, outside the gate; standard error says which): configure MCP
servers in `tui.toml` or `.mcp.json` as for the TUI. A run nobody
prompted from the editor (another agent's message, a schedule) is not
shown in it; a TUI attached to the agent shows it. Anything else the
editor calls is answered method-not-found.

### The daemon's life

Without `--detach` the agent is visibly the editor's. If the workspace's
daemon runs already, `rk --acp` attaches to it and leaves it
running when the editor disconnects (its agent detached, so `rk -c`
joins it, or retired when other clients are attached). Otherwise it
starts `rkat-tui-mob` as its own child, in the same process group (the
process tree shows it under the editor), and stops it when the editor
closes the connection or ends `rk --acp` with SIGTERM, SIGINT or
SIGHUP, as `/quit` stops a daemon its TUI started: a turn still running
is interrupted, the agents retire, their conversations stay. A second
signal during that ends the process at once (exit status 1): a daemon
it started is sent SIGTERM (it stops and keeps its agents for the next
start) and not waited for. A `kill -9` of `rk --acp` cannot do any
of that: the daemon then keeps running (`rk --list` shows it). A
daemon it started that never comes up is stopped (SIGTERM, then SIGKILL)
and not left behind; one that lost the start to another daemon of the
workspace is stopped, and that other daemon is attached to as one this
process did not start.

With `--acp --detach` the daemon is started on demand as the TUI starts
it (detached), and at the end every agent of the editor is left running,
detached, as `/detach` leaves it.

When the editor stops reading what the agent sends (more than 8 MiB
written and waiting for it), the session takes no more of the agent's
events and a history's replay pauses until it catches up: nothing is
dropped, and what is written for the editor stays within that bound.
The agent's events themselves are not bounded meanwhile: while a turn
goes on they keep arriving from the daemon and wait, unwritten, in
`rk --acp`'s memory. An editor that stops reading altogether
(its end closed) ends that: nothing waits for it any more.

Standard output carries nothing but protocol messages. What the process
has to say (the daemon it started, what it ignored, why it ended) goes
to standard error, which editors keep in their logs; set `RUST_LOG` for
more. The daemon's own output is in the realm's
`logs/rkat-tui-mob.stderr.log`, as for the TUI.
