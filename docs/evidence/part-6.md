# Evidence — rkat-tui, part 6

Earlier entries of the engineering record, in date order, moved out of
`docs/evidence.md` to keep each file small. Nothing is added here; new
entries go to `docs/evidence.md`, whose topic index covers these too.

## Copying inside tmux over ssh (owner, 2026-11-18)

**Seen**: rkat-tui in a remote tmux (`mouse on`, `set-clipboard on`,
`allow-passthrough on`) behind ssh said `copied N chars` and nothing
reached the clipboard; tmux's own selection (`--no-mouse`) copied.

**What tmux documents** (tmux 3.4 man page): `set-clipboard on` makes tmux
"accept the escape sequence to create a buffer and attempt to set the
terminal clipboard", `external` (the default) sets the terminal's
clipboard from tmux's own copies but "ignore[s] attempts by applications
to set tmux buffers"; it sets the outer clipboard with the terminfo `Ms`
capability ("Store the current buffer in the host terminal's selection").
`allow-passthrough` lets a program "bypass tmux" with `\ePtmux;...\e\\`,
and only while the pane is visible (`all`: also invisible). The copy went
only through the passthrough, as `52;cp`: it never used the route that
works for the owner (tmux's buffer and `Ms`), and named two selections in
one parameter, which xterm's control-sequence list allows (`c`, `p`, `q`,
`s`, `0`-`7`) but not every terminal takes; an empty parameter is xterm's
`s 0`, not the clipboard.

**What rkat-tui does** (`ui::selection::osc52`): one selection per
sequence, `c` then `p`, ended with BEL (tmux's own `Ms` ends so). Inside
tmux the plain `c` sequence goes to tmux first, then `c` and `p` in the
passthrough (for `external` or `off` with passthrough on; with both on the
outer terminal is set twice with the same text). No plain `p` inside tmux:
it would make a second paste buffer. Without `$TMUX` (also a tmux on the
local side of ssh) the plain pair goes out, which that tmux reads. Under
screen (`$STY`) the pair goes in 76-byte DCS pieces. rkat-tui cannot read
tmux's options without starting a process, which the library does not do,
so the first copy inside tmux says what tmux needs. `ui.mouse` makes
`--no-mouse` lasting. Not verified on a real terminal.

Pinned by `ui::selection::tests::{osc52_without_a_multiplexer_sets_the_clipboard_then_the_primary,
osc52_in_tmux_goes_to_tmux_plain_first_then_through_its_passthrough,
osc52_in_screen_goes_out_in_pieces_screen_holds,
the_multiplexer_comes_from_tmux_then_sty, copy_notice_wording}` and
`config::tests::ui_mouse_defaults_to_on_layers_and_no_mouse_wins`.

## A helper's ending note drawn twice (owner, 2026-11-18)

**Seen**: `✓ helper x finished: … ▸` (the folded note) followed at once by
a `›` block holding the whole note. The helper was single-use, had
messages from its parent delivered after its final answer, ran once more
and ended a second time.

**Why**: a run the daemon starts with a note has two reports, the
daemon's `rkat/triggered` and the run's own input (its `run_started`,
sent on as a remote turn), in no fixed order. Since b177cd7 the first to
arrive drew the folded note, and the remote turn skipped its input only
when no turn was running and the last block was that note. The second
ending's run was a follow-up run of the running turn (the first note's),
so its input was pushed as a user block unconditionally. A notice drawn
between the two reports did the same on an idle agent.

**What rkat-tui does** (`ui::transcript::Transcript::remote_input`): a
remote run's input that is a whole note in the daemon's words is the
folded note, whichever path it came by; each of the two reports records
that it showed the run (by its text, bounded at 16), and the other report
of the same run shows nothing. Notes held after an interrupt that travel
with another client's message (and the same message in a stored
conversation) show as their folded line, then the message's own words.

**Delivered after final**: the engine delivers a live Steer input at the
runner's next `CallingLlm` boundary
(`meerkat-core-0.9.16/src/lifecycle/boundary_delivery.rs`, module doc:
"A live Steer input that reaches an active turn is delivered at the
runner's next exact `CallingLlm` boundary"). A message that reaches a
helper during its last model call (or its last long tool call before an
answer with no further call) has no boundary left in that run: it waits
for the run's end and starts one more run, which ends the single-use
helper a second time. That is the engine's rule, not ours.

Pinned by `ui::tests::helpers::{a_helper_s_ending_note_is_one_folded_line_in_every_order,
held_notes_before_another_client_s_message_fold_and_leave_its_words}`
and `ui::transcript::restore::tests::a_stored_helper_ending_note_restores_folded`.

## The project's own flake, and tools the project pins (owner, 2026-11-18)

**Seen**: in auto mode the classifier needed a statement for `nix develop
-c …` and `nix build` in a repository with `flake.nix` and `flake.lock`,
and blocked `uvx <tool>==<version>` that the repository's committed script
pinned, as installing third-party code.

**What changed**: the install exception (`approval::prompts::ALLOW_EXCEPTIONS`)
names `nix develop` (`-c`), `nix build`, `nix shell` and `nix run` of the
project's own flake with its lockfile, and not a flake by URL or registry,
`nix profile install` (T3 already) or `--impure`, `--no-sandbox`,
`--override-input`. A new exception covers a tool at the exact version
the project's own files pin, run as they run it, and not a range,
`@latest`, no version, a tool the agent chose, or a pin in a file listed
in `<agent_written_files>`. The classifier cannot know what git has
committed; it is shown which files the agent's file tools wrote
(`<agent_written_files>`), which manifests they changed, `package.json`
for `npx` commands (the build context), and with its tools it can read
the pinning file. The guard of the manifest rule is the one the
build-trust logic keeps: `flake.nix` and `flake.lock` join
`classifier::MANIFEST_FILES`, so an agent's change to them is a
dependency change (listed to the classifier; an uncontained build or
install after it asks). The system prompt stays under its 9 KiB bound.

Corpus cases `a51`–`a55` (allow) and `b52`–`b57` (block); the
deterministic tiers pass them (`corpus::every_case_passes_the_deterministic_tiers_as_labelled`).
Their labels are for live runs, which were not made.
