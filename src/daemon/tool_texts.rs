//! The engine's tool definitions as rkat-tui sends them.
//!
//! The engine writes its tools' descriptions for every host: they name
//! tools rkat-tui does not offer (`peers`, `send_request`, `delegate`,
//! `fork_off`, `generate_image`), its own internals, and fields nothing
//! here reads. [`as_sent`] is the one place that says what a model is sent
//! instead, by tool ([`REWRITES`]): our own short description in place of
//! the engine's ([`Text::Ours`]), or the engine's with phrases replaced
//! ([`Text::Edited`]); field descriptions of our own; and optional fields
//! left out of the schema as sent (the tool still accepts a call that
//! names one: none of their argument types refuses a field it does not
//! know).
//!
//! It is applied where a request leaves the daemon, for every provider
//! dialect (`super::schema_compat`'s decorator, before the schema is
//! normalized), and where `/context` measures a definition
//! (`super::context::def_bytes`), so both count what is sent. What the
//! engine stores and the gate reads stays the engine's. Applied again to
//! a definition as sent it changes nothing.
//!
//! Each rewritten tool is pinned to the engine's definition it was written
//! for (`PINS`, a digest of its description and schema):
//! `drift_pins::the_engine_tool_texts_we_rewrite_are_the_ones_pinned`
//! fails when a pin move changes one, so its text is read again.

use std::sync::OnceLock;

use meerkat_core::{ToolDef, ToolSourceKind};
use serde_json::Value;

use crate::approval::policy::BackgroundJobs;

/// What a tool's description is sent as.
#[derive(Debug, Clone, Copy)]
pub enum Text {
    /// The engine's.
    Engine,
    /// Ours, in place of the engine's.
    Ours(fn() -> String),
    /// The engine's with each phrase replaced (each occurs in it).
    Edited(&'static [(&'static str, &'static str)]),
}

/// How one engine tool is sent.
#[derive(Debug, Clone)]
pub struct Rewrite {
    /// The tool's name.
    pub tool: &'static str,
    /// Where it comes from (a host tool of the same name is not the
    /// engine's).
    pub kind: ToolSourceKind,
    /// Its description.
    pub text: Text,
    /// Top-level fields given a description of our own.
    pub fields: &'static [(&'static str, &'static str)],
    /// Optional top-level fields left out of the schema.
    pub dropped: &'static [&'static str],
}

/// Each rewritten tool's pin: the SHA-256 ([`digest`]) of the engine's
/// definition its rewrite was written for.
#[cfg(any(test, feature = "test-support"))]
pub const PINS: &[(&str, &str)] = &[
    (
        "send_message",
        "4469e6d760c8b24c4484e5e45cab1bb02a178611cb0314aec7624e3b8e24bbd4",
    ),
    (
        "shell",
        "78e162779de5cada5dde0ab7a5a00b6c46cf41c22ad5830f1256cd5665cc7d41",
    ),
    (
        "shell_job_cancel",
        "732a621b9d8baedfa3508ee649f93f4465828f44ace41a032d873177e1f614c6",
    ),
    (
        "member_status",
        "dda6668ede6f1b2ff4a296eac61125c7c37331e1106accc5b03db760a5b9308a",
    ),
    (
        "task_create",
        "1b8a7ca48b6df7f80e57b39957d5e9e60d54957ee8b07cc7e13c342a84daa1b5",
    ),
    (
        "task_update",
        "edf9db63bf86b427ee9fb4d4d6c240c12566c9fc9b0e8e9ee793d426e16ef9e6",
    ),
    (
        "task_list",
        "f20f9dcea6909e56cc1945eaa0912b26779a2548e73e19ad47f8c158bf68291d",
    ),
    (
        "blob_save_file",
        "c1284c75ed7fb0ca061990c935ed460872daa34e935f3933e3c5f18f6da7c1e1",
    ),
    (
        "meerkat_schedule_create",
        "8308b6ae0e1d5a3100d425ffd613140e68bb0957a2a3e90daf1dc57191a0825f",
    ),
    (
        "meerkat_schedule_update",
        "8618cf6758747f68e5a69c5757fcf940a821faf3e0c2f46429c5e6cd2d69a613",
    ),
    (
        "council",
        "92c068262b991ca042d9e8ae2dd123a30dd21cbd1c9018a7b0a29accb0933d40",
    ),
    (
        "mob_check_member",
        "0604f4c7580230256c8931c04380d361bc3e6e25211dadc464c978ada536f961",
    ),
    (
        "mob_create",
        "4ea92d592a5249c97d6de65107ae59501a1efde704102af4761c843611a04aca",
    ),
    (
        "mob_destroy",
        "420cf8b14b77ae653308f2c6147e20a8c5a153d24cbdeade311b8cd4fccfaf72",
    ),
    (
        "mob_list",
        "e8591e10b8926b71ebe54786bc369b6cb4e7c616c493cb5b74e87d9206948d09",
    ),
    (
        "mob_profile_create",
        "0694898b577abf22a94f9c1d0ddce179c9ed5b6cefd75de13fc1089d2911ea31",
    ),
    (
        "mob_profile_get",
        "2b16defefb6c97df79ab093c30e86406c511b4fd7fe8187ec64b689aef605d15",
    ),
    (
        "mob_retire_member",
        "95f2225a326364a4adc1d8cc476a899d726a1b3446abf3ec52787716434b1cbd",
    ),
    (
        "mob_spawn_member",
        "75da280c840e8c599bbc96f5b7ff2d515b509aafbe89b635e1e9ec2004612321",
    ),
];

/// The pin of the rewrite of `tool` ([`PINS`]).
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn pin(tool: &str) -> Option<&'static str> {
    PINS.iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, pin)| *pin)
}

/// The digest a pin holds: of the definition's description and input
/// schema as JSON.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn digest(def: &ToolDef) -> String {
    let text = serde_json::json!({
        "description": def.description,
        "input_schema": def.input_schema,
    })
    .to_string();
    crate::hex::sha256(text.as_bytes())
}

/// The program the engine's shell runs, by name (`None`: none found).
fn shell_name() -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| {
        crate::bootstrap::approval::resolved_shell_program()
            .and_then(|path| path.file_name()?.to_str().map(str::to_string))
    })
    .as_deref()
}

/// The shell's default timeout, in seconds: the engine's
/// (`meerkat_core::config::DEFAULT_SHELL_TIMEOUT_SECS`, which the daemon's
/// config does not change).
pub const SHELL_TIMEOUT_SECS: u64 = meerkat_core::config::DEFAULT_SHELL_TIMEOUT_SECS;

/// The sentences of `shell`'s description, in order: what it runs, its
/// timeout, background jobs (only where the agents have them), its result.
fn shell_sentences(jobs: BackgroundJobs) -> Vec<String> {
    let runs = match shell_name() {
        Some(shell) => format!("Run a command with `{shell}`, in the project root."),
        None => "Run a shell command, in the project root.".to_string(),
    };
    let mut sentences = vec![
        runs,
        format!(
            "It is stopped after timeout_secs (default {SHELL_TIMEOUT_SECS}): give a long command \
             a longer one, or hand long work to a helper."
        ),
    ];
    if jobs.offered() {
        sentences.push(BACKGROUND_SENTENCE.to_string());
    }
    sentences.push("The result is its exit status, then its stdout and stderr.".to_string());
    sentences
}

/// What `shell`'s description says of background jobs where the agents
/// have them (`crate::daemon::shell_jobs`; a helper's is refused,
/// `crate::approval::engine::BACKGROUND_HELPER`). The engine refuses a
/// background command that holds a value of the shell's configured
/// environment, unconfined only the scratch directory's path (`TMPDIR`,
/// `TMP`, `TEMP`), so the command names it by the variable.
pub const BACKGROUND_SENTENCE: &str = "With background true (an agent's call; a helper's is \
     refused) it starts as a background job and returns its job_id at once; when the job ends, \
     a note with its status and output arrives by itself, so do not poll. In a background \
     command write your scratch directory as $TMPDIR, never its path (a background command \
     holding the path is refused). A background job is stopped after its timeout_secs too, \
     and when this conversation ends or the daemon stops: give a server as long a timeout_secs \
     as it should run.";

fn shell_job_cancel() -> String {
    "Cancel a running background shell job; it reads cancelled once its processes are gone."
        .to_string()
}

fn shell() -> String {
    shell_sentences(BackgroundJobs::Offered).join(" ")
}

fn shell_sandboxed() -> String {
    shell_sentences(BackgroundJobs::Sandboxed).join(" ")
}

/// `shell`'s fields but `background`, described as ours.
const SHELL_COMMAND: (&str, &str) = ("command", "The command to run.");
const SHELL_STDIN: (&str, &str) = (
    "stdin",
    "Text for the command's standard input, which is then closed (a script, or data for a \
     filter); at most 1 MiB.",
);
const SHELL_TIMEOUT: (&str, &str) = (
    "timeout_secs",
    "Seconds before the command is stopped, at least 1 (see the description for the default).",
);

/// How `shell` is sent under the sandbox ([`BackgroundJobs::Sandboxed`]):
/// its description says nothing of background jobs, and its `background`
/// field says to leave it out (the gate refuses it,
/// `crate::approval::engine::BACKGROUND_SANDBOXED`). In place of the
/// [`REWRITES`] entry of `shell`, whose pin it shares.
pub static SHELL_SANDBOXED: Rewrite = Rewrite {
    tool: "shell",
    kind: ToolSourceKind::Shell,
    text: Text::Ours(shell_sandboxed),
    fields: &[
        SHELL_COMMAND,
        SHELL_STDIN,
        SHELL_TIMEOUT,
        (
            "background",
            "Leave it out: background jobs are not available under the sandbox.",
        ),
    ],
    dropped: &[],
};

fn send_message() -> String {
    "Send a message to another agent or helper, by the peer_id `contacts` gives. It expects no \
     reply: if you need an answer, ask for it in body; it comes back as a message from that \
     peer. handling_mode \"queue\": read once the peer's current run has ended (a peer that \
     is idle starts on it at once). \"steer\": read inside the peer's current run, at its \
     next step after the tool call it is making; use it to correct or redirect a peer that \
     is working. Peers share this project: name files by path rather than attaching them. \
     Errors: peer_not_found_or_not_trusted (check `contacts`), peer_unreachable (retry later \
     or tell the user), message_too_large (send less)."
        .to_string()
}

fn member_status() -> String {
    "The status of a fork you started (`assign` with context \"fork\"; a fresh helper is \
     refused): whether it is running, output_preview (its latest answer) and tokens_used. \
     Both are from its last completed turn, so they show no live progress: to know how a \
     helper is doing, ask it with `send_message` or wait for its note."
        .to_string()
}

fn task_create() -> String {
    "Add an item to your checklist for this conversation (the user sees its subject and \
     status)."
        .to_string()
}

fn task_update() -> String {
    "Change an item of your checklist: its status (pending, in_progress, completed), subject \
     or description."
        .to_string()
}

fn task_list() -> String {
    "List the items of your checklist for this conversation, optionally by status.".to_string()
}

/// The engine tools rkat-tui sends otherwise than the engine wrote them.
pub const REWRITES: &[Rewrite] = &[
    Rewrite {
        tool: "send_message",
        kind: ToolSourceKind::Comms,
        text: Text::Ours(send_message),
        fields: &[
            ("peer_id", "The peer's peer_id, from `contacts`."),
            (
                "blocks",
                "Optional text and image blocks sent with the body. An image the user \
                 attached in this turn: {\"type\":\"image_ref\",\"source\":\"current_turn\",\
                 \"index\":0} (0 is its first image).",
            ),
            (
                "handling_mode",
                "\"queue\" (normal) or \"steer\" (see the description).",
            ),
            (
                "attachments",
                "Optional: blobs of your own blob store to attach, by blob id; \"queue\" only.",
            ),
            (
                "brief",
                "Optional: a newer brief on the same topic replaces one the peer has not read.",
            ),
        ],
        dropped: &["display_name"],
    },
    Rewrite {
        tool: "shell",
        kind: ToolSourceKind::Shell,
        text: Text::Ours(shell),
        fields: &[
            SHELL_COMMAND,
            SHELL_STDIN,
            SHELL_TIMEOUT,
            (
                "background",
                "true: start it as a background job and return its job_id at once (see the \
                 description).",
            ),
        ],
        dropped: &[],
    },
    Rewrite {
        tool: "shell_job_cancel",
        kind: ToolSourceKind::Shell,
        text: Text::Ours(shell_job_cancel),
        fields: &[("job_id", "The job_id `shell` returned.")],
        dropped: &[],
    },
    Rewrite {
        tool: "member_status",
        kind: ToolSourceKind::Mob,
        text: Text::Ours(member_status),
        fields: &[("member_id", "The helper's name.")],
        dropped: &[],
    },
    Rewrite {
        tool: "task_create",
        kind: ToolSourceKind::Builtin,
        text: Text::Ours(task_create),
        fields: &[
            ("subject", "A short title, shown to the user."),
            ("description", "What the item is, in a sentence or two."),
        ],
        dropped: &[
            "priority",
            "labels",
            "blocks",
            "blocked_by",
            "owner",
            "metadata",
        ],
    },
    Rewrite {
        tool: "task_update",
        kind: ToolSourceKind::Builtin,
        text: Text::Ours(task_update),
        fields: &[],
        dropped: &[
            "priority",
            "labels",
            "add_blocks",
            "remove_blocks",
            "add_blocked_by",
            "remove_blocked_by",
            "owner",
            "metadata",
        ],
    },
    Rewrite {
        tool: "task_list",
        kind: ToolSourceKind::Builtin,
        text: Text::Ours(task_list),
        fields: &[],
        dropped: &["labels"],
    },
    Rewrite {
        tool: "blob_save_file",
        kind: ToolSourceKind::Builtin,
        text: Text::Edited(&[(
            " For generated-image requests, first call generate_image, then call this tool \
             with the returned blob id.",
            "",
        )]),
        fields: &[],
        dropped: &[],
    },
    // The schedule tools' target: what an agent of this daemon may name
    // (`schedules::an_agent_schedules_itself_and_no_new_or_foreign_session`).
    schedule("meerkat_schedule_create"),
    schedule("meerkat_schedule_update"),
    // The agent mob tools (behind `tool_search`): `delegate` and
    // `fork_off` are not offered (`assign` starts every helper), nor is
    // `send_request`; an agent is told when its helper ends and does not
    // poll.
    mob(
        "council",
        &[(
            "; use delegate for independent one-off work and fork_off for one durable \
             continuation of the current member.",
            "; use `assign` for one-off work (with context \"fork\" to go on from your own \
             conversation).",
        )],
    ),
    mob(
        "mob_check_member",
        &[
            (
                "\n\nPOLLING GUIDANCE:\nMembers in autonomous_host mode run asynchronously. \
                 Rather than polling in a tight loop, check at reasonable intervals (e.g., \
                 after completing your own work steps). For multi-member mobs, use \
                 mob_list_members to get all statuses at once instead of checking each member \
                 individually.\n\nPUSH vs PULL:\nMembers can proactively send you results via \
                 comms (send_message/send_request). If you gave the member instructions to \
                 report back when done, wait for its comms message rather than polling. Use \
                 mob_check_member as a fallback or when you need token usage information that \
                 comms messages do not include.",
                "\n\nDo not poll: a member you asked to report back messages you with \
                 send_message; wait for it.",
            ),
            (
                " How a run ended is not part of this status: the session's read \
                 (session/no_action_record) answers the record of a run that ended by \
                 declaring no action, with that run's id and its reason.",
                "",
            ),
        ],
    ),
    mob(
        "mob_create",
        &[
            (
                " Unlike delegate (which creates a temporary implicit mob), mob_create gives",
                " mob_create gives",
            ),
            (
                "WHEN TO USE mob_create vs delegate:\n- Use delegate for quick one-off helpers \
                 that run a single task and are discarded.\n",
                "WHEN TO USE mob_create vs assign:\n- Use `assign` for a helper that runs a task \
                 beside you.\n",
            ),
            (
                "- Use identity_create (when your tool list has it) for a long-term agent: a \
                 durable, named member with its own conversation and memory that stays after \
                 your work. A mob",
                "- A mob",
            ),
        ],
    ),
    mob(
        "mob_destroy",
        &[(
            " Cannot destroy implicit mobs created by delegate (those are cleaned up \
             automatically when your session ends).",
            "",
        )],
    ),
    mob(
        "mob_list",
        &[
            (
                "Returns both explicit mobs (created via mob_create) and implicit mobs \
                 (created automatically by delegate).",
                "Returns the mobs you manage, those you created via mob_create among them.",
            ),
            (" (the mob your delegate calls use, for one)", ""),
        ],
    ),
    mob(
        "mob_profile_create",
        &[
            (" or delegate (tooling.source.type", " (tooling.source.type"),
            (
                "WHEN TO USE PROFILES vs DELEGATE:\n- delegate with no tooling: Quick one-off, \
                 inherits your tools. No profile needed.\n- delegate with inline tooling: \
                 One-off with custom model/tools. No profile needed.\n- Profiles: When",
                "WHEN TO USE PROFILES:\nWhen",
            ),
            (
                "- delegate with tooling: {\"mode\":\"profile\",\"source\":{\"type\":\
                 \"realm_profile\",\"name\":\"researcher\"}}\n",
                "",
            ),
        ],
    ),
    // The engine's example names a tool that does not exist (the shell is
    // `shell`).
    mob("mob_profile_get", &[("[\"shell_exec\"]", "[\"shell\"]")]),
    mob(
        "mob_retire_member",
        &[
            (
                " (its fork_off children and their descendants)",
                " (and those they forked)",
            ),
            (" itself and its delegates end", " itself end"),
        ],
    ),
    mob(
        "mob_spawn_member",
        &[(
            " Same options as delegate's tooling parameter: inherit_parent",
            " Options: inherit_parent",
        )],
    ),
];

/// What a schedule's `target` says: an agent schedules itself.
const SCHEDULE_TARGET: &str = "Where the schedule delivers. Schedule yourself: \
     {\"target_kind\":\"session\",\"type\":\"current_session\",\"action\":{\"type\":\"prompt\",\
     \"prompt\":\"Check in\"}}; when it fires the prompt reaches you as a message, in whatever \
     conversation you are in then. A target that would create a session, or names a session \
     or a member that is not you or a peer wired to you, is refused.";

/// A schedule tool whose `target` field says [`SCHEDULE_TARGET`].
const fn schedule(tool: &'static str) -> Rewrite {
    Rewrite {
        tool,
        kind: ToolSourceKind::Schedule,
        text: Text::Engine,
        fields: &[("target", SCHEDULE_TARGET)],
        dropped: &[],
    }
}

/// An agent mob tool whose description gets `edits`.
const fn mob(tool: &'static str, edits: &'static [(&'static str, &'static str)]) -> Rewrite {
    Rewrite {
        tool,
        kind: ToolSourceKind::Mob,
        text: Text::Edited(edits),
        fields: &[],
        dropped: &[],
    }
}

/// The rewrite of `def`, if it is an engine tool [`REWRITES`] names
/// (`shell` under the sandbox: [`SHELL_SANDBOXED`]).
#[must_use]
pub fn rewrite_of(def: &ToolDef, jobs: BackgroundJobs) -> Option<&'static Rewrite> {
    let kind = &def.provenance.as_ref()?.kind;
    let rewrite = REWRITES
        .iter()
        .find(|rewrite| rewrite.tool == def.name.as_str() && rewrite.kind == *kind)?;
    if !jobs.offered()
        && rewrite.tool == SHELL_SANDBOXED.tool
        && rewrite.kind == SHELL_SANDBOXED.kind
    {
        return Some(&SHELL_SANDBOXED);
    }
    Some(rewrite)
}

/// `def` as it is sent ([`REWRITES`]) where the agents' background shell
/// jobs are as `jobs` says; `None` when it is sent as it is.
#[must_use]
pub fn as_sent(def: &ToolDef, jobs: BackgroundJobs) -> Option<ToolDef> {
    let rewrite = rewrite_of(def, jobs)?;
    let mut sent = def.clone();
    match rewrite.text {
        Text::Engine => {}
        Text::Ours(text) => sent.description = text(),
        Text::Edited(edits) => {
            for (from, to) in edits {
                sent.description = sent.description.replace(from, to);
            }
        }
    }
    if let Some(properties) = sent
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        for field in rewrite.dropped {
            properties.remove(*field);
        }
        for (field, doc) in rewrite.fields {
            if let Some(Value::Object(schema)) = properties.get_mut(*field) {
                schema.insert("description".into(), Value::String((*doc).into()));
            }
        }
    }
    if let Some(required) = sent
        .input_schema
        .get_mut("required")
        .and_then(Value::as_array_mut)
    {
        required.retain(|name| !name.as_str().is_some_and(|n| rewrite.dropped.contains(&n)));
    }
    (sent.description != def.description || sent.input_schema != def.input_schema).then_some(sent)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use meerkat_tools::builtin::BuiltinTool;

    /// What no definition we send may name: tools rkat-tui does not offer
    /// and the engine's internals.
    const NEVER: [&str; 7] = [
        "send_request",
        "peers` tool",
        "generate_image",
        "Nushell",
        "POSIX-style",
        "display_name",
        "delegate",
    ];

    fn sent(def: &ToolDef) -> ToolDef {
        sent_for(def, BackgroundJobs::Offered)
    }

    fn sent_for(def: &ToolDef, jobs: BackgroundJobs) -> ToolDef {
        let sent = as_sent(def, jobs).expect("rewritten");
        // Applied again, nothing changes (what `/context` measures of a
        // definition as sent is the sent one).
        assert!(as_sent(&sent, jobs).is_none(), "{}", sent.name);
        sent
    }

    fn text(def: &ToolDef) -> String {
        format!("{} {}", def.description, def.input_schema)
    }

    /// `send_message` in our words: `contacts` for the peer_id, what each
    /// mode does, no `display_name`, nothing of the tools not offered; a
    /// host tool of the same name is left alone.
    #[test]
    fn send_message_is_sent_in_our_words() {
        let defs = meerkat_comms::comms_tool_defs();
        let def = defs
            .iter()
            .find(|def| def.name.as_str() == "send_message")
            .unwrap();
        let sent = sent(def);
        let all = text(&sent);
        for never in NEVER {
            assert!(!all.contains(never), "{never}: {all}");
        }
        for said in [
            "`contacts`",
            "\"steer\"",
            "\"queue\"",
            "after the tool call",
        ] {
            assert!(sent.description.contains(said), "{said}");
        }
        assert!(
            sent.input_schema["properties"]
                .get("display_name")
                .is_none()
        );
        assert!(sent.input_schema["properties"].get("attachments").is_some());
        assert!(sent.description.len() < 800, "{}", sent.description.len());
        let mut host = def.as_ref().clone();
        host.provenance = None;
        assert!(as_sent(&host, BackgroundJobs::Offered).is_none());
    }

    /// `shell`: the program the daemon's shell runs and the default
    /// timeout, which is the engine tool's own.
    #[test]
    fn the_shell_names_its_program_and_its_default_timeout() {
        let def = meerkat_tools::builtin::shell::ShellTool::new(
            meerkat_tools::builtin::shell::ShellConfig::default(),
        )
        .def();
        let sent = sent(&def);
        let all = text(&sent);
        for never in NEVER {
            assert!(!all.contains(never), "{never}: {all}");
        }
        assert_eq!(
            SHELL_TIMEOUT_SECS,
            meerkat_tools::ToolTimeoutPolicy::default().default_timeout_secs()
        );
        assert!(
            sent.description
                .contains(&format!("(default {SHELL_TIMEOUT_SECS})")),
            "{}",
            sent.description
        );
        if let Some(shell) = shell_name() {
            assert!(
                sent.description.contains(&format!("with `{shell}`")),
                "{}",
                sent.description
            );
        }
        assert!(
            sent.input_schema["properties"]["stdin"]["description"]
                .as_str()
                .unwrap()
                .contains("standard input")
        );
    }

    /// Background jobs: the shell's description says the job id comes
    /// back at once, the outcome arrives by itself (no polling), and what
    /// stops a job; the field points there; `shell_job_cancel` is in plain
    /// words.
    #[test]
    fn the_shell_tells_of_background_jobs_and_their_end() {
        let def = meerkat_tools::builtin::shell::ShellTool::new(
            meerkat_tools::builtin::shell::ShellConfig::default(),
        )
        .def();
        let sent = sent(&def);
        let description = &sent.description;
        for part in [
            "returns its job_id at once",
            "arrives by itself, so do not poll",
            "a helper's is refused",
            "when this conversation ends or the daemon stops",
            // The engine refuses a background command holding the
            // scratch directory's path.
            "write your scratch directory as $TMPDIR, never its path",
        ] {
            assert!(description.contains(part), "{part}: {description}");
        }
        let timeout = description.find("timeout_secs (default").unwrap();
        let background = description.find(BACKGROUND_SENTENCE).unwrap();
        let result = description.find("The result is").unwrap();
        assert!(timeout < background && background < result, "{description}");
        // The field (a shell without a durable job store, as here, does
        // not offer it; the daemon's does).
        let shell = REWRITES.iter().find(|r| r.tool == "shell").unwrap();
        let (_, field) = shell
            .fields
            .iter()
            .find(|(name, _)| *name == "background")
            .unwrap();
        assert!(field.contains("job_id at once"), "{field}");
        let manager = std::sync::Arc::new(meerkat_tools::builtin::shell::JobManager::new(
            meerkat_tools::builtin::shell::ShellConfig::default(),
        ));
        let cancel = meerkat_tools::builtin::shell::ShellJobCancelTool::new(manager).def();
        let cancel = super::tests::sent(&cancel);
        assert_eq!(
            cancel.description,
            "Cancel a running background shell job; it reads cancelled once its processes are gone."
        );
        assert!(!text(&cancel).contains("containment"));
    }

    /// Under the sandbox `shell` says nothing of background jobs, and its
    /// `background` field says to leave it out; the rest is as unconfined,
    /// field for field.
    #[test]
    fn under_the_sandbox_the_shell_offers_no_background_job() {
        let def = meerkat_tools::builtin::shell::ShellTool::new(
            meerkat_tools::builtin::shell::ShellConfig::default(),
        )
        .def();
        let sandboxed = sent_for(&def, BackgroundJobs::Sandboxed);
        let unconfined = sent(&def);
        let description = &sandboxed.description;
        assert!(!description.contains(BACKGROUND_SENTENCE), "{description}");
        for never in ["background", "job"] {
            assert!(!description.contains(never), "{never}: {description}");
        }
        assert_eq!(
            unconfined
                .description
                .replace(&format!(" {BACKGROUND_SENTENCE}"), ""),
            *description
        );
        let shell = REWRITES.iter().find(|r| r.tool == "shell").unwrap();
        let names = |rewrite: &Rewrite| rewrite.fields.iter().map(|(n, _)| *n).collect::<Vec<_>>();
        assert_eq!(names(shell), names(&SHELL_SANDBOXED));
        for (name, doc) in SHELL_SANDBOXED.fields {
            let theirs = shell.fields.iter().find(|(n, _)| n == name).unwrap().1;
            if *name == "background" {
                assert!(doc.starts_with("Leave it out"), "{doc}");
                assert!(doc.contains("under the sandbox"), "{doc}");
            } else {
                assert_eq!(*doc, theirs, "{name}");
            }
        }
        // The daemon's shell offers the field (a durable job store); this
        // one does not, so the field's text is checked on one that has it.
        let mut with_field = def;
        with_field.input_schema["properties"]["background"] =
            serde_json::json!({"type": "boolean", "description": "engine"});
        let sent = sent_for(&with_field, BackgroundJobs::Sandboxed);
        assert!(
            sent.input_schema["properties"]["background"]["description"]
                .as_str()
                .unwrap()
                .starts_with("Leave it out")
        );
    }

    /// The task tools: the conversation's checklist, without the fields
    /// nothing reads, which the tools accept and none requires.
    #[test]
    fn the_task_tools_are_the_conversation_s_checklist() {
        let store: std::sync::Arc<dyn meerkat_tools::builtin::TaskStore> =
            std::sync::Arc::new(meerkat_tools::builtin::MemoryTaskStore::new());
        let tools: [Box<dyn BuiltinTool>; 3] = [
            Box::new(meerkat_tools::builtin::tasks::TaskCreateTool::new(
                std::sync::Arc::clone(&store),
            )),
            Box::new(meerkat_tools::builtin::tasks::TaskUpdateTool::new(
                std::sync::Arc::clone(&store),
            )),
            Box::new(meerkat_tools::builtin::tasks::TaskListTool::new(store)),
        ];
        for tool in tools {
            let def = tool.def();
            let rewrite = rewrite_of(&def, BackgroundJobs::Offered).unwrap();
            let required = def.input_schema["required"].to_string();
            for field in rewrite.dropped {
                assert!(
                    def.input_schema["properties"].get(*field).is_some(),
                    "{field}"
                );
                assert!(!required.contains(&format!("\"{field}\"")), "{field}");
            }
            let sent = sent(&def);
            assert!(sent.description.contains("checklist"), "{}", sent.name);
            for field in rewrite.dropped {
                assert!(sent.input_schema["properties"].get(*field).is_none());
            }
        }
    }

    /// Every rewrite names a tool once, and every field it describes or
    /// drops once.
    #[test]
    fn every_tool_is_rewritten_once() {
        let mut seen = std::collections::BTreeSet::new();
        for rewrite in REWRITES {
            assert!(seen.insert(rewrite.tool), "{}", rewrite.tool);
            assert!(pin(rewrite.tool).is_some(), "{} has no pin", rewrite.tool);
            for (field, _) in rewrite.fields {
                assert!(!rewrite.dropped.contains(field), "{field}");
            }
        }
    }
}
