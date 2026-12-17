//! Does the "characters saved" number describe the same thing the token numbers do?
//!
//! The GUI shows all three together: `Context compacted · A → B estimated tokens ·
//! C characters saved`. They must agree about what was removed. If one counts model
//! reasoning and the other does not, a compaction can remove 70k tokens of reasoning
//! and report "60 characters saved" — which reads as a broken compaction and sends
//! the user looking for one.
//!
//! The real numbers this came from: `279638 → 207098 tokens · 60 characters saved`.

use feather_core::compaction;
use feather_core::message::{Api, ContentBlock, Message, StopReason};
use feather_core::tokenizer;

/// A thinking block is huge in characters and, on an API that does not replay
/// reasoning, costs nothing at request time. Both measurements must therefore
/// agree that dropping it saved nothing.
#[test]
fn characters_and_tokens_agree_about_model_reasoning() {
    let with_thinking = Message::assistant(
        vec![
            ContentBlock::Thinking {
                text: "reasoning ".repeat(4_000),
                signature: None,
            },
            ContentBlock::Text {
                text: "the answer".into(),
            },
        ],
        "m",
        Api::OpenaiCompletions,
        Default::default(),
        StopReason::Stop,
    );
    let without = Message::assistant(
        vec![ContentBlock::Text {
            text: "the answer".into(),
        }],
        "m",
        Api::OpenaiCompletions,
        Default::default(),
        StopReason::Stop,
    );

    let chars_with = compaction::request_characters(
        Api::OpenaiCompletions,
        std::slice::from_ref(&with_thinking),
    );
    let chars_without =
        compaction::request_characters(Api::OpenaiCompletions, std::slice::from_ref(&without));
    let tokens_with = tokenizer::estimate_request_input_tokens(
        Api::OpenaiCompletions,
        "",
        std::slice::from_ref(&with_thinking),
        &[],
    );
    let tokens_without = tokenizer::estimate_request_input_tokens(
        Api::OpenaiCompletions,
        "",
        std::slice::from_ref(&without),
        &[],
    );

    // The token estimate skips reasoning on this API...
    assert_eq!(
        tokens_with, tokens_without,
        "reasoning must not be charged on an API that does not replay it"
    );
    // ...so the character count must skip it too, or the two numbers disagree.
    assert_eq!(
        chars_with, chars_without,
        "characters saved counts reasoning that the request never carried: \
         {chars_with} vs {chars_without} — a compaction that drops reasoning reports \
         a saving the token number does not"
    );
}

/// The same must hold for a whole conversation, which is what the numbers describe.
#[test]
fn a_compaction_that_drops_only_reasoning_reports_no_saving() {
    let mut before = Vec::new();
    for n in 0..20 {
        before.push(Message::user_text(format!("request {n}")));
        before.push(Message::assistant(
            vec![
                ContentBlock::Thinking {
                    text: "deliberating ".repeat(2_000),
                    signature: None,
                },
                ContentBlock::Text {
                    text: format!("answer {n}"),
                },
            ],
            "m",
            Api::OpenaiCompletions,
            Default::default(),
            StopReason::Stop,
        ));
    }
    // What the rewrite keeps: the same rows with reasoning stripped.
    let after = compaction::without_thinking(&before);

    let chars_saved =
        compaction::request_characters(Api::OpenaiCompletions, &before).saturating_sub(
            compaction::request_characters(Api::OpenaiCompletions, &after),
        );
    let tokens_before =
        tokenizer::estimate_request_input_tokens(Api::OpenaiCompletions, "", &before, &[]);
    let tokens_after =
        tokenizer::estimate_request_input_tokens(Api::OpenaiCompletions, "", &after, &[]);

    assert_eq!(
        tokens_before, tokens_after,
        "stripping reasoning changes no request token, so the token display must not move"
    );
    assert_eq!(
        chars_saved, 0,
        "and the character display must not claim a saving either"
    );
}

/// On an API that *does* replay reasoning, both must count it.
#[test]
fn characters_and_tokens_agree_about_reasoning_that_is_actually_sent() {
    let with_thinking = Message::assistant(
        vec![
            ContentBlock::Thinking {
                text: "reasoning ".repeat(4_000),
                signature: None,
            },
            ContentBlock::Text {
                text: "answer".into(),
            },
        ],
        "m",
        Api::AnthropicMessages,
        Default::default(),
        StopReason::Stop,
    );
    let without = compaction::without_thinking(std::slice::from_ref(&with_thinking));
    let chars_saved = compaction::request_characters(
        Api::AnthropicMessages,
        std::slice::from_ref(&with_thinking),
    )
    .saturating_sub(compaction::request_characters(
        Api::AnthropicMessages,
        &without,
    ));
    let tokens_saved =
        tokenizer::estimate_request_input_tokens(
            Api::AnthropicMessages,
            "",
            std::slice::from_ref(&with_thinking),
            &[],
        ) - tokenizer::estimate_request_input_tokens(Api::AnthropicMessages, "", &without, &[]);

    assert!(chars_saved > 0, "reasoning is carried here, so it has size");
    assert!(tokens_saved > 0, "and it costs tokens");
}
