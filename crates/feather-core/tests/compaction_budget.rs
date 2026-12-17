//! Compaction must actually hit the keep budget, not merely fit the window.
//!
//! Two bugs produced a rewrite that saved almost nothing and then re-fired every few
//! tool calls, reported as `Context compacted · 279638 → 207098 estimated tokens · 60
//! characters saved` on a real session:
//!
//! 1. The display-first cut walked back to the newest answer's user span without any
//!    budget check (`protect_answer_span || added` short-circuited the cost check), so
//!    in a long tool loop it landed on the conversation's first instruction.
//! 2. `shrink_kept_span` exempted `keep_last_turns_unshrunk` *turns*, and one request
//!    can run dozens of tool calls in a single turn — so every result was exempt and
//!    nothing was ever shrunk.
//!
//! Both are asserted on what is actually installed, since a cut index can look right
//! while the installed span is six times the budget.

use feather_core::compaction::{self, CompactionSettings};
use feather_core::message::{Api, ContentBlock, Message, StopReason, Usage};

fn settings(keep_recent_tokens: u64) -> CompactionSettings {
    CompactionSettings {
        enabled: true,
        keep_recent_tokens,
        kept_tool_result_budget: 4_000,
        keep_last_turns_unshrunk: 2,
        shrink_kept: true,
        ..CompactionSettings::default()
    }
}

fn asst_call(n: usize) -> Message {
    Message::assistant(
        vec![ContentBlock::ToolCall(feather_core::message::ToolCall {
            id: format!("call-{n}"),
            name: "bash".into(),
            arguments: serde_json::json!({"command": format!("step {n}")}),
        })],
        "m",
        Api::Faux,
        Usage::default(),
        StopReason::ToolUse,
    )
}

fn asst_text(text: &str) -> Message {
    Message::assistant(
        vec![ContentBlock::Text { text: text.into() }],
        "m",
        Api::Faux,
        Usage::default(),
        StopReason::Stop,
    )
}

/// A session of several requests, the last of which runs a long tool loop.
///
/// The earlier sections matter: with only one request the display-first cut can
/// legitimately answer "keep everything", which hides the bug instead of exercising it.
/// This is the shape the reported session had — earlier work already folded, then a
/// single request with dozens of tool calls still open.
fn long_task(rounds: usize, payload: usize) -> Vec<Message> {
    let mut messages = vec![Message::user_text("Rewrite chapter 5 of the thesis")];
    for round in 0..3usize {
        messages.push(asst_text(&format!("finished section {round}")));
        messages.push(Message::user_text(format!("now section {round}")));
    }
    for n in 0..rounds {
        messages.push(asst_call(n));
        messages.push(Message::tool_result(
            format!("call-{n}"),
            "bash",
            "x".repeat(payload),
            false,
        ));
    }
    messages.push(asst_text("done"));
    messages
}

fn kept_tokens(messages: &[Message], cut: usize, s: &CompactionSettings) -> u64 {
    let mut kept = compaction::without_thinking(&messages[cut..]);
    compaction::shrink_kept_span(&mut kept, s);
    kept.iter()
        .map(feather_core::tokenizer::estimate_message_tokens_without_thinking)
        .sum()
}

/// The display-first cut must not walk back past its budget just to reach a user
/// message. Reaching it keeps the entire session, which is the re-firing bug.
/// A cut is only usable if the span it keeps fits the budget it enforces.
///
/// `plan_cut_without_thinking` is allowed to return 0 ("keep everything") — that is a
/// legitimate display-first answer, and the caller decides whether to accept it. What
/// must never happen is *accepting* such a cut: that is what installed 124k tokens
/// against a 20k budget on a real session and re-fired a few tool calls later.
#[test]
fn an_accepted_cut_never_keeps_far_more_than_its_budget() {
    let messages = long_task(60, 4_000);
    let s = settings(2_000);
    let protected = compaction::plan_cut_without_thinking(&messages, s.keep_recent_tokens);
    let budget_cut = compaction::plan_cut_budget(&messages, s.keep_recent_tokens);

    // The caller's rule, mirrored: accept display-first only while it fits.
    let protected_kept = kept_tokens(&messages, protected, &s);
    let accepted = if protected > 0 && protected_kept <= s.keep_recent_tokens * 3 {
        protected
    } else {
        budget_cut
    };

    let kept = kept_tokens(&messages, accepted, &s);
    assert!(
        kept <= s.keep_recent_tokens * 3,
        "accepted cut={accepted} keeps {kept} tokens against a {} budget — the rewrite \
         would save almost nothing and re-fire immediately \
         (display-first={protected} kept {protected_kept})",
        s.keep_recent_tokens
    );
}

/// The exact shape the reported session had: an instruction, then a long tool loop with
/// no user message after it.
///
/// Here the display-first cut has no user boundary to snap forward to, so it falls back
/// to "the user message that opened this span" — which is the *first* message. The
/// newest-answer clamp then moves the cut there unconditionally, keeping the whole
/// session. The assertion is on the cut those two steps produce together.
#[test]
fn a_long_tool_loop_does_not_pin_the_cut_to_the_first_instruction() {
    let mut messages = vec![Message::user_text("Rewrite chapter 5 of the thesis")];
    for n in 0..60usize {
        messages.push(asst_call(n));
        messages.push(Message::tool_result(
            format!("call-{n}"),
            "bash",
            "x".repeat(4_000),
            false,
        ));
    }
    // No trailing answer: the loop is still open, which is when compaction fires.
    let s = settings(2_000);
    let cut = compaction::plan_cut_without_thinking(&messages, s.keep_recent_tokens);
    let kept = kept_tokens(&messages, cut, &s);
    assert!(
        kept <= s.keep_recent_tokens * 3,
        "cut={cut} of {} keeps {kept} tokens against a {} budget: the cut was pulled back \
         to the opening instruction, which keeps the whole session and re-fires \
         compaction every few tool calls",
        messages.len(),
        s.keep_recent_tokens
    );
}

/// A single request running many tool calls must still have its old results shrunk.
/// Exempting whole turns looks right on paper and exempts everything in practice.
#[test]
fn one_long_turn_still_gets_its_old_results_shrunk() {
    let mut messages = long_task(40, 6_000);
    let s = settings(2_000);
    let before = compaction::context_characters(&messages);
    let saved = compaction::shrink_kept_span(&mut messages, &s);
    assert!(
        saved > 0,
        "every tool result was exempt because they all belong to one turn: \
         {} characters, nothing shrunk",
        before
    );
    // The newest result must stay intact — that is what the exemption is for.
    let newest = messages
        .iter()
        .rev()
        .find(|m| m.role == feather_core::message::Role::ToolResult)
        .expect("a tool result");
    assert!(
        newest.shrink.is_none(),
        "the newest result is what the caller is watching and must stay whole"
    );
}

/// The exemption itself still has to mean something: with a budget that can hold the
/// newest results, they stay whole.
#[test]
fn the_newest_results_stay_whole_when_the_budget_allows() {
    let mut messages = long_task(10, 200);
    let s = settings(1_000_000);
    let saved = compaction::shrink_kept_span(&mut messages, &s);
    assert_eq!(
        saved, 0,
        "a budget far larger than the span must exempt all of it"
    );
}

/// With the budget spent, everything older than the newest results is shrunk even
/// though it belongs to the same turn.
#[test]
fn the_shrink_exemption_is_capped_by_the_keep_budget() {
    let mut messages = long_task(30, 6_000);
    let s = settings(1_000); // far smaller than the newest results
    let saved = compaction::shrink_kept_span(&mut messages, &s);
    assert!(saved > 0, "the cap must let old results shrink");
    let shrunk = messages
        .iter()
        .filter(|m| m.role == feather_core::message::Role::ToolResult && m.shrink.is_some())
        .count();
    assert!(
        shrunk > 20,
        "only {shrunk} of 30 results were shrunk: the cap is not being applied"
    );
}
