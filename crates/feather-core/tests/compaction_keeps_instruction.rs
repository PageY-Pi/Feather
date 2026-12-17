//! Does compaction keep the user instruction that opened the work it summarizes?
//!
//! The scenario is a long task: one user request, then dozens of tool round trips
//! big enough that the keep budget cannot hold them. If the cut walks past the
//! opening instruction, that instruction is folded into the summary — and the
//! summary's own "Next Steps" section becomes the only statement of what to do.
//! The model then continues from the summary's plan instead of the user's request,
//! which is the reported symptom: a summary of earlier turns read as the task.
//!
//! These tests assert on the *installed* context, because that is what the model
//! sees. A unit test on the cut index would pass even if the instruction were
//! dropped while building the new list.

use feather_core::compaction::{self, CompactionSettings};
use feather_core::message::{ContentBlock, Message};

/// One user instruction, then `rounds` tool round trips with fat results.
fn long_task(instruction: &str, rounds: usize, payload: usize) -> Vec<Message> {
    let mut messages = vec![Message::user_text(instruction.to_string())];
    for n in 0..rounds {
        messages.push(Message::assistant(
            vec![ContentBlock::ToolCall(feather_core::message::ToolCall {
                id: format!("call-{n}"),
                name: "bash".into(),
                arguments: serde_json::json!({"command": format!("step {n}")}),
            })],
            "m",
            feather_core::message::Api::Faux,
            feather_core::message::Usage::default(),
            feather_core::message::StopReason::ToolUse,
        ));
        messages.push(Message::tool_result(
            format!("call-{n}"),
            "bash",
            "x".repeat(payload),
            false,
        ));
    }
    messages
}

fn installed(messages: &[Message], summary: &str, keep: u64) -> Vec<Message> {
    let settings = CompactionSettings {
        keep_recent_tokens: keep,
        ..CompactionSettings::default()
    };
    // The same two steps `Agent::compact` runs, so this covers the real path.
    let cut = compaction::plan_cut_budget(messages, settings.keep_recent_tokens);
    // A budget generous enough that the move is affordable: these tests are about the
    // instruction surviving, not about the budget cutting the rescue short (that has
    // its own test).
    let cut = compaction::protect_opening_instruction(messages, cut, u64::MAX);
    let mut kept = compaction::without_thinking(&messages[cut..]);
    compaction::shrink_kept_span(&mut kept, &settings);
    compaction::compacted_context(
        compaction::summary_message(summary, &[], &[], compaction::FoldedRange::default()),
        kept,
    )
}

/// The instruction that opened the summarized work must survive the rewrite.
///
/// Without this, everything the user asked for exists only as the summarizer's
/// paraphrase — and a paraphrase is where "Goal" and "Next Steps" become
/// something the model can mistake for a fresh instruction.
#[test]
fn the_instruction_that_opened_the_summarized_work_is_kept_verbatim() {
    let instruction = "Rewrite chapter 5 of the thesis and keep every citation intact";
    let messages = long_task(instruction, 40, 4_000);
    // A keep budget far smaller than the work it summarizes: this is the shape
    // that made the cut walk past the instruction.
    let out = installed(&messages, "## Goal\nDo the thesis work", 2_000);

    let visible: Vec<String> = out.iter().map(|m| m.text()).collect();
    assert!(
        visible.iter().any(|t| t.contains(instruction)),
        "the user's instruction must remain in the installed context verbatim; \
         everything the model can act on was:\n{}",
        visible
            .iter()
            .map(|t| t.chars().take(160).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n---\n")
    );
}

/// And it must be kept even when the kept span already starts on a tool result,
/// which is the ordinary shape of a long tool loop.
#[test]
fn the_instruction_survives_even_when_the_kept_span_starts_mid_loop() {
    let instruction = "Fix the parser until all golden tests pass";
    let messages = long_task(instruction, 60, 6_000);
    let out = installed(&messages, "## Next Steps\n1. Run the benchmark", 1_500);

    assert!(
        out.iter().any(|m| m.text().contains(instruction)),
        "instruction lost with a large mid-loop kept span"
    );
}

/// Control: a summary must still be recognized as a summary after the fix, and
/// must not itself be treated as the live instruction.
#[test]
fn the_summary_is_still_labelled_as_history() {
    let out = installed(&[Message::user_text("do it")], "## Goal\nsomething", 2_000);
    let first = out.first().expect("summary installed first");
    assert!(compaction::is_compaction_summary(&first.text()));
    assert!(first.text().contains(compaction::SUMMARY_OPEN));
}
