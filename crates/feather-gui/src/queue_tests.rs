use super::*;
use feather_core::{
    agent::{AgentConfig, ProviderRef},
    compaction::CompactionSettings,
    message::{Api, ContentBlock, Message, Usage},
    provider::faux::{FauxProvider, FauxScript},
    tool::{AgentTool, BoxFut, ToolOutcome, ToolRegistry},
    Session,
};
struct Gate(tokio::sync::watch::Sender<bool>);
impl AgentTool for Gate {
    fn name(&self) -> &'static str {
        "gate"
    }
    fn description(&self) -> &'static str {
        "gate"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    fn execute<'a>(
        &'a self,
        _: serde_json::Value,
        _: tokio::sync::watch::Receiver<bool>,
    ) -> BoxFut<'a> {
        let mut rx = self.0.subscribe();
        Box::pin(async move {
            while !*rx.borrow() {
                rx.changed().await.unwrap();
            }
            ToolOutcome::ok("released")
        })
    }
}
fn make_agent(tools: ToolRegistry, script: FauxScript) -> Agent {
    let defs = tools.defs();
    Agent::new(
        AgentConfig {
            model: "test".into(),
            api: Api::Faux,
            system_prompt: "test".into(),
            max_tokens: 1000,
            temperature: None,
            context_window: 200000,
            thinking_level: None,
            compaction: Default::default(),
            compaction_model: None,
            tools: defs.into(),
        },
        Session::memory(std::path::Path::new("fixture"), "queue-test"),
        Arc::new(tools),
        ProviderRef::Faux(FauxProvider::new(script)),
        None,
    )
}
fn wait_events(app: &mut FeatherApp, predicate: impl Fn(&FeatherApp) -> bool) {
    let started = std::time::Instant::now();
    loop {
        app.drain_events();
        if predicate(app) {
            break;
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}
#[test]
fn queued_prompt_waits_for_final_and_only_task_completion_marks_idle() {
    let mut app = crate::tests::fixture();
    let (open, _) = tokio::sync::watch::channel(false);
    let mut tools = ToolRegistry::new();
    tools.add(Arc::new(Gate(open.clone())));
    let agent = make_agent(
        tools,
        FauxScript::new()
            .with_tool("gate", serde_json::json!({}))
            .with_text("CURRENT FINAL")
            .with_text("FOLLOW FINAL"),
    );
    app.input_queue = agent.input_queue();
    app.abort_tx = agent.abort_sender();
    app.agent = Some(Arc::new(tokio::sync::Mutex::new(agent)));
    app.input = "initial".into();
    app.submit();
    wait_events(&mut app, |app| {
        app.rows.iter().any(|r| r.kind == RowKind::Tool)
    });
    app.input = "next task".into();
    app.submit();
    assert!(app.running);
    assert_eq!(app.queued_hint, 1);
    assert!(!app.rows.iter().any(|r| r.text == "next task"));
    open.send(true).unwrap();
    wait_events(&mut app, |app| !app.running);
    let messages: Vec<_> = app
        .rows
        .iter()
        .filter(|r| matches!(r.kind, RowKind::User | RowKind::Assistant))
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(
        messages,
        vec!["initial", "CURRENT FINAL", "next task", "FOLLOW FINAL"]
    );
    assert_eq!(app.queued_hint, 0);
    let result = RunResult {
        stop_reason: StopReason::Stop,
        turns: 1,
        usage: Default::default(),
        final_text: "done".into(),
    };
    app.running = true;
    app.on_agent_event(AgentEvent::RunEnd(result));
    assert!(
        app.running,
        "RunEnd isn't completion of the queued prompt future"
    );
}
#[test]
fn late_follow_up_at_completion_is_not_stranded_or_added_without_request() {
    let mut app = crate::tests::fixture();
    let agent = make_agent(
        ToolRegistry::new(),
        FauxScript::new().with_text("LATE FINAL"),
    );
    app.input_queue = agent.input_queue();
    app.agent = Some(Arc::new(tokio::sync::Mutex::new(agent)));
    app.running = true;
    app.input = "late task".into();
    app.submit();
    let result = RunResult {
        stop_reason: StopReason::Stop,
        turns: 1,
        usage: Default::default(),
        final_text: "prior final".into(),
    };
    app.rows
        .insert(0, ChatRow::new(RowKind::Assistant, "prior final"));
    app.ev_tx.send(UiEvent::RunDone(Ok(result))).unwrap();
    app.drain_events();
    wait_events(&mut app, |a| !a.running);
    assert!(app.rows.iter().any(|r| r.text == "LATE FINAL"));
    assert!(app.input_queue.snapshot().1.is_empty());
}

#[test]
fn abort_between_acceptance_and_first_poll_is_not_reset() {
    let mut app = crate::tests::fixture();
    let agent = make_agent(
        ToolRegistry::new(),
        FauxScript::new().with_text("MUST NOT RUN"),
    );
    app.input_queue = agent.input_queue();
    app.abort_tx = agent.abort_sender();
    let agent = Arc::new(tokio::sync::Mutex::new(agent));
    app.agent = Some(agent.clone());
    let lock = app.rt.block_on(agent.lock());
    app.input = "cancel immediately".into();
    app.submit();
    app.abort();
    drop(lock);
    wait_events(&mut app, |app| !app.running);
    assert_eq!(app.last_stop, Some(StopReason::Aborted));
    assert!(!app.rows.iter().any(|r| r.text == "MUST NOT RUN"));
}

#[test]
fn auto_compaction_preserves_plain_text_rows_without_summary_leaks() {
    let mut session = Session::memory(std::path::Path::new("fixture"), "debug-compact");
    let big = "x".repeat(8000);
    session.push(Message::user_text("first question")).unwrap();
    session
        .push(Message::assistant(
            vec![ContentBlock::Text { text: big.clone() }],
            "test",
            Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ))
        .unwrap();
    session.push(Message::user_text("second question")).unwrap();
    session
        .push(Message::assistant(
            vec![ContentBlock::Text { text: big.clone() }],
            "test",
            Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ))
        .unwrap();
    session
        .push(Message::assistant(
            vec![ContentBlock::Text {
                text: "PRIOR FINAL".into(),
            }],
            "test",
            Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ))
        .unwrap();
    let script = FauxScript::new()
        .with_text("SUMMARYMARKER should never show")
        .with_text("NEW FINAL");
    let agent = make_agent_seeded(session, 1000, 1, script);
    let mut app = crate::tests::fixture();
    app.input_queue = agent.input_queue();
    app.abort_tx = agent.abort_sender();
    app.rows
        .push(ChatRow::new(RowKind::Assistant, "PRIOR FINAL"));
    app.agent = Some(Arc::new(tokio::sync::Mutex::new(agent)));
    app.input = "new question".into();
    app.submit();
    wait_events(&mut app, |app| !app.running);
    assert_eq!(
        app.rows
            .iter()
            .filter(|r| r.kind == RowKind::Assistant && r.text == "PRIOR FINAL")
            .count(),
        1
    );
    assert_eq!(
        app.rows
            .iter()
            .filter(|r| r.kind == RowKind::Assistant && r.text == "NEW FINAL")
            .count(),
        1
    );
    assert!(!app
        .rows
        .iter()
        .any(|r| r.text.contains("SUMMARYMARKER") || r.streaming));
    assert!(app.rows.iter().any(|r| r.kind == RowKind::Notice
        && r.text.starts_with("Context compacted")
        && !r.text.contains("· 0 characters")));
}

fn make_agent_seeded(
    session: Session,
    context_window: u64,
    keep_recent_tokens: u64,
    script: FauxScript,
) -> Agent {
    let tools = ToolRegistry::new();
    let defs = tools.defs();
    Agent::new(
        AgentConfig {
            model: "test".into(),
            api: Api::Faux,
            system_prompt: "test".into(),
            max_tokens: 1000,
            temperature: None,
            context_window,
            thinking_level: None,
            compaction: CompactionSettings {
                enabled: true,
                reserve_tokens: 100,
                keep_recent_tokens,
                summary_tool_result_budget: 2000,
                kept_tool_result_budget: 4000,
                shrink_kept: true,
                keep_last_turns_unshrunk: 1,
            },
            compaction_model: None,
            tools: defs.into(),
        },
        session,
        Arc::new(tools),
        ProviderRef::Faux(FauxProvider::new(script)),
        None,
    )
}

#[test]
fn noop_compaction_does_not_create_refresh_or_replace_last_answer() {
    let agent = make_agent_seeded(
        Session::memory(std::path::Path::new("fixture"), "noop"),
        10_000,
        1,
        FauxScript::new().with_text("ONLY FINAL"),
    );
    let mut app = crate::tests::fixture();
    app.input_queue = agent.input_queue();
    app.abort_tx = agent.abort_sender();
    app.agent = Some(Arc::new(tokio::sync::Mutex::new(agent)));
    app.input = "question ".repeat(1000);
    app.submit();
    wait_events(&mut app, |app| !app.running);
    assert_eq!(
        app.rows
            .iter()
            .filter(|r| r.kind == RowKind::Assistant && r.text == "ONLY FINAL")
            .count(),
        1
    );
    assert!(!app
        .rows
        .iter()
        .any(|r| r.kind == RowKind::Notice || r.streaming));
}

#[test]
fn compaction_notice_is_not_an_answer_and_new_turn_never_reuses_prior_row() {
    let mut app = crate::tests::fixture();
    let mut prior = ChatRow::new(RowKind::Assistant, "PRIOR FINAL");
    prior.streaming = true;
    app.rows.push(prior);
    app.on_agent_event(AgentEvent::CompactionDone {
        tokens_before: 100,
        tokens_after: 100,
        chars_saved: 0,
    });
    assert_eq!(app.rows.len(), 1);
    assert_eq!(app.rows[0].text, "PRIOR FINAL");
    app.on_agent_event(AgentEvent::TurnStart(2));
    app.on_agent_event(AgentEvent::TextDelta("NEW FINAL".into()));
    app.on_agent_event(AgentEvent::AssistantMessage(Message::assistant(
        vec![ContentBlock::Text {
            text: "NEW FINAL".into(),
        }],
        "test",
        Api::Faux,
        Usage::default(),
        StopReason::Stop,
    )));
    assert_eq!(app.rows.len(), 2);
    assert_eq!(app.rows[0].text, "PRIOR FINAL");
    assert_eq!(app.rows[1].text, "NEW FINAL");
    assert!(app.rows.iter().all(|r| !r.streaming));
}

/// A model switch rebuilds the agent, and the inbox lives inside the agent.
/// Losing the queue there is invisible until the user notices their queued
/// prompts never start — which is exactly the reported bug.
#[test]
fn queued_prompts_survive_an_agent_rebuild() {
    let mut app = crate::tests::fixture();
    app.running = true;
    app.input = "follow up please".into();
    app.submit();
    assert_eq!(app.input_queue.pending(), 1);
    assert_eq!(app.queued_hint, 1);

    let agent = make_agent(ToolRegistry::new(), FauxScript::new().with_text("hi"));
    let dir = std::env::temp_dir().join(format!(
        "feather-rebuild-{}-{}",
        std::process::id(),
        feather_core::message::now_millis()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    app.install_agent(agent, Arc::new(feather::tasks::TaskStore::open(&dir)));

    assert_eq!(
        app.input_queue.pending(),
        1,
        "the rebuilt agent must inherit the pending prompt"
    );
    assert_eq!(
        app.queued_hint, 1,
        "the hint must mirror the real inbox, not a stale counter"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run that dies (exhausted quota, for instance) deliberately does not retry,
/// so the queue must stay intact *and* the user must be told why nothing
/// started. Silence here reads as "the app dropped my message".
#[test]
fn a_failed_run_keeps_the_queue_and_reports_it() {
    let mut app = crate::tests::fixture();
    app.running = true;
    app.input = "queued while running".into();
    app.submit();
    assert_eq!(app.queued_hint, 1);

    app.ev_tx
        .send(UiEvent::RunDone(Ok(RunResult {
            stop_reason: StopReason::Error,
            turns: 1,
            usage: Default::default(),
            final_text: String::new(),
        })))
        .unwrap();
    app.drain_events();

    assert!(!app.running);
    assert_eq!(
        app.input_queue.pending(),
        1,
        "a failed run must not consume queued prompts"
    );
    assert!(
        app.rows
            .iter()
            .any(|r| r.text.contains("Kept 1 queued prompt")),
        "rows were {:?}",
        app.rows.iter().map(|r| &r.text).collect::<Vec<_>>()
    );
}

/// The delta-stream-lost handler must rebuild the transcript from the durable
/// audit, never from `Session::messages()`.
///
/// This drives the real `UiEvent::EventsLost` path rather than calling
/// `History::from_session` directly, because the defect was the *source the
/// handler read*: rebuilding from the compacted LLM context replaced the visible
/// history with the summary bubble and dropped the newest turns, while the model
/// kept working on the real context. Reverting the handler to
/// `rows_from_messages(session.messages())` must fail here.
#[test]
fn lost_event_stream_rebuilds_the_transcript_from_the_audit() {
    let home = std::env::temp_dir().join(feather_core::provider::gen_id("ev-lost-gui"));
    let root = home.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let mut session = Session::new(&home, &root).unwrap();
    for n in 0..30 {
        session
            .push(Message::user_text(format!("real prompt {n}")))
            .unwrap();
    }
    session.commit_turn().unwrap();

    // Compact: the live context becomes a single summary message.
    let summary = feather_core::compaction::summary_message(
        "HIDDEN SUMMARY",
        &[],
        &[],
        feather_core::compaction::FoldedRange::default(),
    );
    session.set_messages_for_compaction(vec![summary]);
    session.commit_turn().unwrap();
    assert_eq!(
        session.messages().len(),
        1,
        "live context is the summary only"
    );

    let mut app = crate::tests::fixture();
    let agent = make_agent_seeded(session, 200000, 1000, FauxScript::new().with_text("unused"));
    app.agent = Some(Arc::new(tokio::sync::Mutex::new(agent)));

    // The event the pump sends when the broadcast ring wrapped.
    app.ev_tx.send(UiEvent::EventsLost(7)).unwrap();
    app.drain_events();

    let texts: Vec<&str> = app.rows.iter().map(|r| r.text.as_str()).collect();
    assert!(
        !app.rows.iter().any(|r| r.text.contains("HIDDEN SUMMARY")),
        "the compaction summary must never replace the transcript: {texts:?}"
    );
    assert_eq!(
        app.rows
            .iter()
            .filter(|r| r.kind == RowKind::User && r.text.starts_with("real prompt"))
            .count(),
        30,
        "every audited prompt must be visible after the rebuild: {texts:?}"
    );
    assert!(
        app.rows
            .iter()
            .any(|r| r.text.contains("event stream fell behind")),
        "the user must still be told the stream was lossy: {texts:?}"
    );

    drop(app);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let _ = std::fs::remove_dir_all(home);
}

/// A rebuild must never swallow the turn that is still in flight.
///
/// `push` buffers audit rows in `Session::pending_audit`; only `commit_turn`
/// writes them to redb. `History::from_session` pages that store directly, so a
/// rebuild during an unfinished turn saw only *committed* rows and dropped the
/// live turn entirely - the reported "the last round's input and output were
/// swallowed". The fix reads the session's full raw history, which includes the
/// buffer by contract.
#[test]
fn rebuild_keeps_the_uncommitted_live_turn() {
    let home = std::env::temp_dir().join(feather_core::provider::gen_id("live-turn-keep"));
    let root = home.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let mut session = Session::new(&home, &root).unwrap();

    // Two finished, committed turns.
    session.push(Message::user_text("older question")).unwrap();
    session
        .push(Message::assistant(
            vec![ContentBlock::Text {
                text: "older answer".into(),
            }],
            "fixture",
            Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ))
        .unwrap();
    session.commit_turn().unwrap();

    // The turn in flight: pushed to the live context, NOT committed.
    session.push(Message::user_text("LIVE QUESTION")).unwrap();
    session
        .push(Message::assistant(
            vec![ContentBlock::Text {
                text: "LIVE ANSWER".into(),
            }],
            "fixture",
            Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ))
        .unwrap();

    let mut app = crate::tests::fixture();
    let agent = make_agent_seeded(session, 200000, 1000, FauxScript::new().with_text("unused"));
    app.agent = Some(Arc::new(tokio::sync::Mutex::new(agent)));

    app.ev_tx.send(UiEvent::EventsLost(3)).unwrap();
    app.drain_events();

    let texts: Vec<&str> = app.rows.iter().map(|r| r.text.as_str()).collect();
    assert!(
        texts.iter().any(|t| *t == "LIVE QUESTION"),
        "the in-flight prompt was swallowed: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| *t == "LIVE ANSWER"),
        "the in-flight answer was swallowed: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| *t == "older question"),
        "committed history was lost: {texts:?}"
    );

    drop(app);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let _ = std::fs::remove_dir_all(home);
}

/// The `EventsLost` rebuild must not depend on acquiring the agent lock.
///
/// `drive_prompt` holds `agent.lock()` for the whole life of a prompt, and that
/// is exactly when the broadcast ring wraps — the pump forwards deltas faster
/// than the UI drains them, so `Lagged` is most likely while a run is in flight.
/// A rebuild that requires `try_lock()` therefore fails precisely in the only
/// situation it exists for: the handler pushed a notice and returned, leaving
/// the truncated transcript on screen until the user restarted Feather.
///
/// This pins the fix: the rows queued before the wrap survive, and the notice
/// promises a refresh only if one is actually still going to happen.
#[test]
fn events_lost_rebuild_does_not_need_the_agent_lock() {
    let home = std::env::temp_dir().join(feather_core::provider::gen_id("ev-lost-locked"));
    let root = home.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let mut session = Session::new(&home, &root).unwrap();
    for n in 0..12 {
        session
            .push(Message::user_text(format!("committed {n}")))
            .unwrap();
    }
    session.commit_turn().unwrap();

    let mut app = crate::tests::fixture();
    let agent = make_agent_seeded(session, 200000, 1000, FauxScript::new().with_text("unused"));
    let agent = Arc::new(tokio::sync::Mutex::new(agent));
    // Hold the lock for the whole test, as a live run does.
    let held = agent.clone();
    let guard = held.blocking_lock();
    app.agent = Some(agent);

    app.ev_tx.send(UiEvent::EventsLost(9)).unwrap();
    app.drain_events();

    let texts: Vec<&str> = app.rows.iter().map(|r| r.text.as_str()).collect();
    assert!(
        app.rebuild_pending,
        "a rebuild that cannot take the lock must be queued, not abandoned: {texts:?}"
    );
    assert!(
        !app.rows
            .iter()
            .any(|r| r.text.contains("could not be rebuilt")),
        "a rebuild that is queued, not abandoned, must not claim it failed: {texts:?}"
    );
    assert!(
        app.rows
            .iter()
            .any(|r| r.text.contains("event stream fell behind")),
        "the user must still be told the stream was lossy: {texts:?}"
    );

    // The prompt finishes and drops its guard; the queued rebuild must now run,
    // which is the part the first version never did.
    drop(guard);
    app.running = false;
    assert!(
        app.rebuild_transcript_now(),
        "the retry must succeed once the agent is free"
    );
    let texts: Vec<&str> = app.rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(
        app.rows
            .iter()
            .filter(|r| r.kind == RowKind::User && r.text.starts_with("committed"))
            .count(),
        12,
        "the retry must restore every audited row: {texts:?}"
    );
    assert!(
        !app.rebuild_pending,
        "a completed rebuild clears the request"
    );

    drop(app);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let _ = std::fs::remove_dir_all(home);
}

/// Reasoning must stay attached to the answer it belongs to even when the turn
/// emits a tool call.
///
/// The reported failure is a "Thoughts" header with an empty body while a run
/// is live. `ToolStart` clears `streaming` on every assistant row so the tool
/// card renders below the partial answer; a `ThinkingDelta` that arrives after
/// that cannot find a streaming row and `ensure_streaming_row` pushes a NEW
/// empty one. The reasoning then lands on a row the final message never
/// resolves, and the visible card keeps its header with nothing under it.
///
/// The sequence below is what the provider actually sends: reasoning first,
/// answer text, then a tool call, then more reasoning for the next request.
#[test]
fn reasoning_after_a_tool_call_does_not_strand_an_empty_thoughts_row() {
    use feather_core::agent::AgentEvent;
    use feather_core::message::{ContentBlock, Message, StopReason, ToolCall};

    let mut app = crate::tests::fixture();
    let now = app.now();
    let _ = now;

    app.on_agent_event(AgentEvent::TurnStart(1));
    // The model thinks first and calls a tool without emitting any answer text:
    // this is the ordinary shape of a tool-calling turn on a reasoning model.
    app.on_agent_event(AgentEvent::ThinkingDelta("第一步推理".into()));

    // The model calls a tool: the answer row stops streaming.
    app.on_agent_event(AgentEvent::ToolStart {
        call: ToolCall {
            id: "call-1".into(),
            name: "read".into(),
            arguments: serde_json::json!({ "path": "chap03.tex" }),
        },
    });
    app.on_agent_event(AgentEvent::ToolEnd {
        call: ToolCall {
            id: "call-1".into(),
            name: "read".into(),
            arguments: serde_json::json!({ "path": "chap03.tex" }),
        },
        text: "chapter body".into(),
        is_error: false,
        details: None,
    });

    // Then the next request's reasoning arrives, still before its answer.
    app.on_agent_event(AgentEvent::ThinkingDelta("第二轮推理".into()));
    app.on_agent_event(AgentEvent::TextDelta("现在开始改。".into()));

    let thinking_rows: Vec<&str> = app
        .rows
        .iter()
        .filter(|r| r.kind == RowKind::Assistant && !r.thinking.is_empty())
        .map(|r| r.thinking.as_str())
        .collect();
    assert!(
        !thinking_rows.is_empty(),
        "reasoning must stay on some assistant row: {:#?}",
        app.rows
            .iter()
            .map(|r| (format!("{:?}", r.kind), r.text.clone(), r.thinking.clone()))
            .collect::<Vec<_>>()
    );

    // The reported card: a Thoughts header with no answer text under it. It is
    // what `ToolStart` leaves behind when it stops the answer row from streaming
    // before that row ever received any text.
    let header_only: Vec<(&str, &str)> = app
        .rows
        .iter()
        .filter(|r| {
            r.kind == RowKind::Assistant && r.text.trim().is_empty() && !r.thinking.is_empty()
        })
        .map(|r| (r.text.as_str(), r.thinking.as_str()))
        .collect();
    assert!(
        header_only.is_empty(),
        "an assistant row with reasoning but no answer text renders a Thoughts \
         header over nothing; reasoning was stranded on: {header_only:#?}"
    );

    // The first round's reasoning must not be lost when a later round starts.
    app.on_agent_event(AgentEvent::AssistantMessage(Message::assistant(
        vec![
            ContentBlock::Thinking {
                text: "第一步推理".into(),
                signature: None,
            },
            ContentBlock::Text {
                text: "我先看一下结构。".into(),
            },
        ],
        "fixture",
        Api::Faux,
        Default::default(),
        StopReason::ToolUse,
    )));
    let all_reasoning: String = app
        .rows
        .iter()
        .map(|r| r.thinking.as_str())
        .collect::<Vec<_>>()
        .join("|");
    assert!(
        all_reasoning.contains("第一步推理"),
        "the first round's reasoning disappeared after the message finalized: \
         {all_reasoning:?}"
    );

    drop(app);
}
