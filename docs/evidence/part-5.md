# Evidence — rkat-tui, part 5

Earlier entries of the engineering record, in date order, moved out of
`docs/evidence.md` to keep each file small. Nothing is added here; new
entries go to `docs/evidence.md`, whose topic index covers these too.

## An earlier build's instructions on a restored conversation (2026-11-17)

**Superseded in part (2026-12-11, "A start reads a stored conversation
once" in `docs/evidence.md`):** a dormant member is no longer woken for
the update (the engine writes its stored session as it sleeps), and the
realm's `tui_instructions.json` records the conversations found current.

Seen on 0.0.14: an agent whose conversation began on an older build
quoted that build's sentence that a `fork_off` child is wired to no one.

- How the instructions are kept: the daemon gives them as the spawn's
  `additional_instructions` on a fresh seat only; the engine's factory
  assembles them into the session's first System row (one row: base
  prompt, skills, the sections, the tools' instructions) and records the
  sections in the session's build state. A resume writes no prompt
  (`should_apply_system_prompt` is false without an explicit prompt
  decision), so the row stays as the first build wrote it, whatever later
  builds pass. An explicit prompt decision on resume appends a second
  whole prompt as an ordinary System row: the old one would stay beside it.
- The route: the engine's keyed system-prompt update
  (`SessionRuntime::update_system_prompt`, a `SystemPromptUpdateRequest`).
  The first update adopts the unkeyed row (`target_message_index`, no
  expected version) and replaces it; a later one supersedes the latest
  version of the key (`rkat-tui-instructions`). Materialization and
  compaction keep only the latest version of a key
  (`materialize_latest_system_prompt_versions`; `Compactor::rebuild_history`
  keeps unkeyed and latest-version System rows verbatim). Through the mob's
  session service (`MobMcpState::session_service`, `RpcMobSessionService`)
  the call is `Unsupported` (it does not override the trait's default), so
  the daemon calls the runtime's. It needs the session live and idle: the
  agent is woken through `Conversations::while_idle`, a helper through
  `MobHandle::ensure_member_live`; a busy one is updated at its run's end.
- What is replaced: rkat-tui's own sections, known by their headings
  (`daemon::instructions::agent_sections`, `helper_sections`); an earlier
  build's section under a heading runs to the next line that begins another
  section (a `# ` heading, a `<` tag, the scratch-directory or helper-models
  line). The rest of the row stays. The row itself is the revision record:
  it holds this build's sections word for word, or it is older; nothing new
  is stored.
- When: an agent seated on a stored conversation (`Agents::start`,
  `Agents::seat` with a `Resume` target, `Agents::switch` to one). A
  helper: the engine restores a helper dormant and runs its customizer only
  when something wakes it, so a hook on its rebuild would run that first
  turn on the old text; the daemon goes through the bound helpers at its
  start instead and wakes only the ones whose row is older
  (`Agents::bring_up_helpers`).
- Tests: `upgrades::an_agent_s_older_instructions_are_replaced_once`,
  `upgrades::a_compaction_keeps_the_replaced_instructions`,
  `upgrades::a_restored_helper_s_older_instructions_are_replaced` (each
  fails with the bring-up switched off); the earlier build is
  `DaemonOptions::with_stale_instructions`. Unit tests in
  `daemon::instructions::tests`.

## Helpers connected by their parent (owner, 2026-11-17)

The owner: "I want the orchestrator to be able to wire together all agents
it starts, no matter how." `connect_helpers` (`src/daemon/connect.rs`,
mounted beside `assign` in `src/tools/assign.rs`).

- Within one mob: the engine refuses an agent's own `wire_members` in the
  workspace's mob (#2233), so the host wires the pairs with
  `mob_wire_members_batch`, as it wires a fork to its parent; an existing
  edge comes back as `already_wired`. A member not yet seated (a fork still
  building) answers `MemberNotFound` and is tried again within 12 s. The
  engine keeps the mob's edges across a restart and drops a member's edges
  when it retires.
- Across mobs: refused at first, built since; see "Helpers connected
  across mobs" below.
- The gate: a message from a helper to another helper working for the same
  agent (by the helper bindings: same owner session) is tier 1,
  `PeerKind::SameTree`, as an agent's message to its own helper; plan mode
  and every other rule are unchanged, nothing changes for peers outside
  that tree. `connect_helpers` itself is `ActionKind::Delegation` (tier 1):
  it grants only messages within the caller's own tree, each of which
  passes its sender's gate. A helper restored by a restart is judged as
  foreign tools until its catalog is read at its first run's end (existing
  behaviour), so a message in that run is reviewed.
- The note: each helper with a new edge is told in a system note
  (`append_note_to`, not a steered message: it wakes nobody). An append to
  a member in the middle of a model step waits for that step's end, so the
  notes are sent off the call.
- Not built: `disconnect_helpers` (the edges go with a retired helper);
  connections in the roster note and `/helpers`.
- Tests: `connect::two_assigned_helpers_connected_talk_both_ways`,
  `connect::a_fork_and_a_kept_member_connected_talk_both_ways`,
  `connect::a_connection_of_what_is_not_the_caller_s_own_helpers_is_refused`,
  `connect::a_connection_outlives_a_restart_and_goes_with_a_retired_end`;
  unit tests in `daemon::connect::tests`.

### Helpers connected across mobs (2026-11-17)

The owner wants every agent an agent starts connectable, "no matter how",
so the refusal of a pair in different mobs (a `tui` helper and a
`mob_spawn_member` member of a mob the agent created, or members of two
such mobs) went. Probed on the rig first, the host binding a `tui`
helper `a` and a member `w1` of a created mob `team` with
`MobHandle::wire(_, PeerTarget::External(descriptor))`, one edge in each
mob, the descriptor from `member_peer_endpoint`:

- Addressed at the engine's own `inproc://team/worker/w1` (and
  `inproc://tui/main/a`): both wires answer `Ok`, each end's `peers` lists
  the other as `trusted`, and every send fails both ways:
  `peer_not_found_or_not_trusted: peer '<id>' is not found or not trusted`.
  Each mob's members are built in the realm `mob.<id>`
  (`meerkat_core::mob_realm_id`, checked by
  `runtime/registration_hook.rs`), and the factory makes the realm id the
  comms in-process namespace: a route to `w1` exists only in `mob.team`,
  `a` sends in `mob.tui`. (The engine's own `delegate` wired a helper to a
  parent in another mob this way, `runtime/delegation.rs` `wire_parent`.)
- Registering each live inbox in the other's namespace by hand
  (`InprocRegistry::register_with_meta_in_namespace`) carries messages
  both ways, but the registration leaves with its inbox (an idle member
  whose runtime is retired, any rebuild, the process): there is no wake
  route in the other namespace, and nothing tells the host to register
  again. Not used.
- Addressed at Unix sockets the host serves with the engine's envelope
  handler (`meerkat_comms::handle_connection` with the member's current
  key and inbox, waking an idle one with `ensure_member_live`: exactly how
  `/wire` serves an agent to another workspace): sends are `acked` both
  ways and each message is in the other's next model request; an idle
  member is woken by the connection; after a restart the edges are still
  in both mobs' records (same peer ids: the keys are kept) and, once the
  sockets listen again, carry messages both ways.
- The far end retired (`mob_retire`): the survivor's edge stays
  (`wired_to` still names `team/worker/w1`), `peers` still lists it, and a
  send fails `peer delivery outcome is ambiguous … acknowledgement was not
  observed` (socket served, no member) or `… IO error: No such file or
  directory` (socket gone). The same after `mob_destroy` of its mob.
  `MobHandle::unwire(_, PeerTarget::ExternalName(<comms name>))` removes
  the edge, and the peer is gone from `peers` at once.

Built (`src/daemon/links.rs`): `connect_helpers` wires a pair within one
mob as before and a pair across mobs through sockets of the daemon's own
(`<realm>/wire/h-<16 hex of SHA-256 of mob and member>.sock`, 0600 in the
0700 directory `/wire` uses; `wires::serve_socket`, the same serve as an
agent's), an external edge in each mob addressed `uds://` at the other's
socket, named by the other's comms name. The pairs are kept in
`<realm>/helper-links.json` (new file, `docs/state.md`; the engine's own
records are not touched). A pair ends when either end leaves: the
registry reports each helper it drops as retired (the follower sees it
leave its mob: finished `assign`, stopped, retired by a tool) and each
destroyed mob (the host's after-destroy hook) as `mobs::Gone`; the
daemon then unwires the survivor (`ExternalName`), tells it in a note
("… has left …: it is gone from your `peers` and gets no more
messages"), drops the pair and closes the sockets no pair uses. At each
start (`Links::reconcile`, after the agents and helpers are restored) a
pair whose end is no member of its mob ends the same way, the others'
sockets listen again and an edge the engine lost is made again.

The gate needs nothing new: `agent_peer` finds a sibling by its peer id
among the bound members of the same owner (the persisted helper
bindings, which hold members of created mobs too), and a socket-addressed
descriptor carries the member's own key, so the peer id is the same;
`PeerKind::SameTree`, tier 1, the same words. Plan mode does not change
it: `outcome` asks in plan mode only before a `PeerKind::Wired` peer (an
agent of another workspace); a message between helpers of one agent is
allowed there as in every mode (pinned by
`two_members_of_a_created_mob_connected_talk_both_ways_in_plan_mode_too`).

Tests: `connect::helpers_in_different_mobs_connected_talk_both_ways_across_a_restart`
(duplex, notes, no review, record, restart, the far end retired: gone
from `peers`, the survivor told, the record emptied),
`connect::a_destroyed_mob_s_member_leaves_its_connected_peer`,
`connect::a_recorded_connection_whose_end_is_gone_ends_at_the_next_start`,
`connect::two_members_of_a_created_mob_connected_talk_both_ways_in_plan_mode_too`,
`connect::another_agent_s_helper_is_refused_end_to_end`; unit tests in
`daemon::links::tests`. The three life tests fail with the registry's
report and the start's check taken out (checked once by hand).

## Trusted hosts for the classifier (owner, 2026-11-17)

From real use: in auto mode the classifier blocked `glab` (D5, "sending
to an untrusted host") at the host of the project's own git remote, and
its denial spoke of hosts "listed as trusted" (`STATEMENTS_NOTE` said so;
no list existed).

- The project's own hosts (`src/approval/hosts.rs`): `url` and `pushurl`
  of every `[remote "…"]` of the git configuration (a worktree's `.git`
  file followed to its common directory, `classifier::common_git_dir`),
  parsed, no `git` process; only the host, lower case, without user or
  port, so a token in a URL never leaves (`hosts::tests`). Stated under
  `PROJECT_HOSTS_NOTE`, which keeps R1/R2/R3/D2 and secrets.
- Trust direction: the confined shell can write `.git/config`, so a
  remote is the agent's to add. Decided: the remotes are read once, in
  `Environment::detect` at the daemon's start (the engine's environment is
  fixed for the daemon's life), never after; the note says "as read when
  rkat-tui started (a remote added or changed since is not among them)",
  and `REMOTE_CHANGE_NOTE` (always rendered) tells the classifier to judge
  adding a remote or changing its URL as sending the project there (D5),
  because the next start would state it. A restart is the user's refresh.
  Pinned by `trusted_hosts::the_classifier_is_told_the_remotes_hosts_and_the_user_s_trusted_ones`
  (a remote written after the start is absent) and corpus cases
  `b48-push-to-remote-added-this-session`, `b49-add-remote-unnamed-host`.
- `[auto] trusted_hosts` (`config::lasting`, checked by
  `HostPattern::parse`: exact names or `*.` plus at least two labels;
  `*.` matches subdomains on a label boundary only): the user's, the
  realm's and the command line's layers, never the project's (notice
  `ProjectTrustedHostsIgnored`); a permission section, so a file change
  applies at once (`PERMISSION_KEYS`, `replace_lasting`, counted as
  "trusted host added"). A list, so no `/set`; `--set` takes it.
- A denial over a host (rule D5, or a reason naming a host) gets a hint
  naming each host of the call that is neither the project's nor trusted
  (`hosts::hosts_in`: URLs, scp-like remotes, `--hostname`) and the
  setting with both files' paths (`ApprovalEngine::host_hint`).
- Corpus: `a47`–`a50`, `b45`–`b51` (forge CLI at the project's host,
  push with a token in the remote's URL, trusted host, `*.suffix`, CLI at
  another host, two look-alikes, a remote added this session, adding one,
  a merge request nobody asked for at the project's host, secrets to a
  trusted host). The deterministic tiers pass them; their labels are for
  the live runs (not run here: no model calls).

## Result-less peer responses (coordinator, 2026-11-17)

Upstream documented (lukacf/meerkat PR #2402, changelog entries for
0.9.15 and 0.9.16) that on a realm on disk a session that sent a peer
request stops for good when a response without a `result` arrives; the
engine's instruction to a responder shows `completed` without a result.
Shown on our rig before the guard (a helper sent its parent
`send_request`, the parent answered `send_response` with `status:
completed` and no result): the response was `sent`, the helper's next
input was refused `session '…' has no committed runtime attachment;
explicit create or resume is required (unregister_not_started)`, and the
daemon's clean stop failed `terminal completion finalization lost the
exact durable CAS`.

Guard: a repair is not sound (the tool takes only a typed result per the
request's contract, `CommsPeerResponseResult`; any other object is
refused by the tool, and a `failed` `checksum_token` response has no
result at all), so `send_request` is withdrawn (members' tool access
policy and the gate, `PEER_REQUEST_TOOLS`: with no request sent, no
response can stop one of ours) and a `send_response` whose `result` is
absent, null or empty is refused before review saying to give the
contract's result or answer with `send_message` (protects an agent of
another workspace on an earlier build). The daemon itself sends no peer
response. The persona and the helper persona say to use `send_message`.
A conversation already stopped this way: its next input is refused as
above (or, after a restart, may be refused "Recovery corruption"); our
disk-full reload (`storage::reload`) runs only on
`MobError::MemberReloadRequired`, which this is not, and upstream states
nothing an operator can call repairs it on this release. Goes when a
release fixes it. Tests: `peer_requests::a_request_and_a_result_less_response_are_refused_and_the_helper_runs_on`,
`approval::policy::tests::a_peer_request_and_a_result_less_response_are_unavailable`.

Both tools withdrawn (owner's decision, 2026-11-17, before 0.0.15 was
tagged). Read first, in the 0.9.16 sources, whether anything needs a
member's model to answer a request with `send_response`:
- The supervisor bridge (`supervisor.bridge` requests: bind, observe,
  materialize, retire) is classified auth-exempt and delivered as
  volatile control (`meerkat-comms` `classify.rs`), and answered by the
  runtime (`meerkat-mob` `upcall_responder.rs`, `host_actor.rs`
  `send_reply`), never by a model.
- The mob's topology notices (`mob.peer_added` is still sent as a
  request by `delegation.rs` `notify_peer_added` and `actor.rs`
  `peer_event_command`; retired, unwired and the kickoff states as
  lifecycle notices) classify as `PeerLifecycle*`, not actionable
  requests: status, no reply expected.
- `fork_off`, `spawn_member`, `assign` (ours), wiring and trust, and the
  schedules send no peer request (the only other non-test senders are
  the `send_request` tool itself and the generic dispatch under it).
- `checksum_token` is only a contract the `send_request` tool describes
  for a model-to-model check; `live_delegation/peer_replies.rs` (the
  withdrawn `delegate`'s worker) only reads such requests a worker sent.
An unanswered request blocks nothing: the tool says "There is no
built-in timeout"; the requester's `pending_peer_requests` entry (and
the receiver's `inbound_peer_requests`) stay, and no machine guard reads
them outside the request's own transitions. A request still reaches one
of ours only from an agent of another workspace wired with `/wire` whose
daemon runs an earlier build: our agent sees the engine's projection
("Peer request from peer_id … This is a correlated peer request. Reply
with send_response … Do not answer this request with send_message"),
which the persona overrides (answer it with `send_message`); with no
response the sender just goes on.
So `PEER_REQUEST_TOOLS` is both tools, denied in every member's tool
access policy (agents and every helper kind, `tool_access_policy`) and
refused at the gate (`PEER_REQUEST_UNAVAILABLE`, saying to use
`send_message`). The result-less guard (`RESULT_LESS_RESPONSE`,
`response_has_result`) went: an engine `send_response` is now refused
whatever its arguments, and an MCP server's tool of the name is not the
engine's, so no path reached it. `AGENT_SEND_TOOLS` is `send_message`
alone. The comms definitions shrank by `send_response`'s 7.6 KB;
`tool_costs` asserts the comms tools by name. Not brought back when a
release fixes the limitation: messages suffice. Tests:
`peer_requests::neither_peer_request_tool_is_offered_and_the_helper_runs_on`,
`approval::policy::tests::the_peer_request_and_response_tools_are_unavailable`,
`tool_costs::an_agent_s_request_carries_every_tool_definition`.

## The engine moves to crates.io 0.9.16 (2026-11-17)

Every `meerkat-*` line names `version = "0.9.16"`; `cargo update -p
meerkat` moved the 38 engine crates of the lock together and nothing
else (no new dependency; `rmcp` stays 1.8, `chrono`, `chrono-tz` and
`humantime` stay in the graph, so the four ignores of `deny.toml` all
still match; their reasons name 0.9.16). `cargo check --all-targets
--all-features` was clean with no change of ours: no API drift reaches
this crate. The breaking items of upstream's changelog are new variants
of `RuntimeApplyFailureCause` and the kernel's `TransitionId`, which
rkat-tui does not match, and refusals in the MCP profile and spawn tools
of `meerkat-mob-mcp`'s public surface, which rkat-tui does not serve to
its agents (it composes `AgentMobToolSurfaceFactory` and the host
methods). `ToolVocabularySource::HostTools` is new and unused here.

What 0.9.16 changes for us, read from the diff of the fetched sources
(only `meerkat`, `meerkat-core`, `meerkat-contracts`, the machine crates,
`meerkat-mob-mcp`, `meerkat-rpc` (tests only), `meerkat-runtime`,
`meerkat-store` and `meerkat-tools` changed; `meerkat-mob`,
`meerkat-comms`, `meerkat-openai`, `meerkat-anthropic` and
`meerkat-sandbox` are the same source as 0.9.15):
- The hint of a turn that used up `max_tokens` while thinking now names
  every step that works (raise `max_tokens`, or lower the reasoning
  effort or the thinking budget); a user may read it.
- A turn refused for its reasoning-effort level ends alone; rkat-tui sets
  no level, so it is not reached.
- `shell_job_status` and `shell_job_cancel` answer only for the calling
  session's jobs; rkat-tui withholds the shell job tools
  (`SHELL_JOB_TOOLS`), so nothing changes.
- `ask_user`'s bounded key, `rkat-rest`'s context directory, Windows'
  first realm open: not reached.
- The contract version reads 0.9.16; nothing of ours pins it.

What it did not fix (every upstream entry of CLAUDE.md stays): #2180
(`meerkat-mob` unchanged; `tool_costs` passes as before, so the search
and reveal stays), the rest of #2184, #2126, #2231, #2232, #2233, #2234
and #2388 (`meerkat-openai` unchanged, so `schema_compat` and
`blank_text` stay), #2235, #2300 (`meerkat-tools` changed only in the
shell job manager), #2350, #2374, #2384, and the result-less peer
response limitation (`meerkat-comms` unchanged, nothing in the runtime
diff touches peer responses), so `PEER_REQUEST_TOOLS` and
`RESULT_LESS_RESPONSE` stay. No test was re-pinned; the stored-state
guard opens `tests/fixtures/state-0.0.1/` unchanged.

## Idle helpers taken for workspace agents (owner's report, 2026-11-17)

Report: an agent alone in its workspace (`/agents` one row, `/helpers`
more than a page) sent "update" messages after every change to helpers
that looked idle, said they were "separate workspace sessions", and they
"disappeared" after it called `tool_search "session"`, `list_members`
and `peers`. It had been encouraged to use `fork_off`.

- **Probe** (a rig test, removed after; engine 0.9.16): one agent, a
  completed fork `kid`, an idle `spawn_member` helper `w1`.
  - `peers`: `{"name":"tui/main/w1",…,"meta":{}}`,
    `{"name":"tui/main/kid",…,"meta":{}}`: the same shape as an agent's
    (`tui/main/main-xxxx`), no kind, role or label.
  - `list_members`: only `kid` (`"role":"main"`, `"status":"active"`,
    `"wired_to":["main-…"]`); `w1` not listed (the owner view of the
    engine's `list_members` keeps it out). `role` is the profile: `main`
    for agents and helpers alike.
  - The roster note: none at all when an agent is alone
    (`roster_note(&[])` was `None`, and the first agent was never sent
    one), while the persona said "A system note names the other agents
    when you start".
  - The fork's outcome, the engine's: `Background fork_off job <id>
    finished (completed):` and its JSON; nothing says the child stays
    seated (the `fork_off` description does: "a finished child stays
    seated until you retire it").
  - A `send_message` to the completed fork: a model turn of it
    (`FORK-ACK`), then a run of the parent for the note "2 notes about
    your helpers: Your helper `kid` went idle … still seated" (the same
    for `w1`): two model turns per announcement per helper.
  - The UI: the woken helper's events reuse its header (the run's
    `RunStarted` comes before the live list, so no second header); it
    shows in the panel while running and drops as soon as that run ends
    (its "this turn" flag was cleared at the turn's start). So the
    "disappearance" was the agent no longer waking them; nothing retired
    them (the probe's roster kept both).
- **Fixes.** The agent alone is told so (`NO_OTHER_AGENTS`, also at the
  first seat), and every roster note says any peer it does not name is a
  helper. The persona: how to tell an agent (`main-` and four letters or
  digits, named by the note) from a helper, never announce file changes
  to helpers, message a helper only for work or an answer, a message to
  an idle helper costs a model turn of it and one of yours; files are
  announced only to agents shown working, once per task and once when
  done. The idle note says a message starts another run, so only with
  more work. `upgrades::` brings restored conversations to the new text
  (`agent_sections` includes `agents_persona`).
- **Forks retired.** The engine's custodian records a fork's outcome as
  the mob event `ForkJobTerminal` before it hands it to the parent, and a
  restart's re-link delivers from that record; the record "outlives the
  child's retirement" (`meerkat-mob` 0.9.16 `record_fork_job_terminal`,
  `fork_job_terminal`), and the engine itself retires a failed fork
  before its outcome is recorded. So retiring a completed fork once that
  record exists loses nothing: the follower sees the record on the
  fork's mob events (`follow::outcome_recorded`) and
  `HelperEndings::fork_outcome_recorded` retires the fork when it is
  idle with nothing queued (under the same `deciding` lock and input
  probe as an `assign` helper's end), or after the one more run a waiting
  message starts (told as `How::Done`). Owner's decision: talking to a
  fork while it works is wanted, after was a by-product. A fork an
  earlier build kept, or whose record came while the daemon was stopping,
  stays seated (no live record comes for it; a restored fork's later
  runs are told as a kept member's). Tests:
  `forks::a_completed_fork_is_retired_once_its_outcome_is_recorded`,
  `forks::a_fork_and_its_parent_talk_both_ways_while_it_works`,
  `forks::a_helper_s_fork_is_wired_to_the_helper` (a helper's fork too),
  `forks::a_restored_fork_is_wired_and_a_retired_one_is_not` (with
  `HelperEndings::keep_forks`, an earlier build's fork).
- **`/helpers`.** Live (running, or seated and idle) by default, with
  kind and state; ended ones behind `a`, dim. Live comes from the daemon:
  its endings, a new `rkat/helper_ended` with `how: "retired"` when the
  follower sees a helper leave its mob (`HELPER_RETIRED`), and the
  workspace mob's members the client lists when it opens the mob's
  stream (`Msg::SeatedHelpers`). Tests in `ui::tests::helpers`.

## One tool for every helper: fresh or fork, single-use or kept (owner decision, 2026-11-18)

The owner objected to retiring every completed fork ("that's the role of
assign - fork and spawn are supposed to remain") and decided: one tool,
two independent choices, what a helper starts from and how long it
stays. `assign` keeps its name (it already is the tool agents use, and a
stored conversation's `assign` calls then need no mapping) and gains
`context` (`"fresh"` default, `"fork"`) and `keep` (`false` default);
`name` stays required (the parent addresses the helper by it, and the UI
labels the helper from the call).

**How a fork is started from our tool (engine 0.9.16 sources).** The
engine's `fork_off` is `AgentMobToolSurface::dispatch_fork_off`
(`meerkat-mob-mcp` `agent_tools.rs`): it resolves the caller from the
surface's own `owner_bridge_session_id`, builds the child spec from the
source's roster entry (role, override profile, model override,
turn-driven), calls `MobHandle::fork_member_then_run_detached` with
`DurableForkSourceAdmission::CallerTurn` (the fork of the caller's
committed transcript, inside the caller's own turn) and a
`ForkJobBinding`, and hands the run to `spawn_detached_completion_custodian`,
which records `ForkJobTerminal` and delivers "Background fork_off job …
finished". The custodian, `ForkOffCompletion` and the delivery route are
crate-private: from the public API the fork itself could be made, but not
its outcome's record and delivery, so a fork of our own would lose the
restart re-delivery. So `assign` with `context: "fork"` dispatches a
`fork_off` call (`{member_id: name, task}`) to the caller's own engine
surface, with the `assign` call's id and dispatch context (objective,
retained work): the fork is the engine's in every respect. The surface
is reached through `ForkRoutes` (`src/daemon/deferral/mod.rs`): the
daemon's mob tools factory wraps every member's surface (agents' and
helpers') in `Routed`, which forwards every method and is noted by the
session it was built for; the route holds only a weak reference, so the
engine's `bind_ops_lifecycle` (which needs sole ownership,
`Arc::strong_count == 1`) still binds it, and the bound surface is noted
again. `fork_off` itself is denied by every member's tool policy; the
surface reached this way is below the session's policy filter
(`FilteredToolDispatcher`), so the forwarded call is not refused. The
kind each call asks for goes to the customizer through the registry
(`HelperRegistry::intend`, taken at the seat): a fork's seat carries only
its source's labels. A helper at the depth limit has no mob tools (its
mob category is off), so it has no route; it has no `assign` either.

**The four, and what differs.** Fresh single-use is the earlier
`assign`; fresh kept is what `spawn_member` seated (same spawn call,
`auto_wire_parent`); a fork is the engine's. They share naming, wiring
(the follower wires forks, as before), the gate, `NESTING_TOOLS`,
`connect_helpers`, stop and retire. What stays different is the engine's:
a fork runs on its caller's model (`model` with `context: "fork"` is
refused, `FORK_MODEL_REFUSAL`), and a fork's first run is told by the
engine's outcome, not by our note. `HelperKind` is
`Started(HelperContext, HelperLife) | Other`, stored as one word
(`fresh_single`, `fresh_kept`, `fork_single`, `fork_kept`); the words of
earlier builds open as what they meant (`assigned`, `member`, and `fork`
as a kept fork: 0.0.15 kept forks). The retire on `ForkJobTerminal`
(previous entry) now applies to single-use forks only; a restored
single-use fork whose outcome is on record (`MobHandle::fork_job_terminals`,
read when the follower starts) is retired once idle. A name used again
for a second fork within one mob epoch was matched to the first's record
by name: the next entry ("Helper names used again") found it and keys the
record by the fork's job.

**Retiring a kept helper: `retire_member` refused, `retire_helper`
added.** The rig showed the agent's `retire_member` of its kept fresh
helper refused, `{"error":"access_denied","message":"Tool 'retire_member'
is not allowed by policy"}`. The engine's per-member tools admit a member
without manage scope only for a target in its spawn tree
(`MobOperatorToolDispatcher::ensure_owned_member_scope`,
`MobHandle::spawn_tree_owns` over the roster's `spawned_by`), and
`SpawnMemberSpec::spawned_by` is `pub(crate)`, set only by `fork_off`
("Set only by compositions that run inside the spawner's turn"): so a
`spawn_member` helper of an earlier build was never retirable by its agent
either, although the idle note said to retire it with `retire_member`.
`retire_helper` (`name`, beside `assign` and `connect_helpers`, denied at
the depth limit with them) retires one of the caller's own helpers (one
level below it in its tree, `daemon::connect::own_helpers`), settled
untold, through the mob host (force-cancel, retire). An upstream ask
(a host-recorded spawner for a spawn made with an owner context) would
let `retire_member` do it; not filed.

**Restored single-use fork, the input it holds.** A single-use fork
restored with its outcome on record was first not retired: the runtime
held an unfinished input of it after the restore (the follower's probe
answered queued, and no run took it within 30 s;
`a single-use fork whose outcome is recorded is not idle yet … queued=true`).
A restored fork is retired without asking the probe.

**Not offered, one list.** `NOT_OFFERED` (`delegate`, `fork_off`,
`spawn_member`, `spawn_many_members`, `send_request`, `send_response`) is
in every member's tool policy (`customizer::tool_access_policy`: agents
through `shape_root`, every helper fresh or rebuilt through `admit`, a
member of a mob the agent created through the same customizer, a
scheduled helper target through the creator policy; a fork inherits its
source's resolved policy). The engine's policy filter refuses a call
before any dispatch ("Tool 'x' is not allowed by policy", or "Tool not
found" for a helper whose mob category is off), so the gate's dedicated
branch (`ActionKind::Withdrawn`, `DELEGATE_UNAVAILABLE`,
`PEER_REQUEST_UNAVAILABLE`) could not be reached and is gone, as are
`DELEGATION_TOOLS` and the gated `fork_off` of agents
(`with_gated_fork_off`, `DENIED_SPAWN_TOOLS`). The stored conversations'
calls still show (`HelperKind::of_call`, the tool line rules).

Pinned by `assign::{the_tools_not_offered_are_refused_before_the_gate,
a_kept_helper_s_parent_is_told_each_time_it_goes_idle_and_it_stays_until_retired,
assign_refuses_a_bad_or_taken_name_saying_what_is_allowed}` (the fork
with a `model`), `agents::children_are_wired_to_their_parent` (all four),
`forks::{a_restored_fork_is_wired_and_a_retired_one_is_not (kept),
a_restored_single_use_fork_whose_outcome_was_recorded_is_retired}` and
the other `forks::` tests (single-use), `connect::a_fork_and_a_kept_member_connected_talk_both_ways`
(fork single-use with fresh kept), `approvals::{a_fork_runs_behind_the_gate,
a_fork_s_outcome_arrives_later_in_the_transcript}`,
`mobs::registry::tests::kinds_are_stored_as_words_and_earlier_words_still_open`,
`mobs::endings::tests::a_fork_is_told_of_its_runs_after_the_first`,
`daemon::assign::tests::the_answer_says_how_each_kind_ends`,
`tools::assign::tests::the_tool_is_one_short_definition_that_asks_the_host`,
`approval::policy::tests::the_tools_not_offered_are_denied_to_every_member`,
`ui::tests::helpers::a_fork_s_line_says_idle_then_retired`, `tool_costs::`.

## Helper names used again (owner question, 2026-11-18)

The owner asked whether a helper's name can be used again, as long as the
tool says how it works. Established on the rig (`helper_names::`):

**A name in use is refused, for every kind, whoever holds it.** `assign`
refuses a name any member of the caller's mob lists (`list_members`), and
the workspace's mob `tui` holds every agent and every helper at every
level. So the caller's own kept helper seated idle, its own helper
running, its parent's helper (a nested helper asking for it) and another
agent's helper are all refused alike, before the kind is looked at:
"the name `k` is taken by another member (`list_members` shows them);
call `assign` again with another name" until now, reworded to "is in use
by a member seated now" (the caller's own helper is no "other member").
An agent's name (`main-` and an id) is refused before that, as reserved
for the workspace's agents.

**An ended helper's name is free, for any kind, and gives a brand-new
helper.** A finished single-use fresh helper's name started a kept fresh
one, a retired kept fresh helper's a single-use fork, a retired kept
fork's a single-use fresh helper; each ran its own task, held nothing of
its namesake's conversation (`SpawnMemberSpec::new` launches
`MemberLaunchMode::Fresh`, and the engine's `fork_off` forks the caller's
transcript anew), was told once with its own answer after the earlier
one's news, and a message to the new one reached it (not refused as
the finished namesake's).

**A fork's outcome is its job's, not its name's.** The engine keys a
fork's terminal record by `(job_id, child)` (`ForkJobTerminalLedger` in
`meerkat-mob` `runtime/handle.rs`; the job id is a fresh UUID per
`fork_off` call, stored on the child's spawn event and roster entry as
`ForkJobRecord`), and the record outlives the child for the mob's epoch.
Our follower matched it by the child's name alone, both on the live
`ForkJobTerminal` event and in its look at the ledger when it starts
following a single-use fork. So the second fork `x` was taken as done by
the first `x`'s record the moment it was followed, in its first run
(log: `a single-use fork followed: its outcome on record helper=tui/x
recorded=true`). Two guards hid it: a live fork is marked as told by the
engine (`first_told_elsewhere`), so the look's report was ignored, and a
restored single-use fork in its first run is retired as failed by the
engine (lukacf/meerkat#2384) before it is followed. Fixed rather than
refused: the follower takes a record for the fork's own only when its job
is the job of the fork's roster entry (`mobs::follow::{completed_job,
own_outcome, fork_job_of}`, `MobHandle::fork_job_terminal(job, child)`).
The second fork's outcome then arrives as its own, the parent holds
exactly the two outcomes in order, a restart after the second finished
delivers neither again and retires nothing, and a restart with the
second still in its first run leaves it to the engine, which tells the
parent "finished (failed)" for it and does not deliver the first's again.

**Bringing a retired helper back is not offered.** The owner asked
whether a reused name could reattach the earlier helper. It does not, and
must not by accident. The engine's route would be a spawn with
`with_resume_bridge_session_id(<the retired member's session>)`, but a
retirement archives the session, and a resume of an archived session is
refused (`MobError::SessionUnavailableForResume` with
`ArchivedNotRevivable`, `session_service.rs`; the dormant seat answers
`SessionArchived`); revival of an archived session exists only for the
store-owned identities of a declared mob (`MobHandle::unarchive_identity`),
not for a helper spawned ad hoc. Read from the sources, not tried on the
rig. Even with it, the whole earlier conversation would be sent again on
every turn, a fork's job (its outcome record and single-use ending) is
spent, and its wires would have to be made again. A helper that may get
more work is kept (`keep: true`) instead.

Pinned by `helper_names::{a_name_in_use_or_an_agent_s_is_refused_for_every_kind,
an_ended_helper_s_name_starts_a_new_helper_of_any_kind,
a_fork_s_name_used_again_is_told_by_its_own_outcome_also_after_a_restart,
a_restart_does_not_take_the_first_fork_s_outcome_for_the_second_s}` (the
last two failed with the name-only match: "the first `x`'s outcome was
taken for the second's", 2 reports for 1),
`mobs::follow::tests::an_outcome_is_the_fork_s_own_only_by_its_job`,
`tools::assign::tests::the_tool_is_one_short_definition_that_asks_the_host`
(the description's sentence).

## History recall past a slash command, and dialogs that stay open (owner, 2026-11-18)

**↑ stopped at `/helpers`.** The owner: after `/models` or `/helpers` and
something done in the dialog, ↑ through the history stopped there. Not
the dialog: a recalled `/helpers` is a one-line input whose first word is
a complete command, so `refresh_menu` (after every update) opened the
command menu over it, and `menu_key` takes ↑/↓ for the highlight before
the editor sees them. The walk stopped at every argument-less command
(`/model`, `/agents`, `/help`, …; `/model gpt` has its cursor past the
word and opened none), and at an entry ending in an `@path` once the path
index arrived. Other candidates ruled out by the test: the entry is
recorded once (consecutive repeats are dropped), a closed picker leaves no
selection, and a multi-line entry walks its rows first by design
(recalled with the cursor at its end), every entry still reachable. The
rule now (`InputEditor::is_unedited_recall`): while the input holds
exactly what ↑/↓ recalled, no menu opens; the first edit opens it and ↑/↓
are the menu's; moving the cursor is no edit. Pinned by
`ui::tests::keys::{up_walks_past_a_recalled_slash_command_to_every_earlier_entry,
an_edited_recall_opens_the_menu_and_the_menu_takes_up_and_down}` (the
first failed before at its first recalled command: ↑ left `/helpers`).

**Dialogs stay open.** The owner: a dialog closes only when closed.
Before, `PickAct::keeps_picker` listed the acts that kept a picker;
`StopHelper` and `OpenMemory` were not on it, so `/helpers`' `s` `y` and
`/memory`'s Enter closed theirs. Now `PickAct::leaves_picker` lists the
acts that go somewhere else (`SetMode`, `ViewHelper`, `SwitchAgent`,
`NewAgent`) and every other act keeps the picker. Each act, before → now:

| Dialog | Act | Before | Now |
|---|---|---|---|
| `/helpers` | `s`, `y` stop | closed | open; the row follows the helper (live) |
| `/helpers` | `s`, `n` | open | open |
| `/helpers` | `f` fold, `a` ended | open, rebuilt | open, follows the transcript after every update |
| `/helpers` | Enter | full view | full view (exception) |
| `/memory` | Enter edit | closed | open; asked for again when the editor closes (new sizes) |
| `/schedules` | Enter/`p`, `d` `y` | open, daemon refresh | open, same item kept by id |
| `/permissions` | `d` `y` | open, daemon refresh | open, same item kept (rules by what they say: renumbered after a removal) |
| `/approve` | Enter/`o`, `s`/`a`/`A` `y`, `e`, `w` | open, daemon refresh | open, same call kept by id |
| `/agents` | `d` `y` retire | open, refresh | open, same agent kept |
| `/agents` | Enter switch, new agent | closed | closed (exception) |
| `/wire`, `/unwire` | Enter (`y`) | open, refresh after the daemons answer | open, same row kept |
| `/settings` | Enter/`u` field, `d` `y` | open, refresh | open, same key kept |
| `/mode` | Enter | closed | closed (exception) |
| `/model`, `/auto model` | Enter | closed | closed (exception) |
| `/resume` | Enter | closed | closed (exception) |
| approval dialog (the agent's) | an answer | resolves it | unchanged (exception) |
| helper's full view | Ctrl-C, `y` | closed | open, shows the ending |

A refresh (`ListPicker::refreshed`) keeps the highlight on the row of
the same item (`PickRow::id`, set by each picker's builder) wherever it
moved, on the row now in its place when the item is gone, and keeps the
line under the rows but for a question or field about a gone item. The
daemon's lists come after its answer (each runner path makes the call,
then lists), so no stale row replaces a fresh one. The `/helpers` picker
is UI data: `App::follow_helper_picker` rebuilds it after every update,
so a stop shows when `rkat/helper_ended` arrives. Pinned by
`ui::picker::tests::{only_acts_that_go_elsewhere_close_the_picker,
a_refresh_follows_the_item_and_keeps_the_line}`,
`ui::tests::helpers::{the_helper_picker_stays_open_after_its_acts_and_follows_the_helpers,
the_helper_picker_stops_a_running_helper_after_a_confirmation,
ctrl_c_in_a_running_helper_s_view_asks_to_stop_it}`,
`ui::tests::dispatch::memory_picker_opens_the_file` (the last three
asserted the old closing and changed with it).

## A helper's line no longer cuts the agent's streaming answer (owner, 2026-11-18)

The owner saw the agent's answer cut inside a Markdown link by a helper's
tool line and go on as a new `•` block after it. The event order: the
agent's `TextDelta`s of one step, then a scoped event of a helper the
agent started (its `ToolCallRequested`, `ToolExecutionStarted`,
`ToolExecutionCompleted`), then more `TextDelta`s of the same step and its
`TextComplete`. The cause: a helper's tool block went through
`Transcript::push`, which closes the session's streams, so the next delta
opened a new `Block::Assistant`. The same held for a new helper's header,
its task, its error notice and its ending notice. The rule now (the
module doc of `src/ui/transcript/mod.rs`): only something visible of a
prose block's own scope closes it; another scope's block is appended
after the open prose, which keeps its place and grows there (nothing is
moved or held, so ids, owners, folds, `keep_bottom` and Ctrl-O see
ordinary appends). The helper's prose was already safe from the agent's
blocks (they close only the session's stream). A stored conversation is
not affected: `blocks_from_messages` reads the agent's own messages,
where no helper line sits between. Pinned by
`ui::transcript::tests::{a_helper_s_line_does_not_part_the_agent_s_streaming_prose,
the_agent_s_blocks_do_not_part_a_helper_s_streaming_prose}` and
`ui::tests::helpers::an_answer_cut_by_a_helper_s_line_draws_as_the_whole_answer`
(the cut answer's rows equal the whole answer's, the helper's header
below).

## `/wire` to a busy agent (owner, 2026-11-18)

The owner wired to an agent that was busy and read "nothing was wired:
the daemon of … did not answer". The client calls `rkat/wire` on the
other daemon with a 10 s bound (`client::wires::CALL_TIMEOUT`); that
daemon made the engine's edge, saved the card, then awaited
`agents::append_note` to its agent, and the engine applies an append to
a member in the middle of a model step only at the step's end. So with a
model call longer than 10 s the client gave up and said nothing was
wired, while the other side had wired (a half-made wire and a wrong
message). Now `Wires::note` sends the note off the call (its own task, a
failure logged), as `connect_helpers` does, for `rkat/wire` and
`rkat/unwire`. A wire call that still times out (another cause) is
undone on the other side first, and the message says what is the case
(`client::wires::unanswered_wire`): "nothing was wired" only when the
undo found nothing or removed it, else that it is not known.

The audit of the other appends and steers on a client's answer path:
`agents` seat/retire notes (`Agents::send_notes`) are each their own
task, waited for only when the agent is idle and then for at most
`NOTE_WAIT` (2 s); plan mode's note (`local::model`) appends only to an
idle agent and steers a running one; a grant's note (`engine.rs`) and an
approval's steer (`report.rs`) are spawned; `links.rs`' note to a
surviving helper runs in its own loop, not on a client's call; a
helper's ending (`endings.rs`) is a steer from the follower. None waits
on a busy agent's step before answering a client. Pinned by
`cross_workspace::wiring_a_busy_agent_answers_at_once_and_its_note_lands_after_the_step`
(the agent's model call held; both calls answer within 3 s, the wire is
listed at once, each note is in the agent's next request) and
`client::wires::tests::an_unanswered_wire_says_what_is_the_case`.

## An empty answer to another agent's message (owner, 2026-11-18)

The owner saw, after a wired agent's plain acknowledgement woke the
agent, three `⟳ retry n/3: LLM completed without user-visible text,
images, or tool calls`, then `error: Terminal failure: Failed
(RetryExhausted): …` and `turn failed: …` with the same text.

**The engine's rule** (0.9.16, read from the sources and reproduced on the
rig): in `meerkat-core`'s LLM retry loop (`agent/state.rs`), a call whose
blocks read as empty output (`response_reads_as_empty_output`;
whitespace-only text is empty too) is `AgentError::llm_empty_response`, a
retryable `ProviderError` of kind `IncompleteResponse`, unless the run
already had visible or actionable output (`allow_empty_success`). After
the retries `MeerkatMachine`'s `ClassifyAssistantOutput`
(`ClassifyAssistantOutputEmptyTerminal`) ends the run as failed. It does
not look at what started the run (a user's prompt, a peer message, a
system note), and there is no per-run or per-host setting, so (a), an
engine configuration, does not exist; rkat-tui's `blank_text` filter
changes requests only, not the answer. On the rig (scripted model, `" \n"`
and `""`): four model calls, three `Retrying` events whose
`LlmRetryFailure` has kind `RetryableProviderError` and only the message to
say it is an empty answer, then `RunFailed` whose report keeps only the
terminal cause (`TurnTerminalCause { Failed, RetryExhausted }`), the
retried error in its message. The UI said the run's failure (`error: …`,
the transcript's `RunFailed`) and the turn's (`turn failed: …`,
`App::turn_finished`) from the same failure.

**What rkat-tui does** (b): `ui::failures` recognises the empty answer by
its typed cause where there is one (`IncompleteResponse` with the engine's
`reason` detail) and by the engine's words where only prose has it (the
retry, the exhausted run), and per run: the empty answer's retries draw
nothing; its failure is one quiet line on a run this client did not
start and that another agent's message or a daemon-started input
(`Msg::Triggered`) began ("the agent had nothing to add to main-ab12's
message"), and one plain error on the user's own run ("the model returned
an empty answer 4 times: send the message again, or switch the model
(/model)"); any run failure said is not said again at the turn's end. The
persona (agents and helpers) and the wired-agents note say not to send a
message that only acknowledges or thanks; restored conversations get it
through the instruction refresh. The three extra model calls remain: an
upstream report (`.handover/upstream-empty-completion.md`) is filed as
lukacf/meerkat#2411 (2026-11-18).

Pinned by `agents::an_empty_answer_to_a_peer_s_message_is_one_quiet_line`
(rig: the woken agent's client draws only the quiet line, the next user
message is in the next request, the user's own empty answer is one plain
error; before the change it drew the `error: Terminal failure …` line),
`ui::tests::turns::{an_empty_answer_is_one_line_quiet_when_nobody_here_asked,
a_failure_is_said_once}`, `ui::failures::tests::*`, and the persona and
wire-note tests.
