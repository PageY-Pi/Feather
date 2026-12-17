//! Does the work done after a mid-request compaction survive a reopen?
//!
//! Compaction rewrites the live context in the middle of a user request and must
//! make that rewrite durable at once: a crash-resume reloads `current_turn`, and a
//! snapshot from before the fold brings the folded messages back.
//!
//! That snapshot is not the end of the request, though. When the compaction
//! commit was taken for the request's own snapshot, the end of the request found
//! its snapshot already written and wrote nothing: `current_turn` stayed frozen
//! at the moment of compaction. On the real session that meant reopening a day
//! later restored the context as it stood at the fold — every hour of work done
//! after it was gone from the model's view, the task list showed work it could
//! not remember doing, and it set off to redo an earlier request.

use feather_core::agent::{Agent, AgentConfig, ProviderRef};
use feather_core::compaction::CompactionSettings;
use feather_core::message::{Api, ContentBlock, Message, StopReason, ToolCall, Usage};
use feather_core::provider::faux::{FauxProvider, FauxScript};
use feather_core::session::Session;
use feather_core::tool::ToolRegistry;
use std::sync::Arc;

fn temp_root(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "feather-compaction-snapshot-{tag}-{}-{}",
        std::process::id(),
        feather_core::provider::gen_id("t")
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn answer(text: &str) -> Message {
    Message::assistant(
        vec![ContentBlock::Text { text: text.into() }],
        "faux",
        Api::Faux,
        Usage::default(),
        StopReason::Stop,
    )
}

fn tool_call(n: usize) -> Message {
    Message::assistant(
        vec![ContentBlock::ToolCall(ToolCall {
            id: format!("c{n}"),
            name: "bash".into(),
            arguments: serde_json::json!({"command": "echo hi"}),
        })],
        "faux",
        Api::Faux,
        Usage::default(),
        StopReason::ToolUse,
    )
}

#[tokio::test]
async fn work_done_after_a_mid_request_compaction_survives_a_reopen() {
    let root = temp_root("mid-request");
    let home = root.join("home");
    let mut session = Session::new(&home, &root).unwrap();

    // A finished earlier request, so the compaction below is not the first
    // instruction boundary in the store.
    session.push(Message::user_text("earlier request")).unwrap();
    session.push(answer("earlier answer")).unwrap();
    session.commit_instruction().unwrap();

    // The request in flight: one user message, then a tool loop big enough for
    // compaction to fold, then the first half of the answer.
    session
        .push(Message::user_text("REWRITE THE WHOLE THESIS"))
        .unwrap();
    for n in 0..8 {
        session.push(tool_call(n)).unwrap();
        session
            .push(Message::tool_result(
                format!("c{n}"),
                "bash",
                "x".repeat(3_000),
                false,
            ))
            .unwrap();
        // What the tool loop does after every assistant message.
        session.commit_turn().unwrap();
    }
    session.push(answer("FIRST PART DONE")).unwrap();
    session.commit_turn().unwrap();

    let config = AgentConfig {
        model: "faux".into(),
        api: Api::Faux,
        system_prompt: "test".into(),
        max_tokens: 1024,
        temperature: None,
        context_window: 100_000,
        thinking_level: None,
        compaction: CompactionSettings {
            reserve_tokens: 100,
            keep_recent_tokens: 1,
            ..Default::default()
        },
        compaction_model: None,
        tools: vec![].into(),
    };
    let mut agent = Agent::new(
        config,
        session,
        Arc::new(ToolRegistry::new()),
        ProviderRef::Faux(FauxProvider::new(
            FauxScript::new().with_text("short summary"),
        )),
        None,
    );
    let saved = agent.compact("manual").await.unwrap();
    assert!(saved > 0, "compaction must rewrite the context");
    // The fold is not the request's rewind entry: the menu must not offer the
    // request it is still answering, and the boundary list must stay untouched.
    let boundaries = agent
        .session()
        .snapshots()
        .expect("durable session")
        .instruction_turns()
        .unwrap();
    assert_eq!(
        boundaries,
        vec![1],
        "a mid-request fold must record no rewind boundary; boundaries: {boundaries:?}"
    );
    // The request is not over: the answer the user is waiting for comes after
    // the compaction.
    agent
        .session_mut()
        .push(answer("WORK DONE AFTER COMPACTION"))
        .unwrap();
    agent.session_mut().commit_turn().unwrap();
    // ...and this is the request ending, as `run()` does on its way out.
    agent.session_mut().commit_instruction().unwrap();
    let dir = agent.session().dir().to_path_buf();
    drop(agent);

    let reopened = Session::open(&dir, &home).unwrap();
    let texts: Vec<String> = reopened.messages().iter().map(|m| m.text()).collect();
    assert!(
        reopened
            .messages()
            .iter()
            .any(|m| m.text() == "WORK DONE AFTER COMPACTION"),
        "reopening must restore the context as the request left it, not as the \
         compaction found it; got {texts:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The compaction snapshot must still be durable on its own: a resume between
/// the fold and the end of the request must load the folded context, never the
/// pre-compaction one with the folded messages back.
#[tokio::test]
async fn the_compaction_snapshot_is_durable_before_the_request_ends() {
    let root = temp_root("crash-after-fold");
    let home = root.join("home");
    let mut session = Session::new(&home, &root).unwrap();
    session
        .push(Message::user_text("REWRITE THE WHOLE THESIS"))
        .unwrap();
    for n in 0..8 {
        session.push(tool_call(n)).unwrap();
        session
            .push(Message::tool_result(
                format!("c{n}"),
                "bash",
                "x".repeat(3_000),
                false,
            ))
            .unwrap();
        session.commit_turn().unwrap();
    }
    session.push(answer("FIRST PART DONE")).unwrap();
    session.commit_turn().unwrap();

    let config = AgentConfig {
        model: "faux".into(),
        api: Api::Faux,
        system_prompt: "test".into(),
        max_tokens: 1024,
        temperature: None,
        context_window: 100_000,
        thinking_level: None,
        compaction: CompactionSettings {
            reserve_tokens: 100,
            keep_recent_tokens: 1,
            ..Default::default()
        },
        compaction_model: None,
        tools: vec![].into(),
    };
    let mut agent = Agent::new(
        config,
        session,
        Arc::new(ToolRegistry::new()),
        ProviderRef::Faux(FauxProvider::new(
            FauxScript::new().with_text("short summary"),
        )),
        None,
    );
    assert!(agent.compact("manual").await.unwrap() > 0);
    let dir = agent.session().dir().to_path_buf();
    let live_len = agent.session().messages().len();
    drop(agent);

    let reopened = Session::open(&dir, &home).unwrap();
    assert_eq!(
        reopened.messages().len(),
        live_len,
        "a resume right after the fold must load the folded context"
    );
    assert!(
        reopened.messages()[0].text().contains("short summary"),
        "the summary leads the restored context, not the pre-compaction messages"
    );
    let _ = std::fs::remove_dir_all(&root);
}
