# Evidence — rkat-tui, part 4

Earlier entries of the engineering record, in date order, moved out of
`docs/evidence.md` to keep each file small. Nothing is added here; new
entries go to `docs/evidence.md`, whose topic index covers these too.

## A `fork_off` child wired to its parent by the host, after its spawn (probe, 2026-11-16)

Never tried before (#2232 records that nothing can be set at a fork's
spawn): wiring the child after it is seated, with the host's own call, as
the daemon wires its agents (`MobMcpState::mob_wire_members_batch`). Probe
on the rig (scripted model; the test is kept in
`.handover/fork-wire-probe.rs`, not in the suite): the agent calls
`fork_off` (`member_id: kid`); the child is seated in the workspace's mob
`tui` beside its parent; once the roster lists it, and while the child's
first model call is held, the host wires `(main-…, kid)`.

- Accepted: `MobWireMembersBatchReport { wired: [kid ↔ main-…] }`.
- Usable from the child's next step, inside the run already started: its
  `peers` (the step after the held call) lists `tui/main/main-…`.
- Duplex: the child's `send_message` to that peer id is read by the
  parent's model (a `Comms` notice that wakes it); the parent's `peers`
  lists `tui/main/kid`, and its `send_message` back is read by the child's
  model. The child had ended its first run meanwhile (`FORK-WAITS`); the
  parent's message started another run of it, which read it.
- The engine's outcome delivery is unchanged: one `Background fork_off job
  … finished (completed)` notice reached the parent. It carries the first
  run's end; a later run the child makes (for a message) is told by
  nothing.
- After the outcome the roster still listed `kid` when it was read.

Not probed: whether the edge survives a daemon restart with a restored
child, and whether it goes with the member or must be unwired. Decision
(the owner's, through the coordinator): host wiring works, so `fork_off`
stays and every fork child is to be wired to its parent; the product
change (wiring at the child's seat, the gate's parent-child peer rule for
forks, the personas, a note for a fork's runs after its outcome) is not
built yet.

## Every fork wired to its parent (owner decision, 2026-11-16)

Built on the probe above. What the engine does, each found on the rig:

- **How a fork reaches the customizer.** A `fork_off` child's seat asks the
  spawn customizer once, with `SpawnSource::PersistedForkResume` (its fork
  is committed first) and `spawner_identity` naming the forking member;
  only the gate of its answer is used (`meerkat-mob` 0.9.15
  `fork_build.rs`, "Tool dispatch admission"). So stage A's
  `Asked::Fork` path (`SpawnSource::Fork`) is a prompt-context fork's, and
  a `fork_off` child was bound as `HelperKind::Other`. A rebuild of a
  fork-derived member after a restart asks with `Resume`.
- **A helper's fork carries its source's labels.** A fork of an `assign`
  helper carries `rkat-tui.assign`, so the label test bound it as an
  assigned helper (retired as "finished its task" after its first run).
  `kind_of` now takes the fork sources first: `HelperKind::Fork`
  (persisted as `"fork"` in `tui_helpers.json`; the bindings an earlier
  build wrote still open, a fork among them as `Other`, told of as before).
- **Where a helper's fork sits.** With `helpers.max_depth = 2` an
  `assign` helper's `fork_off` child is seated in the helper's own mob
  (`tui`), path `[scout, kid]`; it is wired to the helper and not to the
  agent (its `peers` lists `tui/main/scout` only; the roster's `wired_to`
  of `kid` is `[scout]`).
- **The edge across a restart.** With the follower's re-wire of a
  restored fork switched off for the probe, the next start's roster still
  names the edge and the parent's message reached the restored fork's
  model: the mob keeps it. The re-wire stays (idempotent, as for agents:
  an edge it lost is made again).
- **The edge and a retire.** A retired fork leaves its parent's
  `wired_to` (the engine's disposal unwires it); nothing of ours unwires.
- **A first run that ended before the edge.** A fork whose first run
  makes no call ends before the follower wires it; the edge lands after
  and the parent can message it (the restart test's first half: its
  `wired_to` names the agent after a call-less first run).
- **Timing of the edge.** On the rig the edge always landed before the
  fork's first tool call, with or without a wait (the tests pass with the
  latch disabled), but nothing orders them: the follower wires at the
  child's `MemberSpawned`, the child's run starts on its own. So the
  fork's gate holds each call until the follower opened a latch (wired, or
  given up: its sender dropped), at most `WIRE_WAIT` (15 s,
  `ApprovalGate::waiting_for`).

What was built: `HelperKind::Fork`; the follower wires every fork (fresh or
restored) to its parent through the host (`mob_wire_members_batch`, the
parent the helper above it on its path, else the owner's agent; a parent in
another mob is logged and left unwired); the latch; `Agents::agent_peer`
already lists a fork as the parent's own helper (it is in
`registry.live_for`), so the parent's message to it is a peer message (no
review). A fork's child-to-parent message is reviewed, as every helper's to
its parent is (unchanged). Endings: a fresh fork's first run is decided but
not told (the engine's "Background fork_off job … finished" tells it); each
later run that leaves it idle is told as a kept member's (`WentIdle`), the
same rule for a last message to the parent; a fork restored after a restart
has every run told (its first run's outcome came in the earlier daemon).
The personas name the three ways in three lines and say a fork is wired to
its parent alone.

Pinned by `forks::{a_fork_and_its_parent_talk_both_ways_and_its_later_runs_are_told,
a_helper_s_fork_is_wired_to_the_helper,
a_restored_fork_is_wired_and_a_retired_one_is_not}`,
`agents::children_are_wired_to_their_parent` (formerly `…_except_forks`,
which asserted the opposite), `approval::admission::tests::a_call_waits_for_the_fork_s_edge`,
`mobs::endings::tests::a_fork_is_told_of_its_runs_after_the_first`,
`bootstrap::persona::tests::children_are_told_who_they_can_reach`.
Confirmed failing without the change: `a_helper_s_fork_is_wired_to_the_helper`
(before the kind fix: `peers` empty; the helper's fork was bound as an
assigned helper) and every fork test before the follower wired forks
(`peers` empty). Not shown failing: the latch (the race did not happen on
the rig); its unit test pins the wait itself.

A message to a finished `assign` helper: the helper's peer id is
remembered (the newest 64) as its retire starts, before the force-cancel
and retire, and the gate answers a `send_message` to it with "helper
`scout` finished its task and was retired; start another with `assign`
for more work" (the wired-agent "unreachable" path: `Agents::agent_peer`
counts the id as the caller's own helper, `AgentAttendance::unreachable`
gives the reason). Before, the engine's
`peer_not_found_or_not_trusted`. A message sent in the moment between the
"finished" decision and the peer id's record still meets the engine's
error. Pinned by `assign::a_message_to_a_finished_helper_says_it_was_retired`
(fails without the change with the engine's error).

## A restored mob's destroy refused for a few seconds (2026-11-16)

Hosted failure of `mob_destroy::a_mob_restored_by_a_later_daemon_is_destroyed_with_its_database`
on 8d27a0f: `mob_destroy_incomplete`, "the observer drain refused: 5 owner
handle(s) still observe this mob database", `retryable: true`. Reproduced
locally under load: 3 of 20 and 2 of 15 rounds (two cores, two busy loops
at the tests' priority, `taskset -c 0,1`); the single-daemon sibling 0 of
20. What is known:

- The count is `Arc::strong_count` of the database observer's owner token
  (`meerkat-mob` 0.9.15 `SqliteMobStores::drain_observers`): stores,
  storage bundles, handles or runtimes opened on the path, and store
  operations whose blocking work still runs.
- After the failure the test drained the observer itself every 250 ms: 5
  owners for about 5 s (20 tries), then `Ok(NotFound)`, so they let go on
  their own. The destroy's own retries span about 1 s (10 × 100 ms, each
  after the host's `after_destroy` hook).
- None of ours in the second daemon, each checked positively with logs:
  the restored member `w1` was never followed (it is restored dormant; its
  customizer never ran, so no `Followed` handle, stream or mob-events
  subscription); the client's mob-wide streams were opened on `tui` only;
  `MobProfiles` keeps definitions and drops the snapshot's handles at once.
  In the first daemon the follower's handle exists and the destroy passes:
  `MobDestroying` ends the follow, and `after_destroy` closes clients'
  streams (`daemon::serve`).
- The second daemon was the wrong place to look: the five belong to the
  first one. Both daemons run in the test's one process, and the observer
  registry is the process's, keyed by the database's path, so the second
  daemon's stores attach to an observer the first daemon's leftovers
  still own.

Resolved (later the same day). Probe: a thread in the test polled
`SqliteMobStores::drain_observers` every 10 ms from before the first
daemon's quit, beside the strong counts of the first daemon's
`MobMcpState`, `HelperRegistry` and `Local` (weak references taken while it
served), all with wall-clock times next to the captured log.

- In a round that passes, the first daemon's quit takes the owners 6, 5,
  0 and the mob host to 0 within about 290 ms, before the quit returns.
- In each round that leaked (2 of 10, 2 of 8 under load) the quit left
  5 owners, the mob host at 3 and the registry at 4 (`Local` at 0), and
  all of them went in one 10 ms poll, 10.0 to 10.6 s after the `team` mob
  had shut down. With the daemon stopped, nothing logged then except a
  temporary line at the end of `Activity::check`: its end fell within 5 ms
  of the release in both leaking rounds (a check started during the quit,
  ended 10.57 s later), and no check that long ran in the other rounds.
- Five is one `MobHandle`: it holds five distinct store objects of the
  mob's database (`events`, `identity_member`, `identity`, `run_store`,
  `runtime_metadata`, `meerkat-mob` 0.9.15 `runtime/handle.rs`), each
  holding the observer's owner; clones of a handle share them. The handle
  is the first daemon's mob host's managed entry for `team`, alive as long
  as the host is.
- The holder of the host: `Activity::check` (`src/daemon/activity.rs`),
  the idle question spawned on the runtime. It holds the `Activity`,
  whose probe holds the runtime's `MeerkatMachine` (and through it the
  agents' tools and the mob host). A run end or an answered input during
  the quit starts one; the shutdown then unregisters the conversation, the
  probe's input list fails, which counts as one input held, so the
  question goes on to its bound, `SETTLE_WAIT` (10 s). The second daemon's
  destroy, about 600 ms after the quit, gave the drain 1 s.

Ours, and only of two daemons in one process (the rig; a daemon process
that stops exits, and its tasks with it), so no user saw it. Fixed:
`Activity::stop` ends a question under way at once and refuses new ones;
the daemon calls it first in its stop, after the agents' sockets close
(`Daemon::serve_until`). Tests: `daemon::activity::tests::the_stop_ends_the_questions_and_lets_the_record_go`
and `nothing_is_asked_after_the_stop` (both fail with `stop` a no-op), and
`a_mob_restored_by_a_later_daemon_is_destroyed_with_its_database` now
asserts that the first daemon's mob host is gone when its stop returns.
No retry of the destroy anywhere: the engine's 1 s is enough once nothing
of ours outlives a stop. Loaded rounds of the module (two cores, two busy
loops at the tests' priority in the same slice): 5 of 20 failed before
(each the restored test, "5 owner handle(s)"), 0 of 20 after.

## `delegate` withdrawn (owner decision, 2026-11-16)

`assign` replaces the engine's `delegate`: while a `delegate` ran, its
caller heard no one and could not answer. What was done:

- **Withdrawn.** `delegate` is in every member's tool access policy's deny
  list (`approval::policy::WITHDRAWN_TOOLS`, merged by
  `mobs::customizer::tool_access_policy`, agents included), and never
  deferrable (`daemon::deferral::DIRECT_MOB_TOOLS` is the withdrawn list:
  a search must not offer it). Shown positively: a real agent's request
  carries `assign` and no `delegate`, its helper's no `delegate`
  (`assign::delegate_is_withdrawn_from_agents_and_helpers`,
  `tool_costs::an_agent_s_request_carries_every_tool_definition`,
  `deferral::a_search_reveals_its_matches_and_the_schedule_fires`).
- **Who refuses a call of it.** Probed in that test: the engine refuses the
  call before any dispatch, the gate's included, in its own words: the
  agent's `{"error":"access_denied","message":"Tool 'delegate' is not
  allowed by policy"}`, a helper without mob tools
  `{"error":"tool_not_found",…}`. Neither text says what to use; the
  engine's `ToolError::AccessDenied` carries no host reason (an ask, not
  filed). The gate's own refusal, `Tier::Unavailable` with
  `DELEGATE_UNAVAILABLE` ("start a helper with `assign` … or `fork_off`
  …"), modelled on the shell jobs', is for a call that reaches it anyway:
  `ActionKind::Withdrawn` for the engine's tool, also when the session
  offers none of the name; an MCP server's `delegate` is reviewed as any
  foreign tool (`approval::policy`'s
  `a_withdrawn_tool_is_unavailable_with_what_to_use_instead`,
  `approval_policy::an_mcp_tool_named_like_a_builtin_is_not_trusted_like_one`).
- **Removed** with it: `DelegateCalls` (the agent's and each helper's
  `delegate` calls followed from their events), `CallEnded`, the orphan
  retirement of a timed-out call's helper, `How::TimedOut` and its note,
  `open_delegates` with the retire of open calls' helpers at the daemon's
  stop, `default_delegate_wait` (#2207) and the persona's
  `implicit-<your session id>` line (#2208, #2225).
- **Kept** for a realm an earlier build wrote: its `delegate` helpers are
  members of `implicit-<session>` under the `delegate` profile, bound in
  `tui_helpers.json`. `settle_left_helpers` at the start marks one still
  seated `left_over` (was `CallEnded::CutOff`) and tells one gone as
  `DaemonStopped`; `HelperEndings` tells a left-over one when its run ends
  (`How::Finished`, its note reworded: "The `delegate` call that started it
  ended before it did …") and retires it through
  `delegates::retire_left_helper` (was `retire_orphan`: only a member still
  listed under the `delegate` profile). The customizer's `delegate`
  profile seat, the client's implicit-mob following and the `delegate`
  tool line and helper kind of a stored transcript stay as they are.
  Shown by `helper_endings::a_delegate_helper_an_earlier_build_left_finishes_and_answers_its_agent`:
  the state is made as that build's `delegate` made it, through the mob
  host (a durable member of `MobDefinition::implicit`'s `delegate`
  profile, its owner the agent's session); the next daemon's engine
  restores and runs it, its answer is held for the agent, it is retired,
  and the user's next message carries the answer. The first run of that
  test failed until `open_delegates` went: the old stop retired the
  helper as an open call's. The binding file of the first release
  (`tests/fixtures/state-0.0.1/realm/tui_helpers.json`, a `delegate`
  helper in an implicit mob) still opens (`state_fixtures::the_daemon_files_open`).
- **Found while porting**: a client of one agent could `mob/force_cancel`
  another agent's helper seated in the workspace's mob (an `assign` or
  `spawn_member` helper): `Local::admit` judged members of `tui` only as
  agents. It now judges a non-agent member of `tui` by whom it works for,
  as any helper (`daemon::a_client_cannot_cancel_another_agents_helper`,
  failing before the change with `{"cancelled":true}`).
- **The tests**: every test that used `delegate` gets its helper with
  `assign` now; the scripts key on the messages (`common::is_helper`,
  `told_finished`, `after`), since the agent and its helper call the model
  at once, and a test that needed the agent running while its helper ran
  holds the agent in a gated or unanswered model call. The interrupt
  tests pin that Esc stops the agent's held run and nothing of its
  helper's (there is no cut-off call any more). The resumed-run tests stop
  the daemon while the agent is held in a model call beside its helper:
  the engine resumes the run, which makes that call again, and restores
  the helper, which runs anew.

## Checkpoints of long runs (owner decision, 2026-11-16)

The owner hit `Terminal failure: Failed (TurnLimitReached): turn limit
reached` in real use; rkat-tui never set the engine's limit. Agreed: the
limit becomes a checkpoint.

- **What the engine does at the limit** (meerkat-core 0.9.15
  `agent/state.rs` `run_loop_rounds`: the check `turn_count >= max_turns`
  at the top of each round, after the last round's tool results are
  committed; `turn_execution_authority.rs`: `TurnLimitReached` maps to
  `AgentErrorClass::MaxTurns`). Probed on the rig with the limit at 10: the
  run makes exactly 10 model calls, ends with `RunFailed` whose
  `error_report` is `{class: MaxTurns, reason: TurnTerminalCause {outcome:
  Failed, cause_kind: TurnLimitReached}, message: "Terminal failure: Failed
  (TurnLimitReached): turn limit reached"}`; the session's last message is
  the tenth call's `ToolResults` (no dangling call); a plain input after it
  runs in a new run with the whole conversation (23 messages, both user
  inputs). A new run counts from zero (a resumed one carries its count).
- **How the limit is set.** `AgentConfig::max_turns` (`config.rs`, default
  `DEFAULT_MAX_TURNS = 100` applied in `AgentBuilder::build_inner`), which
  the factory takes from the realm config's `[agent] max_turns`
  (`factory.rs` `builder.max_turns`). No spawn spec or turn option carries
  it. rkat-tui sets it as a load-time override of every read of the realm
  config (`RealmConfigStore::set_turn_limit`), from
  `agent.checkpoint_steps`, so agents and helpers alike get it. Probed: a
  session keeps the limit it was built with (a `/set` while it lives did
  not change its next run: 10 calls again), so the setting applies to the
  conversations and helpers started after a change
  (`checkpoints::a_project_cannot_set_the_checkpoint_and_set_reaches_the_next_conversation`).
- **The status run** is a member turn with a tool overlay whose
  `tool_choice_plan` is `[ToolChoice::None]` (`MemberHandle::start_turn_bounded`,
  its answer read with `wait_bounded`), so it is one model call with no
  tools; the request is recorded with `ToolChoice::None`.
- **The review** is the classifier's (`ActionClassifier::review_checkpoint`,
  one tool-less call in the stage-1 time budget, `approval/checkpoint.rs`)
  on the reasoning-blind session transcript; a first-line `CONTINUE:` or
  `STOP:` decides, anything else, an error, a timeout or a classifier with
  no model (the trait's default) stops.
- **Decisions the brief left open.** The status and continue runs show in
  the agent's transcript as runs the daemon started (labelled), beside the
  one verdict line; the cap is checked before the review (no classifier
  call when it is reached; with 0 every checkpoint stops); a helper's
  streak goes on only from its continue run (two runs after the one it
  continued) and breaks on any other run of it; a user's message to an
  agent during its checkpoint cancels it, as Esc does; Esc while the
  classifier reviews reaches the daemon because the agent reports busy
  during its checkpoint (`rkat/status`), and the client's cancel is
  observed before it is forwarded. Nothing is persisted: a daemon stop
  aborts the checkpoint; the next start resumes a status run that was in
  flight, which finishes, and nothing follows it
  (`a_stop_during_a_checkpoint_leaves_the_agent_idle`).
- **Helpers.** A helper's run at the limit (`Terminal::Limit`) is no
  ending: `HelperEndings` hands it to the checkpoint and holds the status
  run's end too, so an `assign` helper is not told failed or retired
  meanwhile. A stop tells the parent (`How::CheckpointStopped`), retires an
  `assign` helper with its status as its answer, leaves a member seated.
  A fork's first run is the engine's to tell: at the limit its own
  `fork_off` outcome says that run failed, whatever the checkpoint does
  after (not ours to change).
- Tests: `tests/it/checkpoints.rs` (14), `approval::checkpoint`,
  `daemon::checkpoint`, `mobs::endings::a_run_at_its_limit_goes_to_its_checkpoint_before_any_ending`.

## A fork wired before it is seated (2026-11-16)

Hosted CI failed `forks::a_restored_fork_is_wired_and_a_retired_one_is_not`
on commit 4fec2f6: the follower wired the fork when its event stream
opened, the engine answered `mob member not found: kid`, and 9 ms later
logged `spawn built … elapsed_ms=1654`: the member's stream opens before
the roster lists it, and a slow build widens that. The one attempt was
the last. `wire_to_parent` now waits until the roster lists the fork
(looked at on its `MemberSpawned`, from the mob's structural events, and
else after a pause of 25 ms doubling to 500 ms) and tries a "not found"
again, within 12 s (inside the 15 s the fork's calls wait); the latch
opens when the edge is in place, or when the wire gives up. It runs off
the follower's task, which reads the fork's events meanwhile; a restored
fork takes the same path. `forks::a_fork_wired_before_it_is_seated_is_wired_once_it_is`
wires as the spawn is announced (`HelperRegistry::wire_forks_early`, a
test hook) and failed before (the edge never came: the wait for it timed
out at 30 s). Loaded rounds of `forks::` (`taskset -c 0,1` beside two
busy loops in the build slice, 20 rounds each, the old one-attempt wire
for "before"): the new test 20/20 failed before, 0/20 after;
`a_restored_fork_is_wired_and_a_retired_one_is_not` 6/20 before, 3/20
after. Those 3 are another cause, found next ("A fork stopped in its
first run"): the test stopped the first daemon during the fork's first
run, and the engine retires a fork whose first run a stop cancelled.

## A fork stopped in its first run; who retired `kid` (2026-11-16)

The 3 open failures of `forks::a_restored_fork_is_wired_and_a_retired_one_is_not`
(the previous entry) are the test's, and the retirement is the engine's.
Found with the whole captured log of each failing round (5 of 20 loaded
rounds) and a warning with a backtrace at every place of ours that
retires a member (`mobs::stop_helper`, which `HelperEndings::retire`,
`retire_done`, `cancel_helpers` and `retire_left_helper` all reach, and
`Conversations::retire`): none of ours fired in any of the five.

- **The wait was wrong.** The test waited for "Background fork_off job"
  in any request of the parent, meaning the fork's outcome. The
  `fork_off` call's own result says the same words ("When it ends, the
  result is added to your conversation as \"Background fork_off job <id>
  finished\"", `meerkat-mob-mcp` 0.9.15 `agent_tools.rs`
  `detached_started_note`), so the wait passed as soon as the call
  returned, and on a loaded machine the stop came while the fork's first
  run was still in its model call. The tests now wait for the notice
  itself, a message of the parent's request other than the call's result
  (`forks.rs` `outcome_heard`).
- **What the engine does with a fork stopped in its first run.** The
  shutdown cancels the run ("the machine refused to suspend the run; it
  is cancelled ... cause=RequeueStop"); the child's supervisor
  (`meerkat-mob` 0.9.15 `runtime/handle.rs`
  `fork_member_then_run_detached`, its task awaiting `wait_bounded`)
  takes that for a failed turn and calls `retire_failed_fork_child`
  (`retire_with_descendants`). The retirement starts after "mob shutdown
  admitted ... in_flight_retirements=0", the shutdown interrupts it
  ("interrupting in-flight member retirement for shutdown"), its effect
  custody is retained and the mob actor ends "crash-quiescing ... for
  cold replay". The next start re-drives the started retirement to
  "member retirement settled: retired", and the parent is told
  `Background fork_off job … finished (failed)`, whose error says the
  input "stays queued ... and runs ... on the next start" and "helper
  retirement also failed: mob actor reply channel closed". It comes as a
  run of its own: unloaded, the start woke the parent with it; on two
  loaded cores 13 of 20 starts did not within 30 s (the re-link found the
  completion already admitted, `fork_relink.rs` `relink_owned_child`
  `AlreadyDelivered`), and in 5 of 6 probed starts it came about 300 ms
  after the parent's next run (the user's message) ended, not in it. The engine's own re-link rule is the opposite for an
  end imposed from outside ("stop, destroy, cancel ... is
  `restart_interrupted`" and the child stays seated, `fork_relink.rs`
  module docs); the live supervisor decides first.
  The roster no longer lists the fork; it is never rebuilt, so no
  customizer call and nothing for the follower to follow (that is why the
  second daemon logged nothing of it). Pinned by
  `forks::a_fork_stopped_in_its_first_run_is_retired_and_its_parent_told`
  (the fork's model call held, the stop sent, the next start's roster and
  the parent's notice read; it also asserts that the call's result names
  the outcome's words before the outcome came). Upstream report drafted,
  not filed (`.handover/upstream-fork-retire-interrupted.md`):
  `ForkOffCompletionStatus` has `RestartInterrupted` and
  `SupervisorStopped` for this, which keep the child.
- **The engine's rule for a fork's life after its outcome** (unchanged by
  this, and what the personas say): a completed first run leaves the
  child seated until someone retires it (`ForkOffCompletionStatus::Completed`,
  "the child stays seated for further work"; `retires_child` is
  `MaxRunElapsed | Failed`; the tool's description: "a finished child
  stays seated until you retire it"). Only a failed first run, a
  `max_run_secs` that elapsed, or a call dropped before its handoff
  (`retire_child_if_abandoned`, the blocking route only) retires it; the
  detached completion custodian records and delivers the outcome and
  retires nothing. A completed fork survives a daemon restart (the passing
  rounds of the restored-fork test).
- Loaded rounds of `forks::` (`taskset -c 0,1` beside two busy loops in
  the build slice, 20 rounds each): `a_restored_fork_is_wired_and_a_retired_one_is_not`
  failed 5 of 20 before (each with the pattern above) and 0 of 20 after;
  `a_fork_stopped_in_its_first_run_is_retired_and_its_parent_told` 0 of
  20 (a first version that looked for the parent's notice at the start,
  or right as the user's run ended, failed 13 and 10 of 20: the notice's
  timing above); the other three fork tests 0 of 20 before and after.

## Blank text on the wire: LiteLLM's "Empty message content sanitised" (2026-11-17)

- Seen in real use behind LiteLLM: `[System: Empty message content
  sanitised to satisfy protocol]` in the conversation. The string is not
  rkat-tui's or the engine's (grep of both). No copy of LiteLLM is on this
  machine and nothing was fetched, so that LiteLLM writes it, and when
  (assumed: when it forwards to a provider that refuses empty message
  content), is an assumption, not checked.
- Probe (the rig's fake OpenAI endpoint, a step "text then a tool call"
  with the text `"\n"`, `""` and `" \n\t "`, and one with no text; the
  next request's raw body recorded), engine 0.9.15:
  - Stored (both styles): the text block stays as the model sent it.
    Chat Completions stores `"\n"` and `" \n\t "` with no metadata and no
    block at all for `""`; the Responses API stores all three with
    `OpenAiAssistantMessage { id: "msg_N", response_id }`.
  - Sent, Chat Completions: `{"role":"assistant","content":"\n","tool_calls":[…]}`
    and `" \n\t "` likewise; `""` and no text give `"content": null` with
    the tool calls (valid). A step of only blank text, no call, would go as
    `"content": null, "tool_calls": []`.
  - Sent, Responses: `{"type":"message","role":"assistant","id":"msg_1","status":"completed","content":[{"type":"output_text","text":"\n","annotations":[]}]}`,
    the same with `"text": ""` (the engine replays an "identity-only empty
    message" of a step it admits, and a self-hosted server's steps are
    admitted: one issuer), and `" \n\t "`. No text: no message item.
  - Tool results: none of the engine's tool results or ours in the probe
    were blank; an empty one would go as `"content": ""` /
    `"output": ""`.
  - The Anthropic dialect drops empty text but not whitespace-only text
    (`lowers_to_content`, `project_anthropic_assistant_blocks`); Gemini
    likewise.
- Fix (`daemon::blank_text::for_the_wire`, applied by the client
  decorator `SchemaCompat` to every request's messages, in all of its
  methods that take them, so pressure and cache lowering see the same
  messages): an assistant `Text`/`Transcript` block empty after trimming
  is left out when it carries no metadata, `OpenAiResponse` or
  `OpenAiAssistantMessage` (the plain form the engine sends for a step it
  does not replay as received; reasoning stays, and the engine drops a
  reasoning item with no output item after it itself); one with Gemini,
  Anthropic or OpenAI reasoning metadata stays untouched; an assistant
  message left with no block is left out; a tool result that is text only
  and blank goes as `(no output)`. User, system and notice messages are
  never changed. A conversation with nothing blank passes through as the
  same `Arc` (byte for byte the engine's request). What is stored is not
  touched.
- Other sources looked at: an interrupt before any text (the engine
  commits whatever blocks it has; an empty assistant message would be left
  out by the same rule); our tools' empty cases all answer in words
  (`(empty file)`, `No files matched`, `No matches for`, `no notes saved`,
  fixed texts of `assign`, `compact_ready`, the watch tools, `skill_read`,
  `tool_search`), except `note_read` of a note whose file the user
  emptied, which answered `""` and now `(empty note)`; a user message
  cannot be sent empty from the input (Enter on a blank draft sends
  nothing).
- Tests: `daemon::blank_text::tests::*` (each shape, signed thinking and
  reasoning untouched, tool calls kept, a message left empty, a blank tool
  result, user messages); `litellm::blank_text_before_a_tool_call_is_never_sent_back`
  (both API styles, the raw bodies; failed before with
  `request 1 sends blank text at ["input[2].content[0].text"]`; also pins
  the stored blank blocks, the real text's item byte for byte, and no bare
  bullet in the transcript); `file_tools::no_file_tool_answers_with_blank_text`;
  `memory::tools::tests::an_emptied_note_reads_as_empty_note`. Upstream
  report drafted, not filed: `.handover/upstream-empty-text-parts.md`.

## A nested helper's note sent to a parent being retired (2026-11-17)

- Hosted CI on 5aaf6c9: `mobs::a_helper_below_a_raised_depth_limit_starts_one_more`
  timed out waiting for the note of the nested `assign` helper `inner`.
  The daemon's log: `scout` (its parent, an `assign` helper whose run had
  ended "waiting for inner") was decided done and its retire was under
  way ("member retirement stage started … agent_identity=scout"), then
  `a helper was not told of its own helper's ending helper=tui/scout
  error=mob member not found: scout`, then `inner` retired. The recipient
  was computed from the registry, which still listed `scout` until its
  retire settled; the send was refused (or, a moment earlier, accepted
  by a helper about to be retired and never read), and nothing fell back.
  A real race in the product, not the test's assumption.
- Fix: `HelperEndings::deciding`, one lock held while a helper's going
  idle is decided (`decide_idle`: under it, the runtime is asked once more
  for the helper's unfinished input; a note that landed after the last
  look keeps the helper going) and while the daemon sends a note to a
  helper (`HelperEndings::while_unsettled`: nothing is sent to a helper
  whose ending was settled). `Agents::tell` passes a note its helper
  recipient did not take (settled, or the send refused) to where that
  helper's own ending would go, up to the agent, once; the clients' line
  names the helpers passed over.
- Tests: `mobs::a_nested_helper_s_note_that_lands_before_its_parent_is_decided_goes_to_the_parent`
  and `mobs::a_nested_helper_s_note_after_its_parent_was_decided_goes_up_to_the_agent`
  order the two endings with test hooks (`before_deciding`,
  `before_retiring`). The second failed before the fix every time (the
  note to the retiring `scout`, the agent never told); the first passes
  before and after (the window it guards, a note accepted between the
  last look and the decision, could not be forced without a hook inside
  the engine's send) and pins that the note goes to `scout` only.
- Loaded rounds of `mobs::` (`taskset -c 0,1` beside two busy loops in the
  build slice, 20 rounds each, the loops stopped and none left after):
  before the fix `a_helper_below_a_raised_depth_limit_starts_one_more`
  failed 9 of 20 and the new after-the-decision test 20 of 20; after it
  all ten tests passed 20 of 20.

## An interrupt is bound to its run, and returns what the agent did not read (2026-11-17)

An owner report on 0.0.14: the agent in a long foreground shell call, a
message typed meanwhile (a steer, waiting for the tool), Esc three times
within about a second. Shown: `error: Run was cancelled` twice, the typed
message "delivering…" and then a new run whose first shell call was
denied "the user stopped this turn from the approval dialog", "the
conversation could not be read again: mob/stream_open failed … no live
session actor", the 10 s hard cancel, and `interrupt incomplete:
mob/hard_cancel_member failed … must resolve through MeerkatMachine …
Runtime not ready: running`.

Reproduced on the rig with the code of 4411ad9 (scripted model, a real
`sleep 30` shell call, a steer admitted during it, three
`Effect::Interrupt`s 300 ms and then 600 ms apart): press 1 sent
`mob/stop_member_run` for run A, which ended at once (`run_failed`
"Run was cancelled"); the runtime then ran the steer as a follow-up run B
(the client marked it delivered on B's `run_started`) whose shell call
started; presses 2 and 3 at 300 ms only said "press again in N ms"; at
600 ms spacing press 3 was past the grace and sent `mob/force_cancel`,
which named no run and so hit B (and the daemon's observer marked the
gate's Stop on B, the engine's current run: hence the denial of B's call
when it needed a review); 10 s after press 1 the client sent
`mob/hard_cancel_member`, again whichever run was current, killing B.
Every escalation was bound to the turn, not to the run.

What the engine offers (0.9.15, read in `meerkat-runtime`):
`MeerkatMachine::stop_run(session, run)` and
`hard_cancel_run_if_current(session, run)` compare the run with the
machine's current run under the session's gate (a late call is
`NotCurrent` / `false` and touches nothing newer); `stop_run`'s receipt
says every contributor staged for the run reached its terminal and none
started a successor, and a steer that only joined at a boundary is
abandoned unless its append survived. `recall_queued_input` abandons an
input only if it is still `Queued`, in one transition with a run's take
of it, and answers `NotQueued { phase, run_id }` otherwise. The mob's
`force_cancel_member` and `hard_cancel_member` name no run.

The rule chosen: an interrupt returns every message of the user's that
the agent has not read to the editor, in typed order, and nothing typed
during the interrupted turn starts a run by itself (consistent with ↑'s
recall and with "a steer the runtime dropped returns to the editor").
`rkat/interrupt` (`daemon/local/interrupt.rs`) does, in order: recall
each named input still queued (so the stop cannot stage it into a
successor); mark the gate's Stop for that run only
(`ApprovalEngine::interrupted`, which refuses a run a newer one replaced);
stop exactly that run (`stop_run`, or `hard_cancel_run_if_current` when
forced); stop any other run that holds one of the messages (a follow-up
run: it belongs to the interrupted turn), and read each message's fate:
abandoned or superseded comes back, applied or consumed stays. The client
(`runner/turn.rs`) binds the interrupt to the run it named (or the one the
daemon names for `Current`); a force and the deadline's hard cancel name
that run; once it has ended, presses within `INTERRUPT_REPEAT` (2 s) of
each other send nothing and say once "the turn is already stopped"; the
turn waits for the interrupt's answer before it ends; a steer whose send
was answered after the press is taken back by a second call
(`InterruptTarget::Inputs`); a follow-up run's start no longer marks the
turn's steers delivered while it is interrupted. The UI keeps the
returned messages (`Msg::Returned`) until the turn's end and puts them,
with the ones it held, in the editor with one line; presses in the
window after an interrupt never arm the editor's Esc Esc clear.

Wording: the agent's own cancelled run draws nothing (its end's one line
says it); `DenyReason::Interrupted` ("the user interrupted this turn; the
call was not run") beside `Stopped` (the dialog's Stop), the cause kept in
the gate's `StopState`; a refused stop is said as what it means and to
press Esc again (`plain_refusal`), the engine's text in the daemon's log
and an `interrupt` audit line; the catch-up after a reseat opens the
stream again every 250 ms for up to 10 s while the engine refuses it with
"no live session actor" (`runner/switch.rs` `reopen_settled`), and says
plainly when it persists. Engine interrupt methods are no longer sent by
the client (`mob/stop_member_run` etc. stay served for other callers;
their observer binds a stop's Stop mark to its `run_id`).

Persona: one line merged with "to run a command while you keep working":
a command likely to run longer than about 30 seconds goes to an `assign`
helper unless the user asked for it to be run directly.

Tests: `client_turns::three_presses_during_a_slow_shell_stop_one_run_and_return_the_typed_message`
(the report's order through a real `App`: one stop of the first run,
every `rkat/interrupt` names it, no engine interrupt method forwarded, one
model request, the message back in the editor and not in the session,
"already stopped" once, none of the engine's texts in the transcript);
`client_turns::one_esc_stops_the_run_by_its_id_and_keeps_a_message_already_read`;
`client_turns::a_forced_interrupt_cancels_its_run_and_never_a_later_one`;
`client::runner::tests::{presses_after_the_interrupted_run_ended_touch_no_later_run,
the_first_press_stops_its_run_and_a_later_one_forces_that_run,
the_interrupts_answer_returns_the_unread_messages_before_the_turn_ends}`;
`approval::engine::tests::an_interrupt_stops_its_own_run_only_and_says_so`;
`daemon::local::interrupt::tests::a_refused_stop_is_said_in_plain_words`;
`ui::tests::turns::interrupted_turn_returns_the_unread_messages_to_the_editor`.
Changed to the rule: `client_turns::a_steer_queued_behind_an_interrupted_run_runs_after_it`
(now `…_comes_back`), `an_interrupt_during_a_stalled_model_request_ends_it_and_loses_nothing`
(the steer comes back and is sent again), `interrupt_then_recall_then_resend_during_a_stall_delivers_once`
(the interrupt may be what takes it back), `ui::tests::turns::interrupted_turn_sends_held_messages_next`
(replaced), and the three `resumed_runs` tests through `interrupt_and_go_on`
(one `rkat/interrupt` for the run by its id instead of one forwarded
`mob/stop_member_run`; the typed message comes back instead of running). The new tests use the new method and messages, so they were
not run against the old code; the reproduction above is what fails
there. Remaining window: a message admitted between the client's press
and the daemon's recall is taken back by the second call, after the run
it may have started has begun (it is stopped then).

## `/btw`: a side question beside the run (2026-11-17)

Owner-approved (plan item 6). Where it runs: the daemon (`rkat/btw`,
`daemon/local/btw.rs`, `daemon/btw.rs`), which has the session and builds
model clients the way the classifier's are built
(`AgentFactory::build_llm_client_for_identity` for the session's durable
`SessionMetadata::llm_identity()`, the agent's current model and auth
binding, not the classifier's model; the rig's scripted client when a
test installs one). The request has no tools, `btw::SYSTEM` as system
prompt and one user message (`btw::prompt`).

What the engine gives: `SessionService::read_history` is the committed
transcript only; a run's messages are committed when it ends (the first
rig test read zero messages while the agent's first run sat in a shell
call). So the record is the stored history (`btw::record`, bounded by
`btw::BUDGET` = 60 000 bytes: past it the first user message, a line
"[… N messages in the middle of the session are left out here …]" and
the latest messages that fit; one tool argument or result at most 4 000
bytes) plus the running turn as the client's transcript shows it
(`Transcript::turn_text` from the turn's first block, without `/btw`
notes, its last 30 000 bytes), plus the running tool's name and seconds
from the status bar's open tools.

Nothing is written to the session: no append, no input, no run; the call
is not a mob or session method. Its usage is counted under the session as
a classifier call's (`Ledger::side_question`), so `/cost` shows it. One at
a time per client (the UI refuses a second; the runner guards too);
`rkat/btw_cancel` aborts the daemon's task (the client numbers each
question), and `rkat/btw` is in `CANCELLED_ON_LEAVE`. Bounds: 60 s in
the daemon, 75 s in the client. A call aborted mid-stream reports no
usage, so its tokens are not counted (not verifiable without a provider).

The note is `Block::Btw`, drawn dim and labelled (`↳ btw: …`), exported
as `## btw (a side question, not part of the conversation): …`; it lives
only in the client's transcript, so a re-attach or `/resume` (which show
the conversation from the daemon) do not have it, and nothing is stored
on disk. Esc: a pending `/btw` takes the first Esc and cancels only it;
the next Esc is the usual ladder.

Tests: `btw::a_side_question_during_a_slow_tool_leaves_the_run_alone`
(answered while a real shell call runs; the side request has no tools,
the running turn, the tool's line and the question; the session's message
count is unchanged; the agent made its two calls and neither, nor the
stored session, holds the question or answer; 777 input tokens counted
under the session), `btw::a_pending_side_question_is_one_at_a_time_and_cancels_alone`
(during a held model call: a second refused, a cancel leaves the run to
its answer and never answers; idle answered over the committed history),
`daemon::btw::tests::*` (the budget rule, the prompt, cutting),
`ui::tests::btw::*` (asked at once during a turn with the running tool
and the turn's text, the block, `/export`, the status segment, Esc's
order, one at a time, the usage error) and
`ui::render::tests::a_btw_block_is_a_labelled_dim_side_note`. These are
tests of a new feature: they do not compile without it, so none was run
against the old code.

## One answer, one block: what the OpenAI dialect streams between text deltas (2026-11-17)

- Seen in real use behind an OpenAI-compatible proxy: one long Markdown
  answer drawn as several assistant blocks, cut inside a word, each piece
  a new `•`, the quote's bar lost on the continuation. The transcript made
  one block per run of text deltas and closed it on `TextComplete` and on
  any reasoning delta.
- Engine 0.9.15, read: `TextComplete` is emitted once per model step,
  after the whole response, with the step's text (`agent/state.rs`); the
  text is `BlockAssistantMessage`'s `Display`, its text blocks joined
  with no separator. The block assembler starts a new text block when a
  delta's provider meta changes (a Responses message item's id), but every
  live `TextDelta` carries only the step's core-minted
  `assistant_message_id`: the events do not say where a provider's text
  part or message item ends. Responses API: every
  `response.output_text.delta` is a `TextDelta` (an empty one too);
  every `response.reasoning_summary_text.delta` is a `ReasoningDelta`,
  empty or blank included; the reasoning completes when the stream ends
  (`ReasoningComplete` with the joined text, blank too). Chat
  Completions: empty `content` and empty `reasoning_content` are dropped,
  whitespace-only `reasoning_content` is a `ReasoningDelta`.
- Probe on the rig (fake endpoint, `Reply::Events`), the client's events
  for an answer cut after "remov":
  - Responses (a) two `output_text` parts of one message, (b) two message
    items: `t t tc` (did not split).
  - Responses (c) an empty summary delta: `t r"" t rc"" tc`; blank
    summary deltas: `t r" " r"\n\n" t rc" \n\n" tc` (split: a reasoning
    block with no words, and the answer in two blocks).
  - Responses (d) empty text deltas: `t"" t t"" t tc` (did not split).
  - Chat Completions (a) two content chunks, (c) an empty reasoning chunk,
    (d) an empty content chunk: `t t tc` (did not split); (c) blank
    reasoning chunks: `t r" " r"\n" t rc" \n" tc` (split).
- Rule now (module doc of `ui::transcript`): one model step's text is one
  block unless a tool call, a notice or reasoning with non-blank text sits
  between; blank reasoning opens no block and closes none; an empty text
  delta changes nothing; `TextComplete` closes nothing (the next step's
  `TurnStarted` does). Text is joined as it arrives, with no separator,
  because the events cannot tell parts from items and the engine joins
  them as they are. A stored conversation (`restore.rs`): an assistant
  message's text blocks are joined as they are into one block (reasoning
  is not restored, so nothing visible parts them), blank text is no
  block. A helper's view takes the same code path, scoped to its header.
- Tests: `litellm::an_answer_cut_across_parts_and_blank_reasoning_is_one_block`
  (both styles, every case above, the event orders pinned, one block,
  rows drawn equal to the whole text's; a reasoning with words still
  parts the prose; failed before on the three blank-reasoning cases),
  `ui::transcript::tests::one_step_s_text_is_one_block_across_blank_reasoning_and_empty_deltas`,
  `only_something_visible_parts_the_prose`,
  `a_helper_s_text_is_one_block_across_blank_reasoning`,
  `ui::transcript::restore::tests::a_stored_answer_cut_into_parts_restores_as_one_block`.

## A helper's ending note folded to one line (owner, 2026-11-17)

- Seen in real use: a run the daemon started with an `assign` helper's
  ending note was drawn as `⏰ a helper ended` and the whole note (up to
  4000 characters of the answer and the framing sentences), right under
  the notice `helper [name · model] finished; <agent> was told`.
- The daemon's labels over runs it starts (`rkat/triggered`): `a helper
  ended` and `a helper went idle` (helper notes, now constants
  `HELPER_ENDED_LABEL` / `HELPER_IDLE_LABEL`), `scheduled: <name>`,
  `files changed` (a watch's batch: bounded, at most the tracked paths
  then "and N more", so it keeps its look), the approval's and the
  checkpoint's (one fixed sentence each: kept).
- Now: the two helper labels make a `Block::HelperNote`, folded to one
  line by `daemon::agents::endings::note_summary`, which reads the
  daemon's own words back (`note_text`'s; the two sit side by side and a
  test round-trips every `How`). The notice of the same ending is removed
  when the note's run is announced after it, or not drawn when it comes
  after the note (the note is then "paired", so a later notice of the same
  helper, another ending, is drawn). The three delivery cases: a run
  started, the folded line only; steered into a running turn, the notice
  only; held after an interrupt, the notice only ("is told with your next
  message"). A stored user message that is a whole note (no held-note
  separator after it) restores as the same folded line.
- Tests: `daemon::agents::endings::tests::every_note_reads_back_as_one_line`,
  `ui::tests::helpers::a_helper_s_ending_note_is_one_folded_line` (each
  form, both orders of notice and note, the click, the steered case,
  `/export`), `ui::transcript::restore::tests::a_stored_helper_ending_note_restores_folded`.
  New behaviour: these were not run against the old code.

## A full disk: the engine's degraded member and its repair (2026-11-17)

- Seen in real use: the disk holding the realm filled; a turn failed with
  the engine's text (`Internal error: failed to load head-canonical
  runtime authority … SQLite operation failed: disk I/O error;
  primary_code=10; extended_code=4874 …`), and after space was freed
  every message was refused (`mob/member_send failed (-32029): member …
  requires a runtime reload before it can accept work: durability reload
  required after lifecycle_commit: … database or disk is full`) until the
  daemon was restarted.
- Engine 0.9.15, read: `MobError::MemberReloadRequired` (JSON-RPC
  -32029, `ErrorCode::MemberReloadRequired`) is the member's runtime
  registration left durability-degraded: a durable commit (a boundary,
  lifecycle or settlement write) failed after the live shell moved, so
  the runtime refuses every ordinary input (the runtime's typed
  `RecoveryRepairBlocked`) until a reload. `MobHandle::reload_member_registration`
  (only on the handle: `MobMcpState::handle_for(mob)`, nothing on the
  state itself) is the non-destructive repair: it quiesces and discards
  the degraded registration, re-registers the executor for the same
  session (same session id and continuity generation) from durable
  truth, and re-arms readiness; it shares the member's admission lane
  (one at a time with delivery), is bounded by 45 s, and refuses typed
  (`MemberReloadRefused`) while the durable store is unreadable, leaving
  the member degraded rather than broken. The turn in flight when the
  write failed is not committed: reloading from durable truth loses it.
- No typed class reaches a client for "disk full": the runtime's
  `RuntimeStoreError::SqliteOperationFailed { primary_code, extended_code,
  path, … }` is flattened into the run's error text (`AgentErrorClass::Internal`
  or `Store`) and into `MemberReloadRequired`'s `reason` string. rkat-tui
  recognises it from the fields that typed error writes
  (`primary_code=13;` SQLITE_FULL, `primary_code=10;` SQLITE_IOERR) and
  SQLite's fixed words for those codes (`database or disk is full`,
  `disk I/O error`): `daemon::storage::is_storage_failure`.
- Now (`daemon::storage`): a send refused with `MemberReloadRequired` is
  reloaded once and sent once more. The client's prompt or steer: the
  proxy (`serve.rs`) holds the refused `mob/member_send` answer, reloads
  the agent and answers `AGENT_RELOADED` (or, when the reload fails, the
  plain words); the client opens the agent's stream again and only then
  sends the input once more (`client::runner::turn` `send_after_reload`).
  A first try resent the line from the proxy: the model was called and the
  run ended, but the client saw none of its events, because the agent's
  event stream ended with the old registration (sometimes with a
  `stream_end`, sometimes silently); only the client can order "reopen,
  then send". Every client of the agent is told (`rkat/reloaded`) and
  opens its stream again. Every daemon send (`agents::steer_member`: helpers' endings and
  `assign` results, `/approve` notes, checkpoints, watch batches, the
  plan-mode note, the compaction request) is resent by the daemon at
  once. An agent's clients get `RELOADED_LINE` or
  `reload_failed_line(realm)`; the engine's reason
  goes to the log and the audit log (`storage_reload`). A helper refused
  this way is reloaded the same way (the repair is per member and
  non-destructive for any member of a mob the daemon owns); its reload is
  logged and audited only, and a send that still fails goes on as any
  refused send to a helper does (the note passes up to the next parent).
  A run that failed this way is rewritten in the client to
  `failed_line(realm)`; the daemon logs and audits the engine's text
  (`storage_failure`). Free space: `nix::sys::statvfs` (nix is a direct
  dependency already, with `fs`), read at the daemon's start and every
  5 minutes; below 200 MB every agent's clients are warned once per
  crossing.
- Tests (the engine's own hook `force_session_durability_reload_required_for_test`,
  enabled by our `test-support` feature, on a fresh agent with no run
  behind it): `storage::the_next_message_reloads_the_agent_and_is_answered`
  (the model answers the message after the reload, one plain line, the
  next message needs nothing), `storage::a_failed_reload_is_said_plainly_and_the_next_message_retries`,
  `storage::a_daemon_note_reloads_the_agent_and_reaches_it`; none shows the
  engine's words. Applied right after a run (one test of all three cases
  on one agent), under load the hook fell inside that run's terminal
  write and the engine's own reload then failed ("durability-reload
  disposal failed … Recovery corruption: … ambiguous non-directed
  terminal"), 4 and 7 of 8 loaded rounds even after waiting for
  `wait_current_run_settled`: the run is no longer current before its
  terminal receipt is written. Whether a real write failure at that
  point leaves the same unrepairable state was not tested; if it does,
  the user gets the plain reload failure and a daemon restart is still
  the way out. Fresh agents: 0 of 8 loaded rounds failed. These are
  tests of new behaviour, not run against the old code,
  `daemon::storage::tests::*` (recognition, the plain lines, the
  low-space crossing). Not run on the rig: a real `SQLITE_FULL` (the rig
  cannot fill a disk), and the client's rewrite of a failed run's text
  (unit-tested recognition only).

## `chrono` and the unmaintained notices of 2026-11-17

- `cargo deny` reports RUSTSEC-2026-0543 (`chrono` unmaintained),
  RUSTSEC-2026-0555 (`chrono-tz`) and RUSTSEC-2026-0542 (`humantime`):
  unmaintained notices, no vulnerability, no fixed version. All three
  come in through the engine (`deny.toml` names the crates); they are
  ignored there, dated, until a Meerkat release moves off them.
- rkat-tui also uses `chrono` directly, only for UTC timestamps as
  RFC 3339 text and their parsing: the endpoint file's start time
  (`daemon/endpoint.rs`), the realm manifest's time
  (`bootstrap/realm_home.rs`), the audit log's line time
  (`daemon/audit.rs`), the checklist's task times (`ui/checklist.rs`),
  `--list`'s ages (`client/list.rs`) and the schedules' occurrence times,
  which are the engine's `chrono` types (`daemon/schedules.rs`).
  Dropping our own use would not take `chrono` out of the graph while
  the engine depends on it. The replacement, when the engine moves:
  `jiff` (`Timestamp` formats and parses RFC 3339) or `time` with its
  `formatting`/`parsing` features, whichever the engine takes, so the
  graph keeps one date crate; the schedules' times follow the engine's
  type.
