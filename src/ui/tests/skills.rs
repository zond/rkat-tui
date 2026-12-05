//! Skills called as slash commands (`/name args`): the look-up when the
//! line is sent, the message, what wins, what is refused, and the `/`
//! menu's skill rows.

use super::*;
use crate::bootstrap::skills::CallableSkill;
use crate::bootstrap::skills::call as skill_call;
use crate::bootstrap::skills::mirror::Invocation;

fn skill(name: &str, source: &str, user: bool) -> CallableSkill {
    CallableSkill {
        name: name.into(),
        source: source.into(),
        description: format!("{name} of {source}"),
        invocation: Invocation {
            model: true,
            user,
            argument_hint: None,
        },
    }
}

/// The generation of the skills listing `fx` asks for.
fn asked(fx: &[Effect]) -> u64 {
    fx.iter()
        .find_map(|effect| match effect {
            Effect::ListSkills { generation } => Some(*generation),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no skills listing asked for: {fx:?}"))
}

/// Answer the listing `fx` asks for with `skills`.
fn answer(app: &mut App, fx: &[Effect], skills: Vec<CallableSkill>) -> Vec<Effect> {
    app.update(Msg::Skills {
        generation: asked(fx),
        skills: Ok(skills),
    })
}

/// `/name args` of a listed skill: looked up when sent, then one user
/// message naming the skill with the arguments verbatim; the transcript
/// shows what was typed.
#[test]
fn a_skill_call_sends_its_message_and_shows_what_was_typed() {
    let mut app = App::new(StatusInfo::default());
    let fx = submit(&mut app, "/pdf-tools fill  form.pdf");
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::StartTurn(_))),
        "{fx:?}"
    );
    let fx = answer(&mut app, &fx, vec![skill("pdf-tools", "user", true)]);
    let message = skill_call::message("pdf-tools", None, "fill  form.pdf");
    assert_eq!(fx, vec![Effect::StartTurn(message.clone())]);
    assert!(message.contains("skill_read"), "{message}");
    assert!(message.ends_with("---\nfill  form.pdf\n---"), "{message}");
    assert_eq!(
        app.transcript.blocks().last(),
        Some(&user("/pdf-tools fill  form.pdf"))
    );
    // Restored from the stored conversation, the same.
    let restored = transcript::blocks_from_messages(&[meerkat_core::Message::User(
        meerkat_core::UserMessage::text(message),
    )]);
    assert_eq!(restored, vec![user("/pdf-tools fill  form.pdf")]);
}

/// Two sources share the name: the first one's, named by its source.
#[test]
fn a_shared_name_names_the_first_source() {
    let mut app = App::new(StatusInfo::default());
    let fx = submit(&mut app, "/review");
    let fx = answer(
        &mut app,
        &fx,
        vec![
            skill("review", "user", true),
            skill("review", "project-claude", true),
        ],
    );
    assert_eq!(
        fx,
        vec![Effect::StartTurn(skill_call::message(
            "review",
            Some("user"),
            ""
        ))]
    );
}

/// A built-in command wins over a skill of its name: no look-up at all.
#[test]
fn a_built_in_command_wins_over_a_skill_of_its_name() {
    let mut app = App::new(StatusInfo::default());
    let fx = submit(&mut app, "/help");
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::ListSkills { .. })),
        "{fx:?}"
    );
    assert!(matches!(app.modal, Some(Modal::Help(_))));
}

/// Neither a command nor a skill: the unknown command's warning, as
/// before; a name no skill can have is said at once.
#[test]
fn an_unknown_name_stays_an_unknown_command() {
    let mut app = App::new(StatusInfo::default());
    let fx = submit(&mut app, "/frob now");
    assert!(answer(&mut app, &fx, vec![skill("other", "user", true)]).is_empty());
    assert_eq!(
        last_notice(&app),
        Some((
            NoticeLevel::Warn,
            "unknown command /frob (try /help)".into()
        ))
    );
    let fx = submit(&mut app, "/Frob");
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::ListSkills { .. })),
        "{fx:?}"
    );
    assert_eq!(
        last_notice(&app),
        Some((
            NoticeLevel::Warn,
            "unknown command /Frob (try /help)".into()
        ))
    );
    // The skills could not be listed: said with the warning.
    let fx = submit(&mut app, "/frob");
    app.update(Msg::Skills {
        generation: asked(&fx),
        skills: Err("not attached".into()),
    });
    assert_eq!(
        last_notice(&app),
        Some((
            NoticeLevel::Warn,
            "unknown command /frob (try /help) (the skills could not be listed: not attached)"
                .into()
        ))
    );
}

/// `user-invocable: false`: refused with a plain message, nothing sent.
#[test]
fn a_skill_only_the_agent_may_start_is_refused() {
    let mut app = App::new(StatusInfo::default());
    let fx = submit(&mut app, "/internal x");
    assert!(answer(&mut app, &fx, vec![skill("internal", "user", false)]).is_empty());
    assert_eq!(
        last_notice(&app),
        Some((NoticeLevel::Warn, skill_call::agent_only("internal")))
    );
    assert!(!app.is_running());
}

/// During a turn a skill call goes as a typed message does: steered into
/// the run, its placeholder showing what was typed; ↑ takes it back as
/// typed.
#[test]
fn a_skill_call_during_a_turn_is_steered_as_typed_messages_are() {
    let mut app = running_app();
    let fx = submit(&mut app, "/pdf-tools a b");
    let fx = answer(&mut app, &fx, vec![skill("pdf-tools", "user", true)]);
    let message = skill_call::message("pdf-tools", None, "a b");
    assert_eq!(fx, vec![steer(1, &message)]);
    assert_eq!(
        app.transcript.blocks().last(),
        Some(&queued_block(1, "/pdf-tools a b", QueuedLabel::Queued))
    );
    app.update(ack(1, Ok(())));
    assert_eq!(app.update(key(KeyCode::Up)), vec![Effect::RecallQueued]);
    app.update(Msg::Recalled {
        recalled: vec![PendingId(1)],
        errors: Vec::new(),
    });
    assert_eq!(app.input.text(), "/pdf-tools a b");
}

/// A line sent while the look-up is under way goes after the call, in
/// the order typed.
#[test]
fn a_line_sent_during_the_look_up_goes_after_the_call() {
    let mut app = App::new(StatusInfo::default());
    let call = submit(&mut app, "/pdf-tools a");
    assert!(submit(&mut app, "and then this").is_empty());
    let fx = answer(&mut app, &call, vec![skill("pdf-tools", "user", true)]);
    assert_eq!(
        fx,
        vec![
            Effect::StartTurn(skill_call::message("pdf-tools", None, "a")),
            steer(1, "and then this"),
        ]
    );
}

/// The `/` menu asks for the skills when it opens and shows them after
/// the commands once they come.
#[test]
fn the_menu_offers_the_skills_after_the_commands() {
    let mut app = App::new(StatusInfo::default());
    let fx = app.update(key(KeyCode::Char('/')));
    let generation = asked(&fx);
    for c in "pd".chars() {
        assert!(
            !app.update(key(KeyCode::Char(c)))
                .iter()
                .any(|e| matches!(e, Effect::ListSkills { .. })),
            "asked once while the menu is open"
        );
    }
    assert!(app.menu().is_none());
    app.update(Msg::Skills {
        generation,
        skills: Ok(vec![
            skill("pdf-tools", "user", true),
            skill("pdf-hidden", "user", false),
        ]),
    });
    assert_eq!(menu_rows(&app), ["/pdf-tools"]);
    let menu = app.menu().unwrap();
    assert!(menu.items[0].detail.starts_with(complete::SKILL_MARK));
    // Closed and opened again: asked again.
    app.update(key(KeyCode::Char(' ')));
    assert!(app.menu().is_none());
    app.update(key(KeyCode::Backspace));
    assert!(menu_rows(&app).is_empty(), "the skills were dropped");
}
