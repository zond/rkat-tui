# Test protocol

How to verify a change to `rkat-tui` before it is committed. CI
(`.github/workflows/ci.yml`) runs exactly the gate below on Rust 1.97.0, so a
green gate locally is a green push.

## The gate

Run from the repository root, in this order, and check every exit code:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --lib --bins -- -D warnings
cargo nextest run --all-features --no-fail-fast
RUSTDOCFLAGS="-D warnings -A rustdoc::private_intra_doc_links" cargo doc --no-deps --all-features --document-private-items
```

A failure anywhere means the change is not done. Never commit on red, and
never "fix" a red step by loosening a lint or deleting a test. `cargo fmt
--all` (without `--check`) fixes formatting; the others are fixed by
changing code.

The last step catches broken intra-doc links. The rustdoc is written for
maintainers and links private items freely, so it documents them
(`--document-private-items`); rustdoc allows `private_intra_doc_links` in
that mode by default, and `-D warnings` would deny it again, hence the
`-A`. A module whose own docs link its submodules must not also carry an
outer `///` doc at its declaration: rustdoc then resolves the module's
links from the parent (see `daemon` and `client` in `src/lib.rs`).

Warm, the whole gate takes a few minutes. The first build after a toolchain
or dependency change takes well over ten. Plain `cargo` is correct here: this
repository is not the Meerkat workspace, so none of its wrappers or lane
variables apply. `.cargo/config.toml` already sets the test-thread stack and
the SQLite flags the engine needs; do not override `RUST_MIN_STACK` or
`LIBSQLITE3_FLAGS`.

## Dependency checks (CI only)

CI's `deny` job runs `cargo deny check` over `deny.toml`: RustSec
advisories (vulnerabilities, unmaintained and yanked crates), the licence
allow-list and the sources (crates.io only). It is not a step of the gate
above, which stays five steps; run it locally with `cargo deny check`
(cargo-deny 0.18 or later, which fetches the advisory database) after a
dependency change. An advisory with no fixed version this tree can take
goes into `deny.toml`'s `ignore` list with the date and what lifts it,
never silently; one with a fix in semver range is fixed with `cargo update
-p <crate>`.

## What the mirror refuses (CI only)

The repository is mirrored into a host that refuses three things, and
CI's `secrets` job checks each.

**Large files and shell histories.** A tracked file over 1 MB, or one
named like a shell history (`*_history`), is refused. The job fails on a
tracked file over 700 kB or with such a name. `docs/evidence.md` stays
small by moving its oldest entries to a new `docs/evidence/part-<n>.md`
(listed under its "Earlier entries"; a reference `docs/evidence.md,
"<title>"` names an entry by title in whichever of these files holds it).
The stored-state copy of the realm's `tui_history` is kept as
`tests/fixtures/state-0.1.0/realm/tui-input-history`, and
`src/state_fixtures.rs` copies it back to its real name.

**Secrets.** The job runs gitleaks (the version pinned in
`.github/workflows/ci.yml`, default rules) over the tree (`gitleaks dir
.`) and over every commit since the job was added (`gitleaks git .
--log-opts="<that commit>..HEAD"`). The repository is mirrored into a host
whose scanner refuses a commit that adds a value looking like a
credential, so test data must not hold one, real or fake: write a secret
in a test, a fixture or a corpus case as plainly fake text of low
randomness (`sk-EXAMPLE-NOT-A-REAL-SECRET`, all zeros), never a
random-looking string. Removing the value in a later commit does not help,
because the commit that added it is still refused.

## While iterating

Scope the run to what changed, then run the full gate once at the end:

```bash
cargo nextest run --all-features --lib                 # unit tests only
cargo nextest run --all-features --test it               # every integration test
cargo nextest run --all-features --test it -E 'test(/^client_turns::/)'  # one file of tests/it/
cargo nextest run --all-features -E 'test(resume)'     # tests whose name contains "resume"
cargo nextest run --all-features --no-fail-fast        # see every failure at once
```

### At hosted speed

A hosted runner (4 vCPUs) takes 2.0 to 2.3 s for a scripted model step
that takes about 0.7 s here, and a race that needs a slow step shows only
there. To see such races locally, build at full speed first, then run the
tests in a transient scope of the `rkatbuild` slice capped at 80% of one
CPU, with four test threads and `lim`'s build variables (others rebuild):

```bash
.handover/lim cargo nextest run --all-features --no-run
CARGO_BUILD_JOBS=4 CARGO_INCREMENTAL=1 \
CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only \
NEXTEST_TEST_THREADS=4 \
systemd-run --user --scope --quiet --slice=rkatbuild.slice --collect -p CPUQuota=80% \
  nice -n 15 cargo nextest run --all-features --no-fail-fast
```

Calibrated on `checkpoints::the_cap_stops_a_streak_and_a_user_message_starts_it_again`
(about 26 s alone at full speed): among three other tests of its module it
took 46 s at `CPUQuota=150%` and 95 s at 80%, at least as slow as the
hosted runner's 2.3 s a step. The quota is the scope's own, the slice is
left as it is. The whole suite takes about 51 minutes so. On 2026-12-10
its first run failed 21 tests at once (the entries of that date below),
where the hosted runner had been finding one race a run.

It is harsher than the hosted runner where four tests resolve many tool
calls at once: the engine resolves each call of a reply before it
announces any (about 0.45 s a call here, `docs/evidence.md`, "A step's
cost on Meerkat 0.9.21"), and under this quota that took about 4.5 s a
call, against about 1.5 s on the hosted runner. Two tests whose one
reply holds six or eight `assign` calls therefore fail here with no event
for 30 s, and only here:
`helper_rows::the_client_s_live_helper_rows_are_the_mob_s_seated_helpers_after_every_ending`
(six calls, 27 s of resolution before the first spawn) and
`helper_names::a_name_in_use_or_an_agent_s_is_refused_for_every_kind`
(eight calls, 35 s). At hosted speed those are about 9 and 12 s, and both
passed on every hosted run (and pass with their modules at
`CPUQuota=150%`); they are left as they are.

Clippy must be run with `--all-targets --all-features`; a narrower
invocation misses the test targets and the `test-support` code.

The second clippy lane builds the library and the binaries without
`test-support` (the crate's only feature). Under `test-support` every
internal module is public (the paired `pub mod` / `pub(crate) mod`
declarations in `src/lib.rs`), so an item nothing calls is never reported
there; in this lane the modules are crate-private and an unused item or
re-export is dead code, which `-D warnings` refuses. An item only tests use
(a test seam such as `Daemon::start`, a getter a test asserts on, a
wrapper with a fixed clock) is declared under
`#[cfg(any(test, feature = "test-support"))]`; an item nothing uses is
removed.

## Where tests live

| Kind | Where | Notes |
|---|---|---|
| Unit | `#[cfg(test)]` modules next to the code in `src/` | Pure logic: lexer, rules, keymap, input editing, completion, approval routing |
| Integration | `tests/it/*.rs`, one test binary `it` (`tests/it/main.rs` declares each file as a module, with `common`, `rig` and `fake` shared once) | Drive the internal modules through the `test-support` feature (the crate's dev-dependency on itself turns it on) |
| Headless harness | `tests/it/client_turns.rs`, `tests/it/compact.rs`, `tests/it/mobs.rs`, `tests/it/attach*.rs`, … | The one rig: the real `rkat-tui-mob` daemon started in the test process with only the LLM scripted, and attach clients driven through the UI's `Effect`/`Msg` channels. `tests/it/common/rig.rs` has `Setup`, `Attached`, `Running`, `Client`, `AllowAll`, the shared `ScriptedClassifier` and `stored_session`; `tests/it/common/mod.rs` has the scripted LLM (`ScriptedLlmClient`, `Step`), `Workspace` and the command lines (`args_for`, `args_with`). No keys, no network |
| Crash | `tests/it/crash.rs` | A daemon killed with SIGKILL, its model still scripted: the test reruns its own binary as a child (as `cross_workspace` does for its second workspace), the child runs the rig's daemon on the parent's workspace and writes a marker, the parent kills it and starts its own daemon there. The endpoint file left behind proves no stop ran |
| Daemon wire | `tests/it/daemon.rs` | The raw JSON-RPC wire below the attach client (handshake, the proxy's method allow-list, endpoint files) |
| Rendering | `tests/it/render.rs` | Draws the UI into a ratatui `TestBackend` and asserts on rows; there are no snapshot files to update |
| Confinement | `tests/it/confinement.rs` (and the confined rows of `tests/it/daemon.rs`) | Probes the host sandbox; prints `SKIPPED: <reason>` and passes where the backend is unavailable (nested namespaces, Ubuntu's user-namespace restriction), unless `RKAT_TUI_REQUIRE_SANDBOX=1`, which turns the skip into a failure |
| Permission corpus | `src/approval/corpus/*.toml` (labelled must-allow, must-block and scope-pair cases; a third `held_out`), embedded in the binary and read by `src/approval/corpus.rs`; `tests/it/corpus.rs`, `tests/it/classifier_check.rs` | `every_case_passes_the_deterministic_tiers_as_labelled` runs every case through the deterministic tiers with no model (in the gate); `tests/it/classifier_check.rs` runs `/auto check` (`rkat/classifier_check`) against a scripted classifier (in the gate); `live_corpus` (ignored) runs the cases through a real classifier model with the same evaluation (`corpus::evaluate`) and prints the table. A user measures their own model with `/auto check` or `rk --classifier-check`, through the daemon's configured classifier |
| Live | `tests/it/e2e_classifier.rs`, `tests/it/corpus.rs` `live_corpus`, `--lib e2e_list_models` | `#[ignore]`; need provider keys. Not part of the gate |

The live lanes skip a provider whose key is not in the environment:

```bash
ANTHROPIC_API_KEY=… OPENAI_API_KEY=… GEMINI_API_KEY=… cargo test --all-features --test it e2e_classifier:: -- --ignored
ANTHROPIC_API_KEY=… OPENAI_API_KEY=… GEMINI_API_KEY=… cargo test --lib e2e_list_models -- --ignored
```

The permission corpus's live run costs one classifier review per case
(stage 1, and stage 2 when stage 1 flags it; stage 2 without its file
tools). Run it before a policy or classifier-model change, and when a
policy wording changes rerun only the cases that came out wrong
(`RKAT_CORPUS_CASES`); the module docs of `tests/it/corpus.rs` list the
variables (model, provider, sets, a case cap):

```bash
ANTHROPIC_API_KEY=… RKAT_CORPUS_MODEL=claude-haiku-5-5 cargo nextest run --all-features \
  --test it --run-ignored only -E 'test(corpus::live_corpus)' --no-capture
```

Every behaviour change ships with a test in the matching place. A UI change
gets a `tests/it/render.rs` row assertion or an `App::update` unit test; a
client or daemon change gets a test on the daemon rig (`ScriptedLlmClient`
for the model); an approval change gets a routing test in `src/approval/`
plus, if it touches the service gate, a case in
`tests/it/approval_service.rs`. A key binding change updates `KEYS_HELP` in
`src/ui/commands.rs`, which is hand-kept: the unit test
`keys_help_names_every_keymap_action_and_nothing_else` fails until the
key reference and the keymap agree.

## The tests leave the user's state directory alone

The daemon's endpoint files live in the user's state directory
(`$XDG_STATE_HOME/rkat-tui/<key>/`). No test writes there: the rig's
daemons write theirs beside the test's workspace (`endpoint_file_for`),
and the one test that needs the default place, because the temp dir is
granted to its confined shell
(`the_agent_shell_runs_confined`), puts it under a state directory
of its own in Cargo's target dir (`DaemonOptions::with_state_home`), which
no grant covers. A daemon's stop removes its endpoint file and the empty
directory it was in. CI points `XDG_STATE_HOME` at an empty directory for
the test job and fails it if anything is left there; a new test that
starts a daemon on the default place fails that step.

The same holds for the user's config directory, which holds every
workspace's realm (`~/.rkat/tui/workspaces/<id>/`): every scope a test
resolves names `--config-dir` (or `--user-config-root`) of the test's
own. The rig puts it beside the workspace, never in it
(`common::config_dir_for`; a realm the confined shell could reach refuses
the start), and the tests whose shell is granted the temp dir put it under
Cargo's target dir with their endpoint file (`allow_shell_detected`).

## The sandbox rows in CI

CI runs the confinement rows for real: its test job lifts the runner's
AppArmor restriction of unprivileged user namespaces
(`kernel.apparmor_restrict_unprivileged_userns=0`), gives the home an
`.ssh` directory to hide, and sets `RKAT_TUI_REQUIRE_SANDBOX=1`, so a row
that would print `SKIPPED:` (no backend, no `rustc`, no Cargo registry, no
`~/.ssh`) fails instead (`common::sandbox_skipped`). A row that really
ran takes seconds; one that skipped takes a fraction of one. Locally,
without the variable, the rows keep skipping where the host cannot
confine; set it to prove that they ran:

```bash
RKAT_TUI_REQUIRE_SANDBOX=1 cargo nextest run --all-features --test it -E 'test(/^confinement::/) | test(/^daemon::/)'
```

## How a scripted model chooses its step

The rig's `ScriptedLlmClient` serves every agent, helper and fork of a
test from one script, and a request's messages are whatever the engine
had when the call was made: a daemon note (a helper's ending or going
idle, a joined or left note, an approval, a watch's batch), a peer's
message or the user's next words can land in the same request as a tool
result or a prompt, before it or after it. So a `Step::Dynamic` chooses
from what the request answers, never from its last message alone:

- A tool result: `common::answers(messages, Some(id))` (a result of `id`
  after the last assistant message, whatever came beside it), not
  `messages.last()`. `common::after` is that now too.
- The user's words or a note: `common::run_inputs(messages)` (every user
  text after the last assistant message, joined) `.contains(..)`, not
  `user_texts(..).last()`. A peer's message is a `SystemNotice`, not a
  user text: look for it in the messages after the last assistant message
  (or the whole history, when any earlier sight of it will do).
- Which agent asks: decide from the request itself (`is_helper(messages,
  marker)` on the task, a prompt only one agent got), never by a request
  count (`llm.requests().len()`, a shared counter) or a fixed queue of
  steps when more than one agent draws from the script. A queue of plain
  steps is fine for one agent alone.
- A step that holds a gate (`Step::Gated`) must be chosen once: choose it
  from the one request that answers its trigger, or a second choice waits
  for a permit nobody gives.
- A run a note or a peer's message started later must not replay an
  earlier step: act on a command only in the request that brings it.

`common::script::Script` writes such a step as rules over those same
readings, first match first: `.helper(marker, ..)`, `.mentions(text, ..)`,
`.input(text, ..)`, `.after(id, ..)`, `.after_any(..)`,
`.told_finished(..)`, `.when(test, ..)` and the fallback `.otherwise(..)`;
a rule answers with a `Step`, another `Script` (a helper's own) or
`make(|messages| ..)`, and `hold(&gate, step)` is a `Step::Gated`. A
plain sequence is `.call(id, name, args).text("done")`: each step after
the first answers the result of the call before it. `.client(n)` is the
`ScriptedLlmClient` of `n` such steps. Scripts that count or read the
whole history stay hand-written closures.

The class was found in a4782da and f001e94; review 7 converted the rest
(the tests in `agents`, `connect`, `forks`, `mob_destroy`, `upgrades`,
`daemon`, `assign`, `resumed_runs` and `cross_workspace` that chose by
the last message or a shared queue).

## Known flaky tests

These tests were flaky on CI and have been hardened. If one fails again, the
output now says why; report it rather than retrying silently:

- `shell_jobs::a_cancel_ends_the_job_and_its_processes` (hosted CI on
  6a274d0: timed out after 30 s at the wait for the job's outcome, after
  the "CANCEL" turn ended). The test's: the cancelled job's end starts a
  run of its own once the cancel's run ends, and the test assumed this
  client closes the cancel's turn first, then waited for the outcome with
  `wait_for`, which reads only messages still to come. A probe (48 runs
  under `--stress-count`, 16 at a time) saw the other order once: the
  job's run started before the client closed the turn, joined it
  (`RunStart::Later`: its `RemoteTurn` with the job's outcome inside the
  turn, before its `TurnFinished`, which then read "heard"), so
  `turn_finished` had taken the outcome into `seen`. No product fault: the
  agent was not idle in between. The test now looks for the outcome with
  `saw` (seen or arriving), takes either end of the turn ("asked", or
  "heard" when the job's run joined it) and reads the cancel's answer from
  the request after the cancel, whichever came last. The other tests of
  the file wait for an outcome only of a job the test lets end after the
  turn (`go` written once `turn_finished` returned), so no outcome can
  come inside it. No timeout was raised.

- `deferral::a_search_reveals_its_matches_and_the_schedule_fires`: failed
  on hosted CI (commit 1d83bef, the user's turn ended "checked", not
  "scheduled"), and under the hosted-speed run below with
  `schedules::a_schedule_the_agent_creates_fires_its_turn` (the same),
  `schedules::a_schedule_the_agent_deletes_itself_loses_its_usage_record`
  ("ticked") and `schedules::a_fired_schedule_is_unattended_while_nobody_is_attached`
  (its fetch-a fired before the client had left). The test's: each agent
  created a one-shot schedule due 2 s after its model call and assumed the
  turn around the call would be over first, but one model step after the
  call takes about that long on a slow host. A probe showed the fired run
  (`RemoteTurn "check the build"`, `Triggered`) inside the user's turn,
  before its `TurnFinished`: the agent was not idle in between, so the
  client's turn took both runs, as `client::runs` means it to. No product
  fault. The agents now create their schedules due an hour off, and the
  test brings one due a second from now through the engine's own update
  once the agent is where the firing must find it (`Running::bring_due`,
  `daemon::schedules::Schedules::bring_due`, test-support only): its turn
  over, or its client gone (the daemon's client count at 0).
  `a_retiring_agent_s_schedules_are_deleted_and_never_fire` (due 8 s after
  the call, retired before) now counts its 8 s from after the turn, so
  only the daemon's own work (a status, a list, the retire) and no model
  step comes before the delete, and
  `classifier_transcript::a_prompt_an_agent_s_schedule_marks_as_the_user_s_is_never_the_user_s`,
  whose due time was set when the script was written, before the daemon
  started, brings its schedule due after the user's run. No timeout was
  raised.
- `tool_costs::an_agent_s_request_carries_every_tool_definition`,
  `every_requested_tool_schema_has_a_type_everywhere`,
  `a_helper_that_may_nest_carries_the_mob_tools_inline` and
  `pushes::an_assigned_helper_is_followed_from_its_first_event_without_listing_mobs`
  (hosted-speed run, 2026-12-10: the turn ended "noted", not "ok"). The
  tests': the `assign` helper answered at once and could finish before
  the agent's model call after the `assign` result; its ending note then
  joined the agent's turn, whose last request the script answered
  "noted" (the litellm race above, in other tests). The helper's answer
  is now held until the agent's turn ended "ok" (`Step::Gated`). No
  timeout was raised.
- `typed_steers::a_message_taken_before_the_wait_gets_no_note`
  (hosted-speed run: the waited note followed "QUICK"). The test's: it
  assumed the request after a 0.3 s call takes the message within the
  test's 1 s wait; on the slow host the message was still queued at 1 s,
  and the note went behind it as the product means it to. The note's
  decision now waits for a test's hold too (`daemon::waited::Wait::hold`,
  test-support only, `rig::Setup::waited_hold`), released once the
  request after the call took the message. No timeout was raised.
- The runs of many steps under one 30 s bound (hosted-speed run:
  `assign::member_status_reads_a_fork_not_a_fresh_helper_and_force_cancel_is_not_offered`,
  `assign::the_helper_past_the_limit_is_refused_until_one_is_retired_or_finishes`,
  five tests of `connect`, `crash::a_team_the_agent_built_outlives_a_sigkill_of_its_daemon`
  and two of `helper_names`, each "timed out after 30s waiting for the
  run of … to end"; `councils::a_two_member_council_completes_with_its_participants_as_helpers`
  at its turn's end). The tests': `Running::prompt` gave a whole run one
  bound, and these runs have up to ten model calls with spawns between
  them. `prompt` now bounds each step as `prompt_in_steps` does (every
  model call and tool call of the run starts the 30 s again, no cap on
  their number), and the council's turn is waited for with
  `turn_finished_in_steps`. No timeout was raised.

- `the_repair_waits_for_the_agent_s_helpers`
  (`tests/it/compaction_repair.rs`): failed on hosted CI (commit 12c8dfc,
  "timed out after 30s waiting for the run of "again" to end, after 0
  steps"), a real loss in the product. The compaction repair seated the
  agent again just as "again" reached the engine: queued after the
  repair's idle decision, it was cancelled by the engine's retire, with
  no run and no error. Every input of ours now passes a per-agent gate
  that a reseat shuts for its decision and its retire and spawn
  (`daemon::seat_gate`), and the decision also reads the runtime's
  queued inputs; the loss is reproduced with a hold of the reseat
  (`a_message_sent_during_the_repair_runs_after_the_seat`, failed before
  the fix). The test itself waited on a stream of the incarnation the
  reseat replaced while the repair could come at the idleness before
  "again": it now asserts what is guaranteed (repaired at the first
  idleness with no helper seated, "again" answered in the same
  conversation). No timeout was raised (`docs/evidence.md`, "A message
  typed while the daemon seated the agent again").
- `a_helper_inherits_the_alias_through_the_owner_s_endpoint`
  (`tests/it/litellm.rs`): failed on hosted CI (commit 7011f6a, the first
  turn's answer was "done", not "waiting"). The test assumed the agent's
  model call after its `assign` call is answered before the helper's; on
  the slow runner the helper answered first and its ending note was
  steered into the agent's open run, which answered it in the same turn.
  Both orders are now scripted with a gated reply of the fake endpoint
  (`Reply::Gated`): the helper's answer held until the agent's turn ended
  ("waiting", then a run for the note), or the agent's call after the tool
  result held until the note is in its runtime (`SeatGate::held`: the
  run's input and the note), the turn then ending "done". In both the
  note reaches the agent once and the endpoint sees four model calls (three
  allowed when the note is folded into the call after the tool result).
  No timeout was raised; `an_assigned_helper_naming_its_model_runs_on_the_alias`
  shares the script but asserts no order.
- `a_member_of_a_profile_naming_another_provider_runs_on_the_alias`
  (`tests/it/litellm.rs`): failed on hosted CI (commit 947d5d6, the turn's
  answer was "ok", the fake endpoint's answer once its queue is used up,
  not "done"). The queue of four replies had no answer for the daemon's
  "helper `w1` went idle" note to the agent: a probe with gated replies
  showed five model calls in both orders (create, spawn, the member's,
  the agent's after the spawn, the agent's reading the note), and when
  the member went idle while the agent's call after the spawn was open
  the note's call ended the same turn. No product fault: the member is
  the agent's helper and the note is meant. The test now runs both orders
  on the same gated script as the test above (`ordered`, with the
  agent's tool calls in order): "waiting" then a run for the note, or the
  turn ending "done"; five model calls, four when the note is folded into
  the call after the spawn. No timeout was raised.

- `a_helper_below_a_raised_depth_limit_starts_one_more`
  (`tests/it/mobs.rs`): failed on hosted CI (commit 5aaf6c9, "the wait at
  tests/it/mobs.rs:579"), a real race in the product. The nested `assign`
  helper `inner` finished while its parent helper `scout` was being
  retired; the note with its answer was sent to `scout` ("a helper was not
  told of its own helper's ending … mob member not found: scout") and
  nobody else was told. A note to a helper is now sent only while no
  helper's going idle is being decided, and one whose helper ended (or
  refused it) goes further up (`HelperEndings::while_unsettled`,
  `Agents::tell`). Both orders are pinned with decision and retire hooks:
  `a_nested_helper_s_note_that_lands_before_its_parent_is_decided_goes_to_the_parent`
  and `a_nested_helper_s_note_after_its_parent_was_decided_goes_up_to_the_agent`.
  No timeout was raised. It failed again on hosted CI (commit 9822a88, the
  same wait), caused by that commit: a helper retired takes its own
  helpers with it, and a single-use `scout` whose run ended counted as
  done when `inner` showed no running activity, which is also the case
  for a helper spawned whose run start was not seen yet, or whose run's
  end was still being decided; `inner` was retired with `scout` and its
  note never told. The check is now the endings' own state
  (`HelperEndings::at_work`), and the second test is now
  `a_nested_helper_s_note_after_its_parent_was_decided_reaches_the_parent`.
- `a_peer_woken_agent_with_no_client_is_denied_what_needs_review`
  (`tests/it/agents.rs`): timed out once in a full local gate (2026-11-18)
  and passed 3 of 3 alone; 20 rounds on two cores beside two busy loops
  did not reproduce it. Cause by reading: the scripted model's steps were
  one fixed queue shared by both agents, and A's `send_message` wakes B,
  whose first model call starts as A's last one does; when B's call came
  first, B took A's "told b" and A took B's `curl`, and the test's waits on
  call counts never came. Each agent's step is now chosen from its own
  requests, and the waits count B's calls. No timeout was raised.
- `the_client_s_live_helper_rows_are_the_mob_s_seated_helpers_after_every_ending`
  (`tests/it/helper_rows.rs`): timed out once in five loaded rounds of the
  helper modules on two cores (2026-11-18, the wait for `["k2"]` after
  `PHASE-RETIRE-PARENT`: `p1` and `c1` still seated); 20 rounds of it
  alone on two cores beside two busy loops did not reproduce it. Cause
  from the daemon's log: the agent never called `retire_helper` (no
  decision line for it, no retirement stage of `p1` or `c1`; the `r2`
  retirement the log tail shows had settled before `p1` was spawned), and
  only two runs of the agent followed `p1`'s two "went idle" notes where
  the user's input would have made three: the user's input and a note
  went into one request, the note after it, and the script chose its step
  from the last user message only, so it answered "noted". The agent's
  step is now chosen from all inputs after its last answer
  (`common::run_inputs`), in this file's other test too. The next full
  gate failed `contacts::contacts_lists_exactly_the_sendable_peers_by_what_each_is`
  the same way (the wait at `tests/it/contacts.rs:216`: no `assign` of
  `fk` in the log after `kf`'s "went idle" note shared a request with
  `PHASE-FORK`); its script now reads `common::run_inputs` too, and so
  does `compact_prepare::after_its_own_compaction_the_agent_is_told_the_helpers_it_holds_now`,
  which failed the gate after that ("no result for c1": `COMPACT-NOW`
  shared a request with a kept helper's note). A new
  script that picks a phase from the user's words while helpers can send
  notes should do the same. No timeout was raised. The retire paths were hardened beside it (a refused retire is
  answered and owed, the work outlives the call:
  `helper_endings::a_refused_retire_is_answered_so_and_an_interrupted_one_still_finishes`).
- `two_members_of_a_created_mob_connected_talk_both_ways_in_plan_mode_too`
  (`tests/it/connect.rs`): timed out once in a full local gate
  (2026-11-18) at its final `daemon.stop()`: the stop began while `w1`
  and `w2` still ran (the last relayed message being read), the team
  mob did not shut down in the daemon's 10 s, and the members' runs went
  on during the teardown. The same stall class as the fork tests above
  (an engine stop meeting member runs); the test now waits until the
  last message was read and both members are idle (their runs' ends, a
  positive event) before it stops. No timeout was raised.
- `parallel_escalations_share_one_timeout_including_the_queue`
  (`src/approval/engine.rs`): the paused tokio clock auto-advances while a task
  waits on `spawn_blocking`, so budget checks must happen after every await.
- `workspace_state_survives_a_rename` (`tests/it/client_turns.rs`; since the
  realm moved out of the workspace, its successors
  `a_moved_workspace_starts_anew_and_is_offered_its_old_state` and the
  re-home tests share its `move_workspace`): copies and
  removes the workspace right after quit and names any file that vanished
  mid-copy (`copy …: No such file`) or was left behind (`left behind: …`).
  The realm's databases are no longer in the copied tree.
  Its hosted failure after the daemon migration was a real shutdown race:
  the daemon's stop returned while engine store connections were still
  open (the schedule store's worker closes its connection at a 250 ms idle
  bound after the last handle is gone), and that close removed
  `sessions.sqlite3-wal` and `-shm` from under the copy. The daemon's
  shutdown now joins its own tasks and waits until the process holds no
  database file of the realm open (`daemon::settle_stores`), so the tree is
  quiet when quit returns. A failure now means a database stayed open past
  that wait (the daemon logs "may still be open at exit").
- `a_watched_change_reaches_the_agent_in_its_turn` (`tests/it/watches.rs`):
  failed once on the two-core runner (run 43388269247, "the agent's own
  write was not reported"). The daemon learned of the agent's own
  `write_file` only from its diff, which a separate task forwarded after
  the rename, and judged it against the batch's flush time with a 2 s
  window. A batch flushed before that task ran (the 250 ms debounce), or
  flushed late on a starved runtime, reported the agent's own write. The
  file tools now mark the path before they write (`with_write_mark`, pinned
  by `the_write_mark_comes_before_the_file_changes`) and a change is judged
  by when it was seen (`an_own_write_flushed_late_is_still_the_agent_s`).
  No bound was raised.
- `a_timed_out_delegate_leaves_no_helper_seated` (`tests/it/helpers.rs`;
  gone with `delegate` on 2026-11-16, as are the `delegate` names below:
  the resumed-run tests are `a_run_stopped_with_a_helper_resumes_…` and
  `a_client_attaching_inside_a_resumed_run_…` now, their agent held in a
  model call beside an `assign` helper): its script assumed the helper's model call came second; when the helper
  was not seated within the 3 s timeout, the agent's next call took the
  helper's hang and the turn never ended. The script is now keyed on the
  messages, and the test no longer waits for the helper to show.
- `the_settings_picker_shows_and_changes_a_setting` (`tests/it/settings.rs`):
  the call's confirmation and the daemon's `[ui]` push arrive in either
  order, and `wait_for` (new messages only) consumed the one awaited next.
  Waits whose order is not fixed use `saw` (seen before or arriving).
- `stopping_the_helper_of_a_resumed_run_tells_the_agent_in_that_run`
  (`tests/it/resumed_runs.rs`): failed twice on the slow hosted runner
  (`within` of the second daemon's start ran out). Cause in the product: the
  start awaited each agent's tool-catalog read, which the engine holds
  behind a running turn for up to 30 s, and on a slow host the restore had
  already resumed the agent's run inside its `delegate`. The read no longer
  holds the start (`the_start_does_not_wait_behind_a_resumed_run_s_turn`
  orders it so, and fails with the old await). Its `saw` also skips the
  left helper's own "ended when the daemon stopped". No bound was raised.
- `a_run_stopped_inside_a_delegate_resumes_and_esc_stops_it_at_once`
  (`tests/it/resumed_runs.rs`): failed locally under load (two cores,
  busy loops of the test's priority) by the previous change's account: the
  client attached after the engine resumed the run, so it saw no
  `run_resumed`, knew no run id, and its Esc fell back to the force-cancel.
  Cause in the product: a client learned a run's id only from the run's
  live start. The daemon now pushes the open run as a client attaches
  (`rkat/running`); `resumed()` waits for the engine's open run and the
  client's joined turn, never for `run_resumed`, and
  `a_client_attaching_inside_a_resumed_delegate_stops_the_run_by_its_id`
  orders the attach after the resumption every time. After that change it
  still failed once in 18 loaded runs at a 30 s `until` bound whose line
  the panic did not name. With the waits labelled, the module failed in
  about a third of its loaded rounds, all of one cause in the product: the
  daemon's stop shut the helper's mob down before the agents', which ended
  the agent's open `delegate` with an error its run read and went on from
  during the shutdown, so the next start had no run to resume or resumed
  past the call. The stop now shuts the agents' mob first and retires the
  open calls' helpers, which the resumed `delegate` would otherwise meet
  as `mob member already exists` (`docs/evidence.md`, "A spawn right after
  its mob's create; a stop inside a `delegate`"). 20 of 20 loaded rounds
  passed after; the tests fail at once with the call's result if the run
  goes on past it again.
- `a_helper_of_the_stored_main_profile_runs_on_the_agent_s_model`
  (`tests/it/helper_models.rs`): failed on the hosted runner, and every
  time locally under the same load. `spawn_member` does not hold the
  agent's turn (a `delegate` does), so the turn's `TurnFinished` can come
  before the helper view's status; the `saw` for the view then read it into
  the seen messages and the next `turn_finished()`, which waits for new
  messages only, never got one. The test waits for both with `saw`. Found
  with it: after `/model` the view showed the helper on the attach-time
  model first (`a_model_switch_moves_the_helpers_shown_model`).
- `a_helpers_owner_survives_a_restart_until_it_retires` and
  `a_followed_helper_stays_live_until_its_member_retired_arrives`
  (`tests/it/mobs.rs`): the test creates the mob `team` on the engine and
  spawns into it at once, but the daemon reads a new mob's profiles only
  when the set of mobs changes (`mobs::profiles`, on its own task), so the
  spawn could be refused "not known to rkat-tui yet ... call the spawn
  again" (failed once in 8 loaded rounds). Cause in the product: a lookup
  now reads the definitions itself when the mob set moved since the
  follower's read (`docs/evidence.md`, "A spawn right after its mob's
  create"), so the tests spawn once again, with no retry;
  `a_member_spawned_right_after_its_mob_s_create_is_seated_on_the_chosen_model`
  runs with no follower at all and failed with the old lookup.
- `a_fork_runs_on_its_parent_s_current_model` (`tests/it/helper_models.rs`):
  failed once in a full local gate run at a 30 s bound, then taken for the
  poll for the fork child's model call. With the waits labelled it failed
  once in 20 loaded rounds of its module (and 0 of 20 alone): the poll
  passed, and the wait that ran out was the daemon's stop at the end
  (`rig.rs` `Running::stop`, now naming the test's line). The log: the
  agents' mob, holding the agent and its fork child, did not shut down in
  the daemon's 10 s (`mob did not shut down in time`), after the engine's
  "runtime-loop exit teardown did not complete ... Unregister teardown is
  still in progress" for the agent's session, and the runtime's own
  shutdown waited 10 s more for a registration. Cause, found later: an
  engine race. The child's result reaches the agent as a run of its own
  (the engine's continuation delivery wakes the agent, `WakeMember`), and a
  daemon stop that begins while that delivery is in flight stalls the
  agent's unregister (`docs/evidence.md`, "A stop while a fork's result is
  delivered"; 11 of 12 stops at the reproduced offset). The test now waits
  for that run to end before it quits (a positive event, no bound raised);
  20 of 20 loaded rounds passed after.
- `a_mob_restored_by_a_later_daemon_is_destroyed_with_its_database`
  (`tests/it/mob_destroy.rs`): failed on the hosted runner (8d27a0f and
  the next commit) and 3 of 20, then 2 of 15, loaded local rounds; the
  agent's `mob_destroy` answered `mob_destroy_incomplete`, "5 owner
  handle(s) still observe this mob database". Cause, ours and specific to
  two daemons in one process: the first daemon's idle question
  (`daemon::activity`, `Activity::check`) went on asking about the
  agent's conversation after the shutdown unregistered it (an unreadable
  input list counts as held) for its whole 10 s bound, and so kept the
  first daemon's runtime and mob host alive, with the mob's handle (its
  five stores) in the host's managed set. The second daemon in the same
  process attached to the same database observer, and its destroy's
  1 s of drain retries saw those five. A probe that polled the observer's
  owner count and the first daemon's mob host from the test bracketed it:
  the five stayed exactly as long as the host did, and both went in the
  same 5 ms as the question's end, 10.0 to 10.6 s after the team mob shut
  down (in every round that leaked; none in the rounds that did not). A
  separate daemon process never sees it. Fixed: the daemon stops the
  questions first thing in its stop (`Activity::stop`); the test asserts
  that the first daemon's mob host is gone once it stopped. Loaded rounds
  of the module: 5 of 20 failed before, 0 of 20 after. `docs/evidence.md`, "A restored mob's destroy
  refused for a few seconds".
- `a_restored_fork_is_wired_and_a_retired_one_is_not` (`tests/it/forks.rs`):
  failed on a hosted runner (commit 4fec2f6) waiting for the fork's edge
  in the first daemon. A real race: the follower wired the fork as soon as
  its event stream opened, which comes before the roster lists it; that
  spawn took 1.6 s to build, the engine answered "mob member not found",
  and the one attempt was the last (the fork stayed unwired and its
  calls' latch let them through at its 15 s bound). The wire now waits
  until the roster lists the fork (on its `MemberSpawned`, else a short
  doubling pause) and tries a "not found" again, within 12 s
  (`mobs::follow::wire_to_parent`); the latch opens when the edge is in
  place. Pinned deterministically by
  `a_fork_wired_before_it_is_seated_is_wired_once_it_is`, which wires as
  the spawn is announced (`HelperRegistry::wire_forks_early`), failing
  before. Loaded rounds of the module (`taskset -c 0,1` beside two busy
  loops, 20 each; "before" is the one-attempt wire): the new test failed
  20 of 20 before and 0 of 20 after; this test failed 6 of 20 before and
  3 of 20 after. The 3 after (5 of 20 in the next count) were another
  cause, the test's: it waited for "Background fork_off job" in any of
  the parent's requests, and the `fork_off` call's own result says those
  words, so on a loaded machine the first daemon stopped during the
  fork's first run. The engine's fork supervisor takes the run the stop
  cancelled for a failed one and retires the fork (interrupted by the
  shutdown, finished at the next start), so there was no fork to wire
  after the restart (the wait at the line after the second start timed
  out). The tests now wait for the outcome notice itself
  (`forks.rs` `outcome_heard`); what the engine does is pinned by
  `a_fork_stopped_in_its_first_run_is_retired_and_its_parent_told`
  (`docs/evidence.md`, "A fork stopped in its first run"). Loaded
  rounds: 5 of 20 before, 0 of 20 after (the new test 0 of 20).
- `client_turns::three_presses_during_a_slow_shell_stop_one_run_and_return_the_typed_message`
  (hosted CI on 1be1ff0, and the local gate): the typed message was not
  reported back (`Msg::Returned`). A product race, not the test's wait:
  the daemon's interrupt answer did name it as returned, but on a loaded
  machine the agent's `rkat/idle` (after the stopped run) reached the
  client before that answer, the client asked the steer's fate
  (`rkat/inputs`), heard "dropped: it was cancelled", and settled it as
  not delivered; the interrupt's answer then found nothing to return.
  The client now asks no fate while its turn's interrupt is unanswered
  and asks after the answer for what it left unsettled
  (`client::runner::turn` `ask_fates`, `interrupt_answered`). The test's
  failure message now names what the client was told instead. Loaded
  rounds (`taskset -c 0,1` beside two busy loops): 9 of 10 and 2 of 3
  before (each "told instead: NotDelivered … it was cancelled"), 0 of 20
  after.
- `an_assigned_helper_the_engine_restores_after_a_restart_answers_its_agent`
  (`tests/it/helper_endings.rs`): failed on hosted CI on 0b01fa7 ("the
  wait at tests/it/helper_endings.rs:492", the user's turn never ending).
  A product race, widened by that commit: a restarted daemon marked its
  restored agents interrupted (so a restored helper's ending is held for
  the user's next message) only after `Agents::start` returned, while the
  agents were live from their admission on. A helper the engine restored
  and that finished in between was told in a steered run of its own (the
  CI log shows a run whose input is "Your helper `slow` finished its
  task"), and the user's message waited behind it. 0b01fa7 made the window
  longer (the instructions' check reads each restored conversation in
  `Agents::start`). Each restored agent is now marked interrupted before it
  is admitted. Loaded rounds (`taskset -c 0,1` beside two busy loops): 0
  of 20 at 0b01fa7 itself (the race did not show locally), 0 of 20 after;
  the cause is read from the hosted log, not reproduced. No timeout was
  raised.
- `a_restart_does_not_take_the_first_fork_s_outcome_for_the_second_s`
  (`tests/it/helper_names.rs`): failed on hosted CI on a85a2d4 at the
  rig's stop ("clean shutdown": `RecoveryRepairBlocked … stop durable
  persist target Stopped from live Stopped disagreed with generated
  lifecycle commit Retired`). A product race: the daemon's retire of a
  single-use helper that finished (here the first fork, after its outcome
  was recorded) is a task of its own, and nothing kept it from reaching
  the engine while the shutdown stopped that member's mob. The shutdown
  now closes the retirements before it stops the mobs: none starts from
  then on, and those under way are awaited, at most 10 s
  (`mobs::endings::Retirements`); a helper whose retire was decided is
  marked in its binding (`retire_owed`), and a start that finds it still
  seated retires it. Pinned with a hook inside the retire:
  `a_stop_waits_for_a_retire_under_way_and_stops_cleanly` and
  `a_retire_the_stop_held_back_is_made_at_the_next_start`
  (`tests/it/helper_endings.rs`; the second failed before: the helper
  stayed seated). Loaded rounds (`taskset -c 0,1` beside two busy loops):
  0 of 20 before, 0 of 20 after; a release of the held retire swept from
  0 to 350 ms into an unguarded stop did not make the engine's error
  either, so the cause is read from the hosted log and the engine's
  driver (`finalize_runtime_executor_exit` reads the shared lifecycle
  twice), not reproduced. No timeout was raised.
- `the_ninth_helper_is_refused_until_one_is_retired_or_finishes`
  (`tests/it/assign.rs`, now
  `the_helper_past_the_limit_is_refused_until_one_is_retired_or_finishes`):
  failed on hosted CI on 993043e at the rig's stop ("the wait at
  tests/it/assign.rs:723", `daemon.stop()`; the log ends in the engine's
  "unregister is still waiting for the runtime loop to hand off the exact
  executor" every 5 s). The test's, not the product's: every assertion
  before it had passed (each freed slot was taken at once), and the stop
  waited on helpers the script left in a model call that never returns
  (`Step::Hang`): the engine's unregister of such a session waits for its
  runtime loop, which never hands off while the call hangs. The four cap
  tests now hold their slots with kept helpers that answer at once and
  stay seated idle (a kept idle helper counts against the limit, which is
  what they test), the one that must stay running is released before the
  stop, the boundary is tested at `helpers.max_live = 3` instead of 8,
  and each step waits for the one result it reads (the kept helpers'
  notes start runs of their own, so a prompt's end is not the end of the
  run that answers it). No timeout was raised. Loaded rounds
  (`taskset -c 0,1` beside two busy loops) of the four tests: 12 of 20
  failed with the kept helpers but without the per-step waits (the
  lowered-limit test read its result before its run ended), 0 of 20 with
  them. The original hang at the stop was read from the hosted log, not
  reproduced here.
- `an_interrupt_during_a_stalled_request_is_confirmed_while_a_fork_runs`
  (`tests/it/client_turns.rs`): failed once on hosted CI (c7d4de7) at the
  rig's stop with the engine's "stop durable persist target Stopped …
  disagreed with generated lifecycle commit Retired". The fork is still in
  its first run at the stop, and the engine's fork supervisor retires it
  inside the mobs' stop, racing the stop of the same fork in the engine.
  The product's: the daemon exited with status 1. That refusal now counts
  as a clean stop when no retire of ours was under way
  (`daemon::past_the_engines_own_retire`, `docs/evidence.md`, "A stop
  that met the engine's own retire"). 0 of 40 runs alone and 0 of 15
  rounds with `client_turns`, `forks` and `helper_endings` did not
  reproduce it; the cause is read from a passing run's log and the
  engine's source. No timeout was raised.

- `classifier_transcript::a_request_before_a_long_run_of_calls_reaches_the_review_of_a_later_call`:
  failed once in a full local gate (2026-11-24) on the order of two
  writes after the gap. The test's: the forty writes of one scripted
  step are decided in parallel, so the transcript records them in no
  fixed order. It now asserts what is fixed (the gap before every kept
  write, fewer than forty kept). No timeout was raised. It then failed
  on hosted CI on 0d8e1c9 at `prompt_in_steps`'s bound ("after 1
  steps"): the forty writes were one model reply, and the engine
  announces a reply's calls (`tool_execution_started`) only once it has
  resolved every one of them, so the run sent no event for 18.4 s
  locally (all forty starts at 18.4 s, every completion at 27.6 s; each
  call about 0.45 s of Meerkat 0.9.21's plan resolution in a debug
  build) and longer than the 30 s bound on the runner; no per-call event
  arrives within the batch to restart the bound on. The test's point
  needs forty actions (the reviewer's 32 KiB budget at about 1 KiB an
  action), not one reply: they are now eight replies of five, about
  3.5 s between events locally. No timeout was raised.

Paused-clock tests (`#[tokio::test(start_paused = true)]`) count a task
blocked in `spawn_blocking` as idle, so the virtual clock jumps; re-check a
deadline after reacquiring any lock.

## Running from inside rkat-tui

The gate runs from the harness's confined shell: the workspace, the temp
dir and the Cargo home are writable, the rustup home, `/etc/alternatives`
and `/usr/libexec` are readable, the network is open for `cargo fetch`, and
each launch has its own pid namespace with a read-only `/proc` of its own
(so `$$` is 2 under a small init and no host process is visible; the
mount is best effort, so a host that refuses it runs the command without
`/proc`, and a Rust toolchain then cannot find `/proc/self/exe`). `cargo check`, `cargo test` and `cargo
nextest` are tier-1 commands when the harness was started with
`--trust-project-builds` (or `auto.trust_project_builds = true` in
`tui.toml`; the default is `false`), so they run without an approval
prompt; otherwise the classifier reviews each build command, or manual
mode asks you. The confinement tests print `SKIPPED:` lines when the
sandbox refuses to nest; that is a pass.

A `no /proc/self/exe available` or `Operation not permitted` from cargo
inside the harness means the binary predates the sandbox fixes of
2026-11-07; rebuild it.

## Before committing

1. The full gate is green (every command, exit code 0).
2. `git status` shows only the files the change needs; no stray `target/`,
   scratch or snapshot files.
3. `CHANGELOG.md` has a line under `## [Unreleased]` for a user-visible change (this repository keeps one).
4. The commit message says what changed and why, and ends with the
   `Co-Authored-By:` trailer for the agent that wrote it.

## Manual smoke (a person at a terminal)

Not automated; worth doing after changes to keys, rendering or the approval
flow. Start `cargo run -- --no-auto` in a scratch git repository (it starts
the workspace's daemon and attaches to it):

1. Type a prompt, press Enter; while the turn runs, type another line and
   press Enter: it shows as queued and is delivered at the next boundary.
   Up on an empty input takes it back into the editor; Esc interrupts the
   turn and sends what is queued next.
2. `/` opens the command menu; `@` offers files; `!ls` runs a shell
   command and shows its output in the transcript.
3. Ask for a file edit: the approval prompt appears; `n` with a comment
   denies it and the comment reaches the model.
4. Shift+Tab cycles manual, accept edits, plan, auto in the status bar.
5. Ctrl+T shows the task checklist; Ctrl+O toggles the latest tool output;
   `?` opens the key reference; Ctrl+R searches history.
6. `/help` says there is no rewind; `/resume` lists the workspace's
   conversations. A `!` command runs as you (`!echo $HOME` shows your
   home, `!git status` works with your git config).
7. `/detach` leaves with the daemon running; `rk -c` reattaches
   to the same agent and conversation. `/quit` then asks whether to
   detach or stop the daemon (it stops without asking when this
   `rk` started the daemon, is the last one attached and no agent
   was left detached); after a stop, `rk -c` resumes the
   conversation in a fresh daemon.
8. A second `rk` in the same directory gets an agent of its own and
   names the first; `/agents` lists both. Ask one agent to tell the other
   something: the other's TUI shows the message labelled with the
   sender, and the other agent answers it. `/quit` in the second TUI
   retires its agent; the first one is told it left.

## Releasing a 0.0.x

The 0.0.x line is the maintainer's dogfood line on crates.io: each
`0.0.(n+1)` carries the fixes from using `0.0.n`.

1. Set `version = "0.0.N"` in `Cargo.toml` (`cargo check` updates
   `Cargo.lock`), and move `## [Unreleased]` in `CHANGELOG.md` into a new
   `## [0.0.N] - <date>` under an empty `## [Unreleased]`.
2. Run the gate, then `cargo publish --dry-run --locked`; commit and push.
3. The maintainer tags and publishes:
   `git tag -a v0.0.N -m "rkat-tui 0.0.N" && git push origin v0.0.N`,
   then `cargo publish --locked`.
   The tag's push runs `.github/workflows/release.yml`, which builds the
   archives `cargo binstall` fetches and attaches them to the tag's
   GitHub release; when a run fails, fix the workflow on `main` and start
   it by hand for the same tag (`gh workflow run release.yml -f
   tag=v0.0.N`).
4. On the other machine: `cargo install rkat-tui --locked` (`--force` over
   an older one), `rk --version`, and record what goes wrong as
   issues in the repository.
