//! Does a mid-conversation compaction keep the instruction the user just gave?
//!
//! The reported failure: the user asked for chapters 1.4/1.5, then typed
//! "continue"; the model carried on with 3.4/3.5 instead. The model's own account
//! is that its context held a summary plus "the last few turns after the
//! summary", and those turns were about 3.4/3.5.
//!
//! Those two statements are only compatible if compaction cut the kept span
//! *after* the user's newest instruction, leaving the model with an older
//! instruction as the last user message it could see. `prompt_message_prepared`
//! pushes the prompt and only then calls `run_inner`, which compacts on the
//! threshold — so at cut time the newest message in the list IS the prompt the
//! user just typed.
//!
//! These tests pin the selection rule (`plan_cut_budget`, what `compact` uses
//! when room is tight) against exactly that shape.

use feather_core::{
    compaction::{plan_cut_budget, plan_cut_without_thinking, serialize_messages},
    message::Message,
};

/// The shape of the reported session: long completed work on 3.4/3.5, then a
/// short instruction the user just typed.
fn conversation() -> Vec<Message> {
    let mut messages = vec![Message::user_text("older request about chapter 3.4")];
    for n in 0..40 {
        messages.push(Message::assistant(
            vec![feather_core::message::ContentBlock::Text {
                text: format!(
                    "Polished 3.5 sentence {n}: {}",
                    "this is a long paragraph of chapter three prose ".repeat(30)
                ),
            }],
            "fixture",
            feather_core::message::Api::Faux,
            Default::default(),
            feather_core::message::StopReason::Stop,
        ));
    }
    messages.push(Message::user_text("continue"));
    messages
}

#[test]
fn the_newest_instruction_stays_inside_the_kept_span() {
    let messages = conversation();
    let newest = messages.len() - 1;
    // A small keep budget: the situation that makes the budget cut win.
    let cut = plan_cut_budget(&messages, 2_000);
    assert!(
        cut <= newest,
        "cut {cut} must not be past the newest message {newest}"
    );
    assert!(
        messages[cut..].iter().any(|m| m.text_cow() == "continue"),
        "the instruction the user just typed must survive the cut; the kept span \
         covers {}..{} and ends on {:?}",
        cut,
        messages.len(),
        messages.last().map(|m| m.text_cow().into_owned())
    );
}

/// The summary source material must carry the *plan* the newest instruction
/// continues, because the kept span only holds a few rows of it.
///
/// The reported failure is not "the instruction was cut" — it is that the model
/// saw a summary plus a few turns of 3.4/3.5 work and read "continue" as "keep
/// going with 3.5", although the instruction it was continuing was about
/// 1.4/1.5. Whatever the summary says about unfinished work is therefore the
/// only thing that can anchor a bare "continue".
#[test]
fn the_summary_source_carries_the_work_the_newest_instruction_continues() {
    let messages = conversation();
    let cut = plan_cut_budget(&messages, 2_000);
    let serialized = serialize_messages(messages[..cut].iter(), 4_000);
    assert!(
        serialized.contains("3.4"),
        "the summarized prefix must describe the work in progress, or a bare \
         'continue' has nothing to continue"
    );
}

/// Display-first selection (`plan_cut_without_thinking`) is the other candidate
/// `compaction_cut` picks between. Same guarantee must hold.
#[test]
fn the_display_first_cut_also_keeps_the_newest_instruction() {
    let messages = conversation();
    let cut = plan_cut_without_thinking(&messages, 2_000);
    assert!(
        cut <= messages.len() - 1,
        "display-first cut {cut} is past the newest message"
    );
    assert!(
        messages[cut..].iter().any(|m| m.text_cow() == "continue"),
        "display-first kept span {}..{} dropped the newest instruction",
        cut,
        messages.len()
    );
}
