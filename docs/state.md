# Stored state

Every file and directory rkat-tui reads or writes outside the workspace's
sources. From release 0.1.0 on these formats are a contract: a
workspace's state written by a tagged build from 0.1.0 on must keep
opening with every later build (nothing older is supported), and a change
that would break that needs the owner's explicit yes (`CLAUDE.md`,
"Stored state"). The engine's own files inside a realm are Meerkat's
contract, listed at the end. `src/state_fixtures.rs` opens the copies of
these files in `tests/fixtures/state-0.1.0/`, as 0.1.0 wrote them, with
the readers of the current build: that test is the guard.

"Atomic" means `paths::write_atomic`: a temporary file in the same
directory, synced, renamed over the target; `Private` is mode 0600, and a
target reached through a symlink below the caller's trusted root is
refused.

## Where the directories are

| Name | Resolved as |
|---|---|
| `<config>` | `--config-dir`; else `<--user-config-root>/.rkat/tui`; else `$HOME/.rkat/tui` (`$XDG_CONFIG_HOME` is not used; no home: `HomeError::NoConfigDir`). `src/bootstrap/dirs.rs` |
| `<cache>` | `<--config-dir>/cache`; else `<--user-config-root>/.cache/rkat-tui`; else `$XDG_CACHE_HOME/rkat-tui`; else the platform cache dir + `rkat-tui` (`~/.cache` on Linux, `~/Library/Caches` on macOS); else `<config>/cache`. `src/bootstrap/dirs.rs` |
| `<state>` | `$XDG_STATE_HOME` when absolute, else `~/.local/state`, then `rkat-tui/<key>/`, `<key>` the first 32 hex digits of SHA-256 of the canonical workspace path; `$XDG_RUNTIME_DIR/rkat-tui/<key>/` when the agent's confined shell would be granted the state dir; `--endpoint-file` names the file itself. Not moved by `--config-dir`. `src/daemon/endpoint.rs` |
| `<realm>` | `<config>/workspaces/<id>/`, `<id>` 16 random hex digits drawn once per workspace, directories 0700. Which workspace owns a realm is its `workspace.toml` alone (`src/bootstrap/realm_home.rs`). |

## `<config>` (default `~/.rkat/tui`)

| Path | Format | Written by | Losing it loses |
|---|---|---|---|
| `tui.toml` | TOML, `config::file::RulesFile` (the user level) | the user; and the daemon on the user's command (owner's decision, 2026-11-15): `/set … --user`, `/unset … --user`, the `--user` forms of `/compact prepare`, `/auto model`, `/mode`, `/permissions add`, `/permissions`' `A`, `n` and `r` in every workspace (`config::write::SettingsFile`: one key changed in place, comments and layout kept, atomic replace keeping the file's mode, a symlink refused, `flock` on `<config>` against other daemons) | user settings |
| `AGENTS.md` | Markdown (user-scope instructions) | the user (`/memory user` opens an editor) | user data |
| `SYSTEM.md` | Markdown, replaces the base system prompt | the user; the client creates a stub (plain write) | user data |
| `skills/<name>/SKILL.md` | Markdown with YAML frontmatter (`name`, `description`), Meerkat's or Claude's skill format; the directory is a skill source of every agent, read by the daemon at each session build through its converted copy in the realm's `skills-mirror/` (`bootstrap::skills`, a load-time default never written to a realm's `config.toml`) | the user only | user data |
| `notes/<slug>.md` | Markdown, one user-scope note each (`memory::NoteStore`) | daemon (`note_save`, `note_forget`), the user | user data |
| `notes/MEMORY.md` | Markdown index of the notes | daemon, atomic | nothing (rebuilt on every note write) |
| `history` | text, one escaped prompt per line, at most 1000 (`ui::history`) | client: appends (0600), rewrites atomically | prompt history |
| `trust/<key>.toml` | TOML, `bootstrap::trust::RecordFile { workspace, files: path → sha256 }` (the key `.claude/skills`, unreleased, holds the digest of that directory's skills as `/trust` showed them, `bootstrap::skills::mirror::digest`; the keys `.mcp.json`, `.cursor/mcp.json` and `.vscode/mcp.json`, unreleased, hold those files' SHA-256 as any project input under `mcp.project_files`, `bootstrap::mcp_import`: new entries of the same `files` map, so a record of an older build opens unchanged); `<key>` = first 32 hex digits of the SHA-256 of the SHA-256 digest of `realm\0<id>` | daemon (`/trust`), atomic Private | project trust (`/trust` again) |
| `workspaces/` | one realm per workspace (below) | both | everything below |
| `workspaces/.lock` | empty file, exclusive `flock` while realms are created or re-homed | both | nothing |

## `<cache>`

| Path | Format | Written by | Losing it loses |
|---|---|---|---|
| `pricing-cache.json` | JSON `pricing::CacheFile { fetched_at, models }`, kept 7 days | client, atomic (mode default) | nothing (fetched again) |

Model lists are kept in memory only.

## `<state>` (`~/.local/state/rkat-tui/<key>/`)

| Path | Format | Written by | Losing it loses |
|---|---|---|---|
| `mob.endpoint` | one-line JSON `daemon::endpoint::Endpoint { address, token, pid, workspace, started_at }` | daemon (temporary file, fsync, rename; 0600 in a 0700 directory), removed at its stop; clients read it | nothing (a running daemon is no longer found by its clients; they start another, which the realm lease refuses until the first stops) |

`--attach-token-file` names a file of the user's that the client only
reads (refused when group or others may read it).

## `<temp>` (the daemon's temp directory, usually `/tmp`)

| Path | Format | Written by | Losing it loses |
|---|---|---|---|
| `rkat-tui-<12 hex>/` | a directory, mode 0700, one per agent: the first 12 hex digits of SHA-256 of `<realm root>\0<agent name>` (`approval::scratch`); its contents are whatever the agent's shell and tools put there (it is their `TMPDIR`) | daemon (created at the agent's seat, removed at its retire and at the daemon's stop); the agent | nothing kept: temporary files by design |

## `<realm>` = `<config>/workspaces/<id>/`: rkat-tui's files

| Path | Format | Written by | Losing it loses |
|---|---|---|---|
| `workspace.toml` | TOML `realm_home::Manifest { path, name, git_remote?, created, last_used }` | both (made by the first start; `last_used` by the daemon once it serves and on every client's attach, `realm_home::record_use`; `/rehome`), atomic Private | the link from the workspace to its realm (the realm is orphaned) |
| `tui.toml` | TOML `RulesFile`, the realm layer; rkat-tui writes rules, `[auto] mode`, `[auto] classifier_model` (`/auto model`, as `endpoint:model`), `[auto] allow` statements the user allowed "always" in `/permissions` (Blocked's `e`, In force's `n`; and removes them there), `[auto] compact_prepare` (`/compact prepare <text>`; an empty one, `/compact prepare off`, is off for the workspace over the lower layers; removed by `/compact prepare default`) and `compact_prepare_at` (`/compact prepare at <threshold>`, removed by `/compact prepare at default`), `[ui] checklist`, `[ui] sidebar` (Alt+S, `/sidebar`), and `[confinement] extra_write` entries the user granted "always" in `/permissions`' Blocked section (`config::write::SettingsFile`: one key changed in place, comments and layout kept, `flock` on `<realm>`; every scalar setting by `/set`) | daemon, atomic Private; the user may edit | rules and settings |
| `conversations.json` | JSON `daemon::conversations::Log { sessions: [Entry { session_id, agent, started_at, last_used }] }`; read strictly (a bad file stops the daemon's start) | daemon, atomic Private | the `/resume` list (the sessions themselves stay in the engine's database) |
| `audit.jsonl`, `audit.1.jsonl` | JSON lines `daemon::audit::Line` (since 0.0.5 a reviewed decision may carry an optional `review` object: `stage`, `verdict`, `rule`, `latency_ms`, `input_tokens`, `output_tokens`; older lines have none); rotated at 50 MiB, one generation kept | daemon appends (0600, no symlink); clients read (`/audit`, `--audit`) | the audit record |
| `tui_usage/<session>.toml`, `tui_usage/schedule-<id>.toml` | TOML `daemon::usage::Record` (totals per model, the helpers' share, the last call's context, and an optional `[cost.compactions]` table: the compaction summaries' share by model, `measured` and `estimated`, left out when there is none, so a file from before it reads as it did); an unreadable file is set aside as `*.corrupt-<secs>` | daemon (written behind, at run ends and stop), atomic Private | cost and usage history |
| `tui_user_words/<session>.json` | JSON `daemon::conversations::WordsFile { version: 2, session, words: [text], kept?: [text], transcript: approval::transcript::StoredTranscript { slots: [{kind: "user", text} \| {kind: "context", text} \| {kind: "action", id, name, args, verdict?} \| {kind: "omitted", users, actions, notes}] } }`; version 1 (0.0.22 to 0.1.19) is `{ version: 1, words, kept? }` and is still read. `words`: the user's typed messages the approval classifier's transcript of the conversation keeps (its budget: 32 KiB, each at most 8 KiB as shown to it), oldest first; `kept`: the older messages the classifier's model chose to keep when the budget pushed them out (`approval::standing`, at most 8 KiB; absent means none); `transcript` (unreleased): the whole reasoning-blind transcript as the classifier was shown it (the user's words, context notes, the agent's and its helpers' calls with their verdicts, `[omitted]` gaps; at most 32 KiB of actions and notes), `session` the conversation it is of. A seat of a stored conversation restores a version 2 file of its own conversation and reads nothing of the session; a version 1 file, one of another version or whose transcript does not parse (logged) is rebuilt from the stored session with its words (the session read whole) and stored as version 2; absent, unreadable, not parsing or naming another conversation (logged) means no words: the classifier then has none of the conversation's earlier messages as the user's (they are context lines). These words, and the user lines of `transcript`, are the only source of the user's lines a restart gives the classifier. Where the stored transcript and the stored session can differ: after a hard kill (SIGKILL, a power loss) the file lacks the changes after its last completed write (at most the calls and words of one write's duration, see "Written by"), and the session may lack a call the file has (an assistant message the engine had not committed); the file keeps calls a compaction removed from the session (a rebuild loses them), keeps their verdicts (a rebuild has none) and has no context line for a peer's message, an async completion or the compaction's summary (the live transcript never had them; a rebuild adds them); a run the engine resumes at the next start records its calls as they are decided | daemon, atomic Private, at each change of the transcript (a message the user sends, a call decided, a selection of the kept ones, a rebuild), off the decision path by one blocking task at a time that writes the newest (changes faster than a write are one write); the daemon's stop and a seat of the conversation write what is left | after a restart or `/resume`, the classifier's transcript is rebuilt from the stored session (earlier calls a compaction replaced, verdicts); with the words gone too, the classifier no longer has the user's earlier requests as theirs |
| `tui_tools.json` | JSON `daemon::deferral::reveal::Stored { revealed: session → [tool] }` | daemon, atomic Private, before a search answers | each conversation's revealed tools (it searches again). Goes when the engine's deferral replaces rkat-tui's (lukacf/meerkat#2180) |
| `tui_helpers.json` | JSON `mobs::bindings::FileFormat { version: 1, mobs, members }` (since 0.0.17 a member may carry `retire_owed: true`: it finished and its retire was decided; absent means not owed; and `task`: the first line of the task its `assign` gave it, at most 80 characters, which `contacts` shows; absent for an earlier build's or a helper no `assign` started) | daemon, atomic Private; a write that fails (a full or failing disk) is kept and written again at the next change, every 5 minutes and at the stop, the clients told once when it fails and once when it is saved again (a bind or a mob's owner is refused instead) | which session each helper works for after a restart (helpers then refused), and the finished helpers a start retires when a stop left them seated |
| `tui_helper_starts.json` | JSON `mobs::starts::FileFormat { version: 1, starts: [StartRecord { mob, member, owner, path, model, kind?, run }] }`: the fresh `assign` helpers whose start is under way (written before the helper is seated, removed once its task was sent, its seat failed, or it was retired because its task was refused); `run` is the daemon run that wrote it. New after 0.1.18; absent means none. One an earlier run left is resolved at the next start: the helper, if still seated, is retired, its caller told, and the record removed. An unreadable or unknown file is logged and taken as none | daemon, atomic Private, at each start's begin and end (a failed write at the begin refuses the `assign`) | the starts a stopped daemon left unfinished: such a helper stays seated with no task, and its caller is not told |
| `tui_instructions.json` | JSON `daemon::instructions::RecordFile { version: 1, current: session → digest, served?: moment }`: each conversation whose prompt row was seen holding this build's own instruction sections, was brought up to them, or was seated fresh by this build, with the SHA-256 of those sections (`daemon::instructions::digest`); a seat with the same sections then reads nothing of the conversation for them. `served`: the last use this daemon recorded in `workspace.toml` (`last_used`); a record whose `served` is not the manifest's `last_used` at the next start (another daemon served the realm since, such as a build without this record, which may have written its own instructions into a conversation), or that has none, is not trusted (logged). Unreleased; absent (as for every realm 0.1.19 and earlier wrote), unreadable, of another version or not trusted means none: each conversation is read once more at its next seat and noted then | daemon, atomic Private, at a fresh seat, when a check finds a conversation current, after each bring-up, and each time the daemon records the realm's last use (once it serves, at every client's attach; the stop waits for one under way) | nothing (each conversation's instructions are read again at its next seat, the whole session) |
| `held-notes.json` | JSON `daemon::agents::endings::HeldFile { version: 1, notes: [Held { agent, session, text, unsure? }] }`: the notes of helpers' endings held for an agent its user just interrupted, or that the daemon's stop found not told yet (since 0.0.17; same format), or whose steer into the agent failed (since 0.0.17: `unsure: true`; absent otherwise and in earlier files), until the user's next message to it (new in 0.0.8; absent, or unreadable, means none held: logged and started empty) | daemon, atomic Private, at each hold and take | the held notes (the agent is not told how those helpers ended) |
| `wires.json` | JSON `daemon::wires::Records { agents: agent → [protocol::WireCard { workspace, agent, peer_id, pubkey, address, via?, ssh_from? }] }`, the cards of the agents of other workspaces each agent was wired to (`/wire`); `via` (optional, absent in older files: a wire on this machine) is a wire over ssh's link, `protocol::Via { host, program?, remote_target, remote_forward, remote_limit, sent_key }` (`program` only when the user named one with `--remote-rk`; absent, the remote command is decided at each use: `rk`, `rkat-tui` up to 0.1.15, so a wire stored by 0.1.15 runs `rk` there after the upgrade), its `address` then the forwarded socket `wire/s-<16 hex>.sock` here; `ssh_from` (optional, new in 0.0.19, absent in older files: a wire made on this machine) marks the remote half of a wire made over ssh from another machine, the host name that machine gave (empty: unknown), its `address` then the link's `-R` socket `wire/s-<16 hex>.sock` here, removed by the link's end there (only while it is still that link's socket); an unreadable file starts the daemon with none and a start-up notice | daemon, atomic Private | the cross-workspace wires (the engine's own edges in `mobs/` go with the next conversation switch; `/wire` makes them again) |
| `trusted-mcp-<random>/.rkat/mcp.toml` | the trusted project `.rkat/mcp.toml`'s bytes as they were judged, a temporary directory | daemon, at start only: made before the engine loads the MCP servers from it and removed once it returned (`bootstrap::mcp`) | nothing (a leftover from a killed start is not read again and may be deleted) |
| `wire/<agent>.sock` | a Unix socket per live agent (directory 0700, socket 0600), no content | daemon: bound when the agent is seated or restored, removed when it retires and at the daemon's stop, a stale one replaced at the next bind | nothing (bound again) |
| `helper-links.json` | JSON `daemon::links::Records { links: [Link { ends: [End { key: { mob, member }, peer, name }; 2] }] }`, the pairs of helpers in different mobs `connect_helpers` connected (`peer`: the end's comms name `<mob>/<role>/<member>`, `name`: the name its parent knows it by); new in 0.0.8, absent means none; an unreadable file starts the daemon with none and a start-up notice | daemon, atomic Private, at each connection and each pair that ends (an end retired, finished, stopped, or its mob destroyed; checked against the mobs at each start) | those connections: the engine keeps their edges, but without the record no socket serves them (each send fails) and nothing removes them when an end leaves; `connect_helpers` makes them again |
| `wire/h-<16 hex>.sock` | a Unix socket per end of a pair in `helper-links.json` (the first 16 hex digits of SHA-256 of `<mob>\n<member>`), no content | daemon: bound at the connection and at each start for each recorded pair, removed when no pair has the end any more and at the daemon's stop | nothing (bound again) |
| `notes/<slug>.md`, `notes/MEMORY.md` | workspace-scope notes, as in `<config>` | daemon, atomic Private | user data |
| `skills-mirror/<source uuid>/<name>/SKILL.md` | Markdown with YAML frontmatter, Meerkat's skill format: the converted copy of each skill of the user's skill directories (`<config>/skills/` under the user source's fixed uuid, each of `skills.directories` under the uuid v5 of its path), which the engine reads in place of the original (`bootstrap::skills::mirror`), and of a trusted project's `.claude/skills` under `skills.claude_project` (under the uuid v5 of its path in a namespace of its own, `bootstrap::skills::claude_project_source`; unreleased); new in 0.1.9, absent means none |
| `skills-mirror/user-only/<source uuid>/<name>/SKILL.md` | as `skills-mirror/<source uuid>/`: the copies of the skills only the user may start (`disable-model-invocation: true`), which no skill source reads (so the agent's inventory never lists them) and `skill_read` opens by name for a slash call; unreleased, absent means none | daemon, as `skills-mirror/` | nothing (a cache) | daemon, atomic Private, at every read of the realm config (each session build, `skill_read`, `/context`): a copy rewritten only when it differs, a copy whose original is gone removed | nothing (a cache: made again from the originals at the next read) |
| `attach.cursor`, `attach-<agent>.cursor` | one-line JSON `client::catchup::Cursor { session_id, sequence, epoch?, daemon? }` | client, atomic Private | nothing (the client replays instead) |
| `tui_history` | as `<config>/history`, this workspace's prompts | client | prompt history |
| `tui_unsent.txt` | text, blocks starting `--- unsent message ---` | client appends (its unsent messages, at quit); daemon appends (the user's messages the engine would lose at its stop: not read yet, or read in a request the stop cut off) | unsent messages |
| `drafts/draft-*.md` | the external editor's temporary file | client, removed after the edit | nothing |
| `export-<session>-<secs>.txt` | plain-text transcript (`/export` without a path) | client, atomic Private | the export |
| `logs/rkat-tui.log`, `logs/rkat-tui-mob.log`, `logs/rkat-tui-mob.stderr.log` (and each one's `.1`) | text logs; each rotated when it is opened over 10 MiB (`paths::open_log`: renamed to `<name>.1`, replacing an older one, and started afresh), one generation kept | client; a daemon whose stderr is a terminal (started by hand); the daemon's stdout/stderr when a client starts it (opened by that client; the daemon's only log then) | nothing |

## `<realm>`: Meerkat's files (rkat-tui points the engine at the realm)

Paths from `meerkat_store::realm_paths_in`; opened by the daemon only
(`open_realm_persistence_in`, `start_realm_lease_in`). rkat-tui writes
into `config.toml` through the engine's config runtime (writer lock,
generation check).

| Path | What |
|---|---|
| `realm_manifest.json` | the engine's realm manifest (backend, origin) |
| `config.toml`, `config_state.json`, `config_state.lock` | the realm's config document and its generation sidecar and writer lock. rkat-tui writes the configured endpoints' connections (`[realm.rkat-tui-endpoints]`), the self-hosted servers and their model aliases (`[self_hosted]`). Holds endpoint settings, never a key |
| `sessions.sqlite3` | every conversation (the transcripts). A conversation an earlier build began may hold a keyed system-prompt version (key `rkat-tui-instructions`): the daemon's replacement of that build's instruction sections with its own (`daemon::instructions`, through the engine's `update_system_prompt`); the earlier version stays in the transcript's history, the model reads the latest |
| `runtime.sqlite3`, `jobs.sqlite3` | runtime state (inputs, decisions), detached jobs; the schedules are a domain of the engine's SQLite stores. A pending `/mcp login` attempt (its `state` and PKCE data) is kept by the engine's OAuth flow owner in the realm's runtime store (`auth_oauth_flow_state`, in `sessions.sqlite3` with this backend) until it completes, is cancelled or expires |
| `mobs/mob--<id>.db`, `mobs/realm_profiles.db`, `mobs/realm_forked_participants.db` | the mobs: the agents (members), helpers, councils |
| `tasks.db` | the checklist (`SqliteTaskStore`) |
| `memory/` | the semantic-memory index |
| `leases/`, `hosting/`, `delivery/` | the realm lease and per-session locks |

Outside the realm, the engine keeps each session's comms key pair (its
identity to the other agents) under the user config root
(`--user-config-root`, else the home directory):
`<user config root>/.rkat/session_comms_identity/<session id>/identity.key`
(secret, 0600) and `identity.pub`. Written by the engine when a session's
comms start (`meerkat` `sdk.rs` `session_comms_identity_root_in`;
`meerkat-comms` `runtime/comms_runtime.rs` and `identity.rs`). Losing it
gives the session a new identity, so peers that trusted the old key no
longer reach it until they are wired again. The key is per session, so
an agent's `/new` or `/resume` changes it too; for a cross-workspace
wire the client that switched sends the new card to the other daemon
(`client::wires::refresh`).

The engine's credential store (provider logins and the MCP servers'
OAuth logins, `/mcp login`) is the user's, not the realm's:
`<platform config dir>/meerkat/credentials/` (`~/.config/meerkat/credentials`
on Linux; `meerkat_auth_core::auth_store::TokenStoreBackend::default_file`),
plain files 0600 and its `refresh-locks/`, written by the daemon through
the engine (`HostAuthService::mcp_login_complete`, refreshes, `/mcp
logout`). An MCP login is the realm-less slot of the server (its name and
URL, its account selection): one per user, shared by every workspace
(`daemon::mcp_auth`). Format and keys are Meerkat's contract. Losing it
loses the logins (log in again). The daemon refuses a shell confinement
that reaches the directory.

## In the workspace

rkat-tui reads, never writes on its own: `.rkat/tui.toml` (the project
layer: deny rules and `[auto]` only), `.rkat/mcp.toml` and
`.rkat/config.toml` (run only when their digest is in the trust record),
under `mcp.project_files` the other tools' `.mcp.json`,
`.cursor/mcp.json` and `.vscode/mcp.json` (likewise),
`AGENTS.md` / `.rkat/AGENTS.md` up the tree and `AGENTS.local.md`, and
`.git/config` (the remote recorded in the manifest). `/remember` appends a
line to the workspace's `AGENTS.md` (user data). A `.rkat/tui/` directory
in a workspace is never read.
