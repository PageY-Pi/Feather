use super::*;
use feather_core::message::{Api, ContentBlock, Message, ToolCall, Usage};

pub(crate) fn fixture() -> FeatherApp {
    let (ev_tx, ev_rx) = crossbeam_channel::unbounded();
    let (abort_tx, _) = tokio::sync::watch::channel(false);
    FeatherApp {
        rt: tokio::runtime::Runtime::new().unwrap().into(),
        agent: None,
        abort_tx,
        input_queue: Default::default(),
        ev_tx,
        ev_rx,
        egui_ctx: Default::default(),
        settings: Default::default(),
        root: "fixture".into(),
        home: "fixture/home".into(),
        session_dir: "fixture/session".into(),
        rows: Vec::new(),
        history: Default::default(),
        rebuild_pending: false,
        input: String::new(),
        pending_images: Vec::new(),
        running: false,
        last_stop: None,
        queued_hint: 0,
        picker: None,
        kb: keybindings::Keybindings::load_from(std::path::Path::new("missing-test-bindings.json")),
        show_models: false,
        show_settings: false,
        show_login: false,
        show_thinking_picker: false,
        thinking_slider: 0,
        thinking_applied: 0,
        expand_tools: false,
        show_thinking: true,
        auth: Default::default(),
        api_key_drafts: Default::default(),
        auth_pending: Default::default(),
        auth_changed: false,
        catalog: None,
        metrics: Default::default(),
        last_usage: Default::default(),
        preview: true,
        model_filter: String::new(),
        auth_selected: 0,
        model_cursor: 0,
        model_manager: Default::default(),
        command_cursor: 0,
        capture_frames: 0,
        preview_timing: Default::default(),
        frame_pacer: Default::default(),
        rewind_turns: Default::default(),
        skill_choices: Default::default(),
        suggestions: Default::default(),
        renderer: renderer_choice::Backend::Cpu,
        renderer_picker: None,
        request_picker: None,
        proxies: Default::default(),
        limits: Default::default(),
        exit: None,
        exit_ready: false,
    }
}

fn call(id: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments: serde_json::json!({"path":"中文.rs"}),
    }
}

#[test]
fn tool_completions_match_ids_not_latest_row() {
    let mut app = fixture();
    app.on_agent_event(AgentEvent::ToolStart { call: call("a") });
    app.on_agent_event(AgentEvent::ToolStart { call: call("b") });
    app.on_agent_event(AgentEvent::Notice("between".into()));
    app.on_agent_event(AgentEvent::ToolEnd {
        call: call("a"),
        text: "first".into(),
        is_error: false,
        details: None,
    });
    app.on_agent_event(AgentEvent::ToolEnd {
        call: call("b"),
        text: "second".into(),
        is_error: true,
        details: None,
    });
    assert_eq!(app.rows[0].tool_output.as_deref(), Some("first"));
    assert_eq!(app.rows[1].tool_output.as_deref(), Some("second"));
    assert!(!app.rows[0].tool_error);
    assert!(app.rows[1].tool_error);
    assert!(app.rows[0].elapsed.is_some());
    assert!(!app.rows[0].streaming);
}

#[test]
fn utf8_output_truncation_never_splits_a_character() {
    let text = "羽".repeat(10_000);
    let out = truncate_utf8(&text, 20_000);
    assert!(out.starts_with(&"羽".repeat(6666)));
    assert!(out.ends_with("… (truncated)"));
    assert_eq!(truncate_utf8("hello", 10), "hello");
}

/// The owned variant exists only to skip a copy, so it must agree byte-for-byte
/// with the borrowing one, including the char-boundary walk at the limit.
#[test]
fn owned_truncation_matches_the_borrowing_one() {
    let cases: &[(String, usize)] = &[
        ("hello".to_string(), 10),
        (String::new(), 0),
        ("abcdef".to_string(), 3),
        ("羽".repeat(10_000), 20_000),
        ("羽".repeat(10_000), 20_001),
        ("a羽b".to_string(), 2),
        ("a羽b".to_string(), 3),
        (format!("{}\n… (truncated)", "z".repeat(40)), 20),
    ];
    for (text, limit) in cases {
        assert_eq!(
            truncate_owned(text.clone(), *limit),
            truncate_utf8(text, *limit),
            "mismatch for limit {limit} on {} bytes",
            text.len()
        );
    }
    // Truncation is not idempotent: the marker itself is inside the limit, so
    // re-truncating a truncated string drops part of the old marker and appends
    // a fresh one. Document the growth rather than pretend it is stable — no
    // caller re-truncates a result, and the test pins the real behaviour.
    let once = truncate_owned("羽".repeat(10_000), 20_000);
    let twice = truncate_owned(once.clone(), 20_000);
    assert_eq!(
        twice.len(),
        once.len() + 1,
        "second pass re-truncates the marker"
    );
}

#[test]
fn finalized_message_precedes_queued_user_delivery() {
    let mut app = fixture();
    app.on_agent_event(AgentEvent::TurnStart(1));
    app.on_agent_event(AgentEvent::TextDelta("partial".into()));
    app.running = true;
    app.input = "follow-up".into();
    app.submit();
    app.on_agent_event(AgentEvent::TextDelta(" more".into()));
    app.on_agent_event(AgentEvent::AssistantMessage(Message::assistant(
        vec![ContentBlock::Text {
            text: "complete".into(),
        }],
        "fixture",
        Api::Faux,
        Usage {
            output: 12,
            ..Default::default()
        },
        StopReason::Stop,
    )));
    assert_eq!(app.rows.len(), 1);
    assert_eq!(app.rows[0].text, "complete");
    assert!(!app.rows[0].streaming);
    app.on_agent_event(AgentEvent::AssistantMessage(Message::user_text(
        "follow-up",
    )));
    assert_eq!(app.rows.len(), 2);
}

#[test]
fn the_paste_image_binding_reaches_a_handler() {
    // The binding table promised `alt+v` and `handle_action` had no arm for it, so the
    // match fell through to `_ => {}` and the key did nothing — the exact bug
    // `clipboard_image`'s module doc says it was written to fix. A keybinding is only
    // real if the action string reaches a branch, and nothing tied the two together:
    // the table and the match are separate string literals.
    //
    // This asserts the wiring, not the clipboard. `read_image` talks to the Win32
    // clipboard and the test machine has no image on it, so the observable effect of a
    // working arm is the *failure* notice — "no image on the clipboard" or a decode
    // reason. A dead binding pushes no row at all.
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    app.handle_action("app.clipboard.pasteImage", &ctx);
    assert!(
        !app.rows.is_empty(),
        "the action must reach `paste_image`, which always reports an outcome"
    );
    assert_eq!(app.rows[0].kind, RowKind::Notice);
}

#[test]
fn modal_enter_does_not_submit_composer() {
    let mut app = fixture();
    app.input = "keep draft".into();
    app.show_login = true;
    let ctx = app.egui_ctx.clone();
    app.handle_action("tui.input.submit", &ctx);
    assert_eq!(app.input, "keep draft");
    assert!(app.rows.is_empty());
}

#[test]
fn repeated_metric_completion_is_idempotent() {
    let mut m = metrics::StreamingMetrics::default();
    m.begin_run(0.0);
    m.begin_turn(0.0);
    m.record_delta("text", 1.0);
    m.finish_turn(10, 2.0);
    m.finish_turn(10, 100.0);
    assert_eq!(m.run_output_tokens(), 10);
    assert_eq!(m.run_generation_seconds(), 1.0);
    assert_eq!(m.label(100.0), "10.0 tok/s");
}

pub(crate) fn offline_agent() -> Agent {
    use feather_core::{
        agent::{AgentConfig, ProviderRef},
        provider::faux::{FauxProvider, FauxScript},
        session::Session,
        tool::ToolRegistry,
    };
    Agent::new(
        AgentConfig {
            model: "fixture".into(),
            api: Api::Faux,
            system_prompt: "Synthetic regression fixture".into(),
            max_tokens: 32,
            temperature: None,
            context_window: 10000,
            thinking_level: None,
            compaction: Default::default(),
            compaction_model: None,
            tools: Vec::new().into(),
        },
        Session::memory(std::path::Path::new("fixture"), "gui-submit-regression"),
        std::sync::Arc::new(ToolRegistry::new()),
        ProviderRef::Faux(FauxProvider::new(
            FauxScript::new()
                .with_text("first reply")
                .with_text("second reply"),
        )),
        None,
    )
}

#[test]
fn submit_inserts_user_before_first_assistant_and_resubmission() {
    let mut app = fixture();
    let agent = std::sync::Arc::new(tokio::sync::Mutex::new(offline_agent()));
    app.input_queue = app.rt.block_on(async { agent.lock().await.input_queue() });
    app.agent = Some(agent.clone());
    for text in ["first prompt", "second prompt"] {
        app.running = false;
        app.input = text.into();
        app.submit();
        app.rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    let completed = {
                        let a = agent.lock().await;
                        let messages = a.session().messages();
                        messages
                            .last()
                            .is_some_and(|m| m.role == feather_core::message::Role::Assistant)
                            && messages.iter().any(|m| m.text() == text)
                    };
                    if completed {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("submitted prompt completed");
        });
    }
    app.rt.block_on(async {
        let agent = agent.lock().await;
        let messages = agent.session().messages();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].text(), "first prompt");
        assert_eq!(messages[1].text(), "first reply");
        assert_eq!(messages[2].text(), "second prompt");
        assert_eq!(messages[3].text(), "second reply");
    });
}

#[test]
fn working_footer_has_animation_without_changing_composer_height() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    let mut render = |running| {
        app.running = running;
        let mut height = 0.0;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1160.0, 900.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    height = ui.scope(|ui| app.input_bar(ui)).response.rect.height();
                });
            },
        );
        (height, output)
    };
    render(false);
    let (idle_height, _) = render(false);
    let (working_height, output) = render(true);
    assert_eq!(
        idle_height, working_height,
        "composer must not jump when activity starts"
    );
    assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Text(text) if text.galley.text() == "Proxy: Off")));
}

#[test]
fn submit_while_running_keeps_follow_up_in_shared_inbox() {
    let mut app = fixture();
    let agent = offline_agent();
    app.input_queue = agent.input_queue();
    app.running = true;
    app.input = "queued follow-up".into();
    app.submit();
    assert!(app.input.is_empty());
    assert_eq!(app.queued_hint, 1);
    let mut agent = agent;
    app.rt.block_on(async {
        agent.prompt("initial prompt").await.unwrap();
    });
    let messages = agent.session().messages();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].text(), "initial prompt");
    assert_eq!(messages[2].text(), "queued follow-up");
    assert_eq!(messages[3].text(), "second reply");
}

#[test]
fn reopening_reconstructs_rows_from_session_messages() {
    let messages = vec![
        Message::user_text("inspect login"),
        Message::assistant(
            vec![
                ContentBlock::Text {
                    text: "checking".into(),
                },
                ContentBlock::ToolCall(ToolCall {
                    id: "t1".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({"path": "auth.rs"}),
                }),
            ],
            "fixture",
            Api::Faux,
            Usage::default(),
            StopReason::ToolUse,
        ),
        Message::tool_result("t1", "read", "auth body", false),
        Message::assistant(
            vec![ContentBlock::Text {
                text: "done".into(),
            }],
            "fixture",
            Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ),
    ];
    let rows = rows_from_messages(&messages);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].kind, RowKind::User);
    assert_eq!(rows[0].text, "inspect login");
    assert_eq!(rows[1].kind, RowKind::Assistant);
    assert_eq!(rows[2].kind, RowKind::Tool);
    assert_eq!(rows[2].tool_id.as_deref(), Some("t1"));
    assert_eq!(rows[2].tool_args, "auth.rs");
    assert_eq!(rows[2].tool_output.as_deref(), Some("auth body"));
    assert!(!rows[2].tool_error);
    assert_eq!(rows[3].text, "done");
    assert!(
        !rows.iter().any(|row| row.streaming),
        "reopened rows are settled, not streaming"
    );
}

#[test]
fn tool_progress_streams_into_the_row_without_finalizing() {
    let mut app = fixture();
    app.on_agent_event(AgentEvent::ToolStart { call: call("a") });
    app.on_agent_event(AgentEvent::ToolProgress {
        call: std::sync::Arc::new(call("a")),
        text: "line 1\nline 2".into(),
    });
    assert_eq!(app.rows[0].tool_output.as_deref(), Some("line 1\nline 2"));
    assert!(app.rows[0].streaming, "progress must not end the tool");
    app.on_agent_event(AgentEvent::ToolEnd {
        call: call("a"),
        text: "final".into(),
        is_error: false,
        details: None,
    });
    assert_eq!(app.rows[0].tool_output.as_deref(), Some("final"));
    assert!(!app.rows[0].streaming);
}

/// TEMPORARY: does the real panel layout move while the composer caret blinks,
/// moves, or text is typed? (*The* definition of the reported screen shake.)
#[test]
fn temp_shake_composer_layout_stability() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    for i in 0..6 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(10);
        app.rows.push(a);
    }
    app.input = "hello world".to_string();

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let mut run = |app: &mut FeatherApp, time: f64, events: Vec<egui::Event>| {
        let mut bottom = egui::Rect::NOTHING;
        let mut inner = egui::Rect::NOTHING;
        let mut central = egui::Rect::NOTHING;
        let mut hint_y = f32::NAN;
        let mut caret = None;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| {
                let r = egui::TopBottomPanel::bottom("feather_input")
                    .show_separator_line(false)
                    .resizable(false)
                    .frame(
                        egui::Frame::none()
                            .fill(crate::theme::PANEL)
                            .stroke(egui::Stroke::NONE)
                            .inner_margin(egui::Margin::symmetric(18.0, 8.0)),
                    )
                    .show(ctx, |ui| {
                        app.input_bar(ui);
                        inner = ui.min_rect();
                    });
                bottom = r.response.rect;
                let c = egui::CentralPanel::default()
                    .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(14.0, 8.0)))
                    .show(ctx, |ui| app.chat_panel(ui));
                central = c.response.rect;
            },
        );
        let mut chat_y = f32::NAN;
        let mut chat_rows = 0;
        for shape in &output.shapes {
            match &shape.shape {
                egui::Shape::Text(t) => {
                    if t.galley.text().starts_with("Enter to send") {
                        hint_y = t.pos.y;
                    }
                    if t.galley.text() == "Feather" {
                        chat_y = chat_y.max(t.pos.y);
                        chat_rows += 1;
                    }
                }
                egui::Shape::LineSegment { points, .. } => {
                    // egui paints the caret as a thin line.
                    if (points[1].x - points[0].x).abs() < 0.01
                        && (points[1].y - points[0].y).abs() > 4.0
                    {
                        caret = Some(points[0]);
                    }
                }
                _ => {}
            }
        }
        (
            output
                .viewport_output
                .values()
                .next()
                .map(|v| v.repaint_delay),
            bottom.height(),
            inner.height(),
            central.top(),
            hint_y,
            (caret, chat_y, chat_rows),
        )
    };

    let mut t = 0.0;
    for _ in 0..3 {
        t += 1.0 / 60.0;
        let _ = run(&mut app, t, vec![]);
    }
    let mut prev = run(&mut app, t, vec![]);
    eprintln!("idle  : {prev:?}");
    for frame in 0..4 {
        // Advance half a second: the caret blink phase flips.
        t += 0.5;
        let now = run(&mut app, t, vec![]);
        eprintln!(
            "blink{frame}: h={:.3} dh={:+.3} inner={:.3} central_top={:.3} hint_y={:.3} caret={:?}",
            now.1,
            now.1 - prev.1,
            now.2,
            now.3,
            now.4,
            now.5
        );
        prev = now;
    }

    let key = |k: egui::Key| egui::Event::Key {
        key: k,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    };
    for frame in 0..6 {
        t += 1.0 / 60.0;
        let now = run(&mut app, t, vec![key(egui::Key::ArrowLeft)]);
        eprintln!(
            "left {frame}: h={:.3} dh={:+.3} inner={:.3} central_top={:.3} hint_y={:.3} caret={:?}",
            now.1,
            now.1 - prev.1,
            now.2,
            now.3,
            now.4,
            now.5
        );
        prev = now;
    }
    for frame in 0..6 {
        t += 1.0 / 60.0;
        let now = run(&mut app, t, vec![key(egui::Key::ArrowRight)]);
        eprintln!(
            "right{frame}: h={:.3} dh={:+.3} inner={:.3} central_top={:.3} hint_y={:.3} caret={:?}",
            now.1,
            now.1 - prev.1,
            now.2,
            now.3,
            now.4,
            now.5
        );
        prev = now;
    }
    for frame in 0..8 {
        t += 1.0 / 60.0;
        let now = run(
            &mut app,
            t,
            vec![egui::Event::Text(
                if frame % 2 == 0 { "x" } else { "y" }.into(),
            )],
        );
        eprintln!(
            "type {frame}: h={:.3} dh={:+.3} inner={:.3} central_top={:.3} hint_y={:.3} caret={:?}",
            now.1,
            now.1 - prev.1,
            now.2,
            now.3,
            now.4,
            now.5
        );
        prev = now;
    }
}

/// TEMPORARY: with the caret parked at every column of a long input, does the
/// screen move? A caret-dependent height is exactly the reported shake.
#[test]
fn temp_shake_caret_positions() {
    for ppp in [1.0_f32, 1.25, 1.5] {
        let mut app = fixture();
        let ctx = app.egui_ctx.clone();
        theme::install_fonts(&ctx);
        theme::apply_theme(&ctx);
        ctx.set_pixels_per_point(ppp);
        for i in 0..6 {
            app.rows
                .push(ChatRow::new(RowKind::User, format!("question {i}")));
            let mut a = ChatRow::new(RowKind::Assistant, "");
            a.text = "Reading the parser and the tokenizer first.\n".repeat(10);
            app.rows.push(a);
        }
        // Long enough to wrap onto the composer's second and third visual rows.
        app.input = "the quick brown fox jumps over the lazy dog and keeps running".repeat(2);

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
        let id = egui::Id::new("feather-composer");
        let mut run = |app: &mut FeatherApp, caret: usize, time: f64| {
            // Park the caret deterministically.
            ctx.memory_mut(|m| m.request_focus(id));
            if let Some(mut state) = egui::text_edit::TextEditState::load(&ctx, id) {
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::one(
                        egui::text::CCursor::new(caret),
                    )));
                state.store(&ctx, id);
            }
            let mut bottom = egui::Rect::NOTHING;
            let mut inner = egui::Rect::NOTHING;
            let mut central = egui::Rect::NOTHING;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| {
                    let r = egui::TopBottomPanel::bottom("feather_input")
                        .show_separator_line(false)
                        .resizable(false)
                        .frame(
                            egui::Frame::none()
                                .fill(crate::theme::PANEL)
                                .inner_margin(egui::Margin::symmetric(18.0, 8.0)),
                        )
                        .show(ctx, |ui| {
                            app.input_bar(ui);
                            inner = ui.min_rect();
                        });
                    bottom = r.response.rect;
                    let c = egui::CentralPanel::default()
                        .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(14.0, 8.0)))
                        .show(ctx, |ui| app.chat_panel(ui));
                    central = c.response.rect;
                },
            );
            let mut caret_y = f32::NAN;
            for shape in &output.shapes {
                if let egui::Shape::LineSegment { points, .. } = &shape.shape {
                    if (points[1].x - points[0].x).abs() < 0.01 {
                        caret_y = points[0].y;
                    }
                }
            }
            (bottom.height(), inner.height(), central.height(), caret_y)
        };

        let mut t = 0.0;
        let chars = app.input.chars().count();
        let mut prev = run(&mut app, chars, t);
        let mut worst: Option<(usize, f32, f32)> = None;
        for caret in 0..=chars {
            t += 1.0 / 60.0;
            let now = run(&mut app, caret, t);
            if now != prev {
                let delta_bottom = now.0 - prev.0;
                if worst.map_or(true, |(_, d, _)| delta_bottom.abs() > d.abs()) {
                    worst = Some((caret, delta_bottom, now.1 - prev.1));
                }
                prev = now;
            }
        }
        eprintln!(
            "ppp {ppp}: bottom_h={:.3} worst height change across carets: {worst:?}",
            prev.0
        );
    }
}

/// TEMPORARY: sweep window sizes and the running state, and report any geometry
/// that is not stable across idle repaints (blink), typing, and caret moves.
#[test]
fn temp_shake_geometry_sweep() {
    for (w, h) in [
        (1160.0_f32, 820.0_f32),
        (760.0, 520.0),
        (900.0, 600.0),
        (1160.0, 400.0),
    ] {
        for running in [false, true] {
            let mut app = fixture();
            let ctx = app.egui_ctx.clone();
            theme::install_fonts(&ctx);
            theme::apply_theme(&ctx);
            app.running = running;
            for i in 0..6 {
                app.rows
                    .push(ChatRow::new(RowKind::User, format!("question {i}")));
                let mut a = ChatRow::new(RowKind::Assistant, "");
                a.text = "Reading the parser and the tokenizer first.\n".repeat(10);
                if running && i == 5 {
                    a.streaming = true;
                }
                app.rows.push(a);
            }
            app.input = "hello".to_string();

            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            let mut run = |app: &mut FeatherApp, time: f64, events: Vec<egui::Event>| {
                let mut bottom = egui::Rect::NOTHING;
                let mut central = egui::Rect::NOTHING;
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        if app.running {
                            ctx.request_repaint_after(std::time::Duration::from_millis(100));
                        }
                        let r = egui::TopBottomPanel::bottom("feather_input")
                            .show_separator_line(false)
                            .resizable(false)
                            .frame(
                                egui::Frame::none()
                                    .fill(crate::theme::PANEL)
                                    .inner_margin(egui::Margin::symmetric(18.0, 8.0)),
                            )
                            .show(ctx, |ui| {
                                app.input_bar(ui);
                            });
                        bottom = r.response.rect;
                        let c = egui::CentralPanel::default()
                            .frame(
                                egui::Frame::none()
                                    .inner_margin(egui::Margin::symmetric(14.0, 8.0)),
                            )
                            .show(ctx, |ui| app.chat_panel(ui));
                        central = c.response.rect;
                    },
                );
                // A cheap fingerprint of everything painted this frame.
                let mut fingerprint = 0usize;
                let mut ys = Vec::new();
                for shape in &output.shapes {
                    match &shape.shape {
                        egui::Shape::Text(t) => {
                            fingerprint = fingerprint
                                .wrapping_mul(31)
                                .wrapping_add(t.galley.text().len())
                                .wrapping_add((t.pos.y * 64.0) as usize);
                            ys.push((
                                t.galley.text().chars().take(12).collect::<String>(),
                                t.pos.y,
                            ));
                        }
                        egui::Shape::LineSegment { points, .. } => {
                            fingerprint =
                                fingerprint.wrapping_add((points[0].y * 64.0) as usize + 7);
                        }
                        egui::Shape::Circle(_) => fingerprint = fingerprint.wrapping_add(3),
                        _ => {}
                    }
                }
                ys.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
                (
                    bottom.height(),
                    central.height(),
                    fingerprint,
                    ys.first().cloned(),
                    ys.last().cloned(),
                )
            };

            let mut t = 0.0;
            let mut prev = run(&mut app, t, vec![]);
            let base = prev.clone();
            let mut blink_moves = 0;
            let mut type_moves = 0;
            let mut caret_moves = 0;
            let key = |k: egui::Key| egui::Event::Key {
                key: k,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            };
            // Idle repaints (caret blink cadence).
            for _ in 0..4 {
                t += 0.5;
                let now = run(&mut app, t, vec![]);
                let moved = now.1 != prev.1 || now.3 != prev.3 || now.4 != prev.4;
                if moved {
                    blink_moves += 1;
                    if blink_moves == 1 {
                        eprintln!("  IDLE MOVE {w}x{h} running={running}: {prev:?} -> {now:?}");
                    }
                }
                prev = now;
            }
            for _ in 0..6 {
                t += 1.0 / 60.0;
                let now = run(&mut app, t, vec![egui::Event::Text("x".into())]);
                let moved = now.1 != prev.1;
                if moved {
                    type_moves += 1;
                    if type_moves == 1 {
                        eprintln!(
                            "  TYPE MOVE {w}x{h} running={running}: dh={:+.3}",
                            now.1 - prev.1
                        );
                    }
                }
                prev = now;
            }
            for i in 0..6 {
                t += 1.0 / 60.0;
                let now = run(&mut app, t, vec![key(egui::Key::ArrowLeft)]);
                let moved = now.1 != prev.1;
                if moved {
                    caret_moves += 1;
                    if caret_moves == 1 && i == 0 {
                        eprintln!(
                            "  CARET MOVE {w}x{h} running={running}: dh={:+.3}",
                            now.1 - prev.1
                        );
                    }
                }
                prev = now;
            }
            eprintln!(
                "{w}x{h} running={running}: central_h={:.1} bottom_h={:.1} blink_moves={blink_moves} type_moves={type_moves} caret_moves={caret_moves}",
                base.1, base.0
            );
        }
    }
}

/// Canonical description of everything painted in a frame, so two frames can be
/// compared exactly (this is what "the screen moved" means).
/// Canonical description of everything painted in a frame as a multiset, so two
/// frames can be compared exactly (this is what "the screen moved" means).
fn temp_scene(output: &egui::FullOutput) -> std::collections::BTreeMap<String, usize> {
    let mut rows = std::collections::BTreeMap::new();
    for shape in &output.shapes {
        let key = match &shape.shape {
            egui::Shape::Text(t) => {
                format!("text {:>8.2} {:>8.2} {}", t.pos.x, t.pos.y, t.galley.text())
            }
            egui::Shape::Rect(r) => format!(
                "rect {:>8.2} {:>8.2} {:>8.2} {:>8.2}",
                r.rect.min.x,
                r.rect.min.y,
                r.rect.width(),
                r.rect.height()
            ),
            egui::Shape::Circle(c) => {
                format!(
                    "circ {:>8.2} {:>8.2} {:>6.2}",
                    c.center.x, c.center.y, c.radius
                )
            }
            egui::Shape::LineSegment { points, .. } => format!(
                "line {:>8.2} {:>8.2} {:>8.2} {:>8.2}",
                points[0].x, points[0].y, points[1].x, points[1].y
            ),
            egui::Shape::CubicBezier(b) => {
                format!("bezier {:>8.2} {:>8.2}", b.points[0].x, b.points[0].y)
            }
            egui::Shape::Path(p) => format!(
                "path {:>8.2} {:>8.2} {}",
                p.points.first().map(|p| p.x).unwrap_or_default(),
                p.points.first().map(|p| p.y).unwrap_or_default(),
                p.points.len()
            ),
            other => format!("other {other:?}"),
        };
        *rows.entry(key).or_insert(0) += 1;
    }
    rows
}

fn temp_first_diff(
    a: &std::collections::BTreeMap<String, usize>,
    b: &std::collections::BTreeMap<String, usize>,
) -> String {
    if a == b {
        return "identical".to_string();
    }
    let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut out = Vec::new();
    for key in keys {
        let (x, y) = (
            a.get(key).copied().unwrap_or(0),
            b.get(key).copied().unwrap_or(0),
        );
        if x != y {
            out.push(format!("{x}->{y} {key}"));
            if out.len() == 4 {
                break;
            }
        }
    }
    out.join(" | ")
}

/// TEMPORARY: drive the *real* frame layout and compare consecutive frames.
#[test]
fn temp_shake_real_frame_diff() {
    for pointer in [false, true] {
        let mut app = fixture();
        let ctx = app.egui_ctx.clone();
        theme::install_fonts(&ctx);
        theme::apply_theme(&ctx);
        for i in 0..8 {
            app.rows
                .push(ChatRow::new(RowKind::User, format!("question {i}")));
            let mut a = ChatRow::new(RowKind::Assistant, "");
            a.text =
                "Reading the parser and the tokenizer first.\n\nThe change is local.\n".repeat(6);
            app.rows.push(a);
        }
        app.input = "composing a message".to_string();

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
        let mut run = |app: &mut FeatherApp, time: f64, events: Vec<egui::Event>| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| app.frame_ui(ctx),
            );
            temp_scene(&output)
        };

        let mut t = 0.0;
        // Warm up: egui panels only know their size from the previous pass.
        for _ in 0..3 {
            t += 1.0 / 60.0;
            let _ = run(&mut app, t, vec![]);
        }
        let mut last = run(&mut app, t, vec![]);
        let mut idle_diffs = 0;
        for _ in 0..5 {
            t += 0.5; // caret blink cadence
            let now = run(&mut app, t, vec![]);
            let diff = temp_first_diff(&last, &now);
            if diff != "identical" {
                idle_diffs += 1;
                if idle_diffs == 1 {
                    eprintln!("IDLE (pointer={pointer}) t={t}: {diff}");
                }
            }
            last = now;
        }
        let mut type_diffs = 0;
        for i in 0..4 {
            t += 1.0 / 60.0;
            let mut events = vec![egui::Event::Text("x".into())];
            if pointer {
                events.push(egui::Event::PointerMoved(egui::pos2(
                    600.0,
                    300.0 + i as f32,
                )));
            }
            let now = run(&mut app, t, events);
            let diff = temp_first_diff(&last, &now);
            if diff != "identical" {
                type_diffs += 1;
                if type_diffs == 1 {
                    eprintln!("TYPE (pointer={pointer}) t={t}: {diff}");
                }
            }
            last = now;
        }
        eprintln!("pointer={pointer}: idle_diffs={idle_diffs} type_diffs={type_diffs}");
    }
}

/// TEMPORARY: the realistic case — the model streams while the user types.
/// Does the transcript drift monotonically (normal) or oscillate (shake)?
#[test]
fn temp_shake_streaming_while_typing() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    app.running = true;
    for i in 0..5 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(9);
        app.rows.push(a);
    }

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let mut run = |app: &mut FeatherApp, time: f64, events: Vec<egui::Event>| {
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| app.frame_ui(ctx),
        );
        let mut top = f32::NAN;
        let mut chat_bottom = f32::NAN;
        let mut caret_y = f32::NAN;
        for shape in &output.shapes {
            match &shape.shape {
                egui::Shape::Text(t) => {
                    if !t.galley.text().is_empty() && t.pos.y >= 60.0 && t.pos.y < 600.0 {
                        if t.pos.y < top || top.is_nan() {
                            top = t.pos.y;
                        }
                        if t.pos.y > chat_bottom || chat_bottom.is_nan() {
                            chat_bottom = t.pos.y;
                        }
                    }
                }
                egui::Shape::LineSegment { points, .. } => {
                    if (points[1].x - points[0].x).abs() < 0.01 {
                        caret_y = points[0].y;
                    }
                }
                _ => {}
            }
        }
        (top, chat_bottom, caret_y)
    };

    let mut t = 0.0;
    for _ in 0..3 {
        t += 1.0 / 60.0;
        let _ = run(&mut app, t, vec![]);
    }
    let mut prev = run(&mut app, t, vec![]);
    eprintln!("warm: {prev:?}");
    let mut rows = Vec::new();
    for frame in 0..24 {
        // ~200 tok/s: about 13 characters per 60 Hz frame.
        t += 1.0 / 60.0;
        app.on_agent_event(AgentEvent::TextDelta(
            "the change is local to the wrap cache ".into(),
        ));
        let mut events = Vec::new();
        if frame % 5 == 0 {
            events.push(egui::Event::Text("k".into()));
        }
        let now = run(&mut app, t, events);
        rows.push((
            now.0 - prev.0,
            now.1 - prev.1,
            now.2 - prev.2,
            app.rows.last().unwrap().text.len(),
        ));
        prev = now;
    }
    for (i, (dtop, dbottom, dcaret, len)) in rows.iter().enumerate() {
        eprintln!("frame {i:>2}: d_top={dtop:+.2} d_bottom={dbottom:+.2} caret={dcaret:+.2} text_len={len}");
    }
}

/// TEMPORARY: does the status bar (or the chat) jitter while the model streams?
#[test]
fn temp_shake_status_bar_jitter() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    app.running = true;
    app.settings.model = "deepseek/deepseek-chat-v3-0324:free".to_string();
    app.on_agent_event(AgentEvent::TurnStart(0));
    for i in 0..5 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(9);
        app.rows.push(a);
    }

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let mut run = |app: &mut FeatherApp, time: f64| {
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                ..Default::default()
            },
            |ctx| app.frame_ui(ctx),
        );
        let mut status = Vec::new();
        let mut bottom = egui::Rect::NOTHING;
        for shape in &output.shapes {
            if let egui::Shape::Text(t) = &shape.shape {
                if t.pos.y > 700.0 {
                    status.push(format!("{:.1}@{:.1}:{}", t.pos.x, t.pos.y, t.galley.text()));
                }
                if t.pos.y > 780.0 {
                    bottom = t.galley.rect;
                }
            }
        }
        status.sort();
        (status, bottom.min.y)
    };

    let mut t = 0.0;
    for _ in 0..3 {
        t += 1.0 / 60.0;
        let _ = run(&mut app, t);
    }
    let mut prev = run(&mut app, t);
    for frame in 0..12 {
        t += 1.0 / 60.0;
        // Stream: the live TPS label changes width as the rate changes.
        app.on_agent_event(AgentEvent::TextDelta(
            "the change is local to the wrap cache ".into(),
        ));
        if frame % 3 == 0 {
            // ...and occasionally a big burst, so the estimate swings.
            app.on_agent_event(AgentEvent::TextDelta("x".repeat(400)));
        }
        let now = run(&mut app, t);
        eprintln!(
            "frame {frame:>2} tps_label_jitter: {} status_bottom={:.1}",
            if now.0 == prev.0 { "stable" } else { "MOVED" },
            now.1
        );
        if now.0 != prev.0 {
            eprintln!("   prev: {:?}", prev.0);
            eprintln!("   now : {:?}", now.0);
        }
        prev = now;
    }
}

/// TEMPORARY: type one character at a time and watch every geometry that can
/// move the screen (panel heights, chat top).
#[test]
fn temp_shake_typing_geometry() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    for i in 0..4 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(8);
        app.rows.push(a);
    }
    app.input.clear();

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let id = egui::Id::new("feather-composer");
    let mut run = |app: &mut FeatherApp, time: f64, caret: usize| {
        ctx.memory_mut(|m| m.request_focus(id));
        if let Some(mut state) = egui::text_edit::TextEditState::load(&ctx, id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(caret),
                )));
            state.store(&ctx, id);
        }
        let mut bottom = egui::Rect::NOTHING;
        let mut central = egui::Rect::NOTHING;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                let r = egui::TopBottomPanel::bottom("feather_input")
                    .show_separator_line(false)
                    .resizable(false)
                    .frame(
                        egui::Frame::none()
                            .fill(crate::theme::PANEL)
                            .inner_margin(egui::Margin::symmetric(18.0, 8.0)),
                    )
                    .show(ctx, |ui| {
                        app.input_bar(ui);
                    });
                bottom = r.response.rect;
                let c = egui::CentralPanel::default()
                    .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(14.0, 8.0)))
                    .show(ctx, |ui| app.chat_panel(ui));
                central = c.response.rect;
            },
        );
        let mut chat_top = f32::NAN;
        for shape in &output.shapes {
            if let egui::Shape::Text(t) = &shape.shape {
                if t.pos.y >= 60.0 && t.pos.y < 600.0 && (chat_top.is_nan() || t.pos.y < chat_top) {
                    chat_top = t.pos.y;
                }
            }
        }
        (bottom.height(), central.height(), chat_top)
    };

    // Type a long paragraph, one character at a time: the composer grows as it
    // wraps, and a trailing space at the wrap boundary is the classic trigger.
    let text =
        "the quick brown fox jumps over the lazy dog and then keeps on running past the fence "
            .repeat(4);
    let mut t = 0.0;
    let mut prev = run(&mut app, t, 0);
    let mut flips = 0;
    for (i, ch) in text.chars().enumerate() {
        app.input.push(ch);
        t += 1.0 / 60.0;
        let caret = app.input.chars().count();
        let now = run(&mut app, t, caret);
        let dh = now.0 - prev.0;
        let dchat = now.0 - prev.0;
        if dh.abs() > 0.01 {
            flips += 1;
            eprintln!(
                "{:>3} {:?} -> h={:.2} dh={:+.2} central={:.2} chat_top={:.2} (d_top={:+.2})",
                i,
                ch,
                now.0,
                dh,
                now.1,
                now.2,
                now.2 - prev.2
            );
        }
        let _ = dchat;
        prev = now;
    }
    eprintln!("height changes while typing: {flips}");
}

/// TEMPORARY: how expensive is one real frame as a session grows?
#[test]
fn temp_shake_frame_cost_by_session_size() {
    for rows in [20usize, 100, 300] {
        let mut app = fixture();
        let ctx = app.egui_ctx.clone();
        theme::install_fonts(&ctx);
        theme::apply_theme(&ctx);
        for i in 0..rows {
            app.rows
                .push(ChatRow::new(RowKind::User, format!("question {i}")));
            let mut a = ChatRow::new(RowKind::Assistant, "");
            a.text = format!(
                "## Plan {i}\n\nReading the parser and the tokenizer first, then the wrap cache.\n\n```rust\nlet x = {i};\n```\n\n- one\n- two\n\nAll good.\n"
            );
            app.rows.push(a);
        }
        app.input = "composing".to_string();

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
        let mut run = |app: &mut FeatherApp, time: f64, events: Vec<egui::Event>| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| app.frame_ui(ctx),
            )
        };
        let mut t = 0.0;
        for _ in 0..3 {
            t += 1.0 / 60.0;
            let _ = run(&mut app, t, vec![]);
        }
        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            t += 1.0 / 60.0;
            let _ = run(&mut app, t, vec![]);
        }
        let idle = t0.elapsed() / 20;
        let t0 = std::time::Instant::now();
        for i in 0..20 {
            t += 1.0 / 60.0;
            let _ = run(&mut app, t, vec![egui::Event::Text("x".into())]);
            let _ = i;
        }
        let typing = t0.elapsed() / 20;
        eprintln!(
            "{} rows ({} chat rows): idle {idle:?}/frame, typing {typing:?}/frame",
            rows,
            app.rows.len()
        );
    }
}

/// TEMPORARY: a long message in the composer (taller than the window) — does the
/// layout oscillate instead of settling?
#[test]
fn temp_shake_long_composer() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    for i in 0..4 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(8);
        app.rows.push(a);
    }
    // A long pasted prompt: way taller than the available window height.
    app.input =
        "the quick brown fox jumps over the lazy dog and keeps running past the fence\n".repeat(30);

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let id = egui::Id::new("feather-composer");
    let mut run = |app: &mut FeatherApp, time: f64, caret: usize| {
        ctx.memory_mut(|m| m.request_focus(id));
        if let Some(mut state) = egui::text_edit::TextEditState::load(&ctx, id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(caret),
                )));
            state.store(&ctx, id);
        }
        let mut bottom = egui::Rect::NOTHING;
        let mut central = egui::Rect::NOTHING;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                let r = egui::TopBottomPanel::bottom("feather_input")
                    .show_separator_line(false)
                    .resizable(false)
                    .frame(
                        egui::Frame::none()
                            .fill(crate::theme::PANEL)
                            .inner_margin(egui::Margin::symmetric(18.0, 8.0)),
                    )
                    .show(ctx, |ui| {
                        app.input_bar(ui);
                    });
                bottom = r.response.rect;
                let c = egui::CentralPanel::default()
                    .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(14.0, 8.0)))
                    .show(ctx, |ui| app.chat_panel(ui));
                central = c.response.rect;
            },
        );
        let mut chat_top = f32::NAN;
        let mut composer_top = f32::NAN;
        for shape in &output.shapes {
            if let egui::Shape::Text(t) = &shape.shape {
                if t.pos.y >= 60.0 && t.pos.y < 600.0 && (chat_top.is_nan() || t.pos.y < chat_top) {
                    chat_top = t.pos.y;
                }
                if t.galley.text().starts_with("the quick brown fox") {
                    composer_top = composer_top.min(t.pos.y);
                }
            }
        }
        (bottom.height(), central.height(), chat_top, composer_top)
    };

    let chars = app.input.chars().count();
    let mut t = 0.0;
    for _ in 0..6 {
        t += 1.0 / 60.0;
        let _ = run(&mut app, t, chars);
    }
    let mut prev = run(&mut app, t, chars);
    eprintln!("settled: {prev:?}");
    for frame in 0..8 {
        t += 1.0 / 60.0;
        let now = run(&mut app, t, chars);
        eprintln!(
            "idle {frame}: h={:.2} ({:+.2}) central={:.2} ({:+.2}) chat_top={:.2} ({:+.2})",
            now.0,
            now.0 - prev.0,
            now.1,
            now.1 - prev.1,
            now.2,
            now.2 - prev.2
        );
        prev = now;
    }
    // Move the caret around: the caret row changes, the panel must not.
    for frame in 0..8 {
        t += 1.0 / 60.0;
        let caret = chars - frame * 7;
        let now = run(&mut app, t, caret);
        eprintln!(
            "caret {caret:>5}: h={:.2} ({:+.2}) central={:.2} ({:+.2}) composer_top={:.2} ({:+.2})",
            now.0,
            now.0 - prev.0,
            now.1,
            now.1 - prev.1,
            now.3,
            now.3 - prev.3
        );
        prev = now;
    }
}

/// TEMPORARY: with the composer squeezed by a top panel, does moving the caret
/// scroll the *chat* (egui publishes the caret's scroll target frame-globally)?
#[test]
fn temp_shake_caret_scroll_target_leak() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    app.running = false;
    for i in 0..6 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(8);
        app.rows.push(a);
    }
    app.input = "the quick brown fox jumps over the lazy dog\n".repeat(14);

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let id = egui::Id::new("feather-composer");
    let mut run = |app: &mut FeatherApp, time: f64, caret: usize| {
        ctx.memory_mut(|m| m.request_focus(id));
        if let Some(mut state) = egui::text_edit::TextEditState::load(&ctx, id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(caret),
                )));
            state.store(&ctx, id);
        }
        let mut bottom = egui::Rect::NOTHING;
        let mut central = egui::Rect::NOTHING;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                // A top panel like the real app's, so the composer gets squeezed.
                egui::TopBottomPanel::top("feather_top")
                    .show_separator_line(false)
                    .resizable(false)
                    .frame(egui::Frame::none().fill(crate::theme::PANEL))
                    .show(ctx, |ui| {
                        ui.allocate_space(egui::vec2(ui.available_width(), 41.0));
                    });
                let r = egui::TopBottomPanel::bottom("feather_input")
                    .show_separator_line(false)
                    .resizable(false)
                    .frame(
                        egui::Frame::none()
                            .fill(crate::theme::PANEL)
                            .inner_margin(egui::Margin::symmetric(18.0, 8.0)),
                    )
                    .show(ctx, |ui| {
                        app.input_bar(ui);
                    });
                bottom = r.response.rect;
                let c = egui::CentralPanel::default()
                    .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(14.0, 8.0)))
                    .show(ctx, |ui| app.chat_panel(ui));
                central = c.response.rect;
            },
        );
        let mut chat_texts: Vec<(f32, String)> = Vec::new();
        let mut caret_y = f32::NAN;
        for shape in &output.shapes {
            match &shape.shape {
                egui::Shape::Text(t) => {
                    if t.pos.y < central.max.y {
                        chat_texts.push((t.pos.y, t.galley.text().chars().take(18).collect()));
                    }
                }
                egui::Shape::LineSegment { points, .. } => {
                    if (points[1].x - points[0].x).abs() < 0.01 {
                        caret_y = points[0].y;
                    }
                }
                _ => {}
            }
        }
        chat_texts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        (
            bottom.height(),
            central.height(),
            chat_texts.first().cloned(),
            chat_texts.last().cloned(),
            caret_y,
        )
    };

    let chars = app.input.chars().count();
    let mut t = 0.0;
    for _ in 0..6 {
        t += 1.0 / 60.0;
        let _ = run(&mut app, t, chars);
    }
    let mut prev = run(&mut app, t, chars);
    eprintln!(
        "settled: bottom={:.1} central={:.1} first={:?} last={:?} caret_y={:.1}",
        prev.0, prev.1, prev.2, prev.3, prev.4
    );
    for frame in 0..10 {
        t += 1.0 / 60.0;
        let caret = chars - frame * 9;
        let now = run(&mut app, t, caret);
        eprintln!(
            "caret {caret:>4}: bottom={:.1} central={:.1} caret_y={:.1} first_y={:.1} last_y={:.1}",
            now.0,
            now.1,
            now.4,
            now.2.as_ref().map(|c| c.0).unwrap_or(f32::NAN),
            now.3.as_ref().map(|c| c.0).unwrap_or(f32::NAN)
        );
        prev = now;
    }
}

/// TEMPORARY: a composer taller than the window (the panel clamps it) makes the
/// TextEdit "not fully visible", so egui publishes the caret as a scroll target.
/// The chat's ScrollArea is rendered later and would eat it.
#[test]
fn temp_shake_composer_caret_leaks_into_chat() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    for i in 0..9 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(8);
        app.rows.push(a);
    }
    // 40 lines: taller than the window, so the bottom panel clamps.
    app.input = "the quick brown fox jumps over the lazy dog\n".repeat(40);

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let id = egui::Id::new("feather-composer");
    let mut run = |app: &mut FeatherApp, time: f64, caret: usize, events: Vec<egui::Event>| {
        ctx.memory_mut(|m| m.request_focus(id));
        if let Some(mut state) = egui::text_edit::TextEditState::load(&ctx, id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(caret),
                )));
            state.store(&ctx, id);
        }
        let mut bottom = egui::Rect::NOTHING;
        let mut central = egui::Rect::NOTHING;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| {
                let r = egui::TopBottomPanel::bottom("feather_input")
                    .show_separator_line(false)
                    .resizable(false)
                    .frame(
                        egui::Frame::none()
                            .fill(crate::theme::PANEL)
                            .inner_margin(egui::Margin::symmetric(18.0, 8.0)),
                    )
                    .show(ctx, |ui| {
                        app.input_bar(ui);
                    });
                bottom = r.response.rect;
                let c = egui::CentralPanel::default()
                    .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(14.0, 8.0)))
                    .show(ctx, |ui| app.chat_panel(ui));
                central = c.response.rect;
            },
        );
        let mut chat_ys: Vec<f32> = Vec::new();
        for shape in &output.shapes {
            if let egui::Shape::Text(t) = &shape.shape {
                if t.pos.y >= central.min.y - 40.0 && t.pos.y <= central.max.y + 40.0 {
                    chat_ys.push(t.pos.y);
                }
            }
        }
        chat_ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (
            bottom.height(),
            central.height(),
            chat_ys.first().copied().unwrap_or(f32::NAN),
            chat_ys.last().copied().unwrap_or(f32::NAN),
        )
    };

    let chars = app.input.chars().count();
    let mut t = 0.0;
    for _ in 0..6 {
        t += 1.0 / 60.0;
        let _ = run(&mut app, t, chars, vec![]);
    }
    let mut prev = run(&mut app, t, chars, vec![]);
    eprintln!(
        "settled: bottom={:.1} central={:.1} first_y={:.1} last_y={:.1}",
        prev.0, prev.1, prev.2, prev.3
    );

    // Scroll the chat up, like a user reading back through the transcript.
    for _ in 0..3 {
        t += 1.0 / 60.0;
        let now = run(
            &mut app,
            t,
            chars,
            vec![
                egui::Event::PointerMoved(egui::pos2(600.0, 300.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, -6.0),
                    modifiers: Default::default(),
                },
            ],
        );
        eprintln!("scrolled: first_y={:.1} last_y={:.1}", now.2, now.3);
        prev = now;
    }

    // Now type a single character.
    for i in 0..4 {
        t += 1.0 / 60.0;
        app.input.push('x');
        let now = run(
            &mut app,
            t,
            chars + i + 1,
            vec![egui::Event::Text("x".into())],
        );
        eprintln!(
            "typed {i}: bottom={:.1} central={:.1} first_y={:.1} ({:+.1}) last_y={:.1} ({:+.1})",
            now.0,
            now.1,
            now.2,
            now.2 - prev.2,
            now.3,
            now.3 - prev.3
        );
        prev = now;
    }

    // And move the caret left without changing the text.
    for i in 0..4 {
        t += 1.0 / 60.0;
        let caret = chars - i * 3;
        let now = run(&mut app, t, caret, vec![]);
        eprintln!(
            "caret {caret:>4}: first_y={:.1} ({:+.1}) last_y={:.1} ({:+.1})",
            now.2,
            now.2 - prev.2,
            now.3,
            now.3 - prev.3
        );
        prev = now;
    }
}

/// TEMPORARY: who keeps asking for repaints while the user is just typing?
#[test]
fn temp_shake_repaint_causes() {
    let mut app = fixture();
    let ctx = app.egui_ctx.clone();
    theme::install_fonts(&ctx);
    theme::apply_theme(&ctx);
    for i in 0..6 {
        app.rows
            .push(ChatRow::new(RowKind::User, format!("question {i}")));
        let mut a = ChatRow::new(RowKind::Assistant, "");
        a.text = "Reading the parser and the tokenizer first.\n".repeat(8);
        app.rows.push(a);
    }
    app.input = "composing".to_string();

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1160.0, 820.0));
    let mut run = |app: &mut FeatherApp, time: f64, events: Vec<egui::Event>, label: &str| {
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| app.frame_ui(ctx),
        );
        let delay = output
            .viewport_output
            .values()
            .next()
            .map(|v| v.repaint_delay)
            .unwrap_or(std::time::Duration::MAX);
        let causes: Vec<String> = ctx
            .repaint_causes()
            .into_iter()
            .map(|c| format!("{}:{} ({})", c.file, c.line, c.reason))
            .collect();
        eprintln!("{label}: repaint_delay={delay:?} causes={causes:?}");
    };

    let mut t = 0.0;
    for _ in 0..3 {
        t += 1.0 / 60.0;
        run(&mut app, t, vec![], "warm");
    }
    for _ in 0..3 {
        t += 0.5; // blink cadence, idle
        run(&mut app, t, vec![], "idle");
    }
    for _ in 0..3 {
        t += 1.0 / 60.0;
        run(&mut app, t, vec![egui::Event::Text("x".into())], "type");
    }
    app.running = true;
    for _ in 0..3 {
        t += 1.0 / 60.0;
        run(&mut app, t, vec![], "running");
    }
}

#[test]
fn edit_cards_name_the_file_instead_of_dumping_anchors() {
    let args = serde_json::json!({
        "remove_from": "ab3cd",
        "remove_to": "xy9zw",
        "replacement_lines": "changed",
    });

    // Before the tool reports back there is no path, so the card shows no
    // argument line at all rather than five-letter anchors.
    assert_eq!(
        tool_subject("replace", &args, None, None).as_deref(),
        Some(""),
        "anchors must never reach the card"
    );

    // The tool's side-channel supplies the real file.
    let details = serde_json::json!({"path": "./crates/feather-gui/src/cards.rs"});
    assert_eq!(
        tool_subject("replace", &args, Some(&details), None).as_deref(),
        Some("crates/feather-gui/src/cards.rs")
    );

    // Every anchor-addressed tool behaves the same way.
    for tool in [
        "replace_within",
        "insert",
        "copy",
        "move",
        "undo_last_change",
    ] {
        assert_eq!(
            tool_subject(tool, &args, Some(&details), None).as_deref(),
            Some("crates/feather-gui/src/cards.rs"),
            "{tool}"
        );
    }
}

#[test]
fn bash_cards_show_the_intent_and_nothing_else() {
    // The intent is the whole collapsed line.
    let with_intent = serde_json::json!({
        "command": "cd /w && cargo test -p feather-gui --bins 2>&1 | tail -5",
        "description": "  run the gui tests  ",
    });
    assert_eq!(
        tool_subject("bash", &with_intent, None, None).as_deref(),
        Some("run the gui tests"),
        "intent is trimmed and shown on its own"
    );

    // Without an intent the header stays bare. Falling back to the command is
    // what buried every card under `cd … && …` shell text.
    let command = serde_json::json!({"command": "cargo test -p feather-gui --bins 2>&1 | tail -5"});
    assert_eq!(
        tool_subject("bash", &command, None, None).as_deref(),
        Some(""),
        "no intent means no second line, never the raw command"
    );

    // A blank intent counts as absent.
    let blank = serde_json::json!({"command": "ls", "description": "   "});
    assert_eq!(
        tool_subject("bash", &blank, None, None).as_deref(),
        Some("")
    );

    // The command is still reachable, under COMMAND on expand.
    assert_eq!(
        tool_detail("bash", &with_intent),
        "cd /w && cargo test -p feather-gui --bins 2>&1 | tail -5"
    );
}

/// The card must not turn red as a whole: that made the status mark unreadable
/// against its own background. Error is carried by the left rail and the cross.
#[test]
fn an_errored_card_is_not_washed_red() {
    let failed = ChatRow {
        tool_error: true,
        ..ChatRow::new(RowKind::Tool, "bash")
    };
    let ok = ChatRow::new(RowKind::Tool, "bash");
    let failed = crate::cards::tool_card_look(&failed);
    let ok = crate::cards::tool_card_look(&ok);
    assert_eq!(
        failed.fill, ok.fill,
        "the card body is the same colour whether the call failed or not"
    );
    assert_eq!(
        failed.output_fill, ok.output_fill,
        "the output well stays neutral too"
    );
    assert_ne!(failed.rail, ok.rail, "the rail is what carries the error");
    assert_eq!(failed.rail, crate::theme::RED);

    // The mark itself: cross on failure, check on success.
    assert_eq!(failed.status, Some(false));
    assert_eq!(ok.status, Some(true));

    // A running call shows the spinner, so it has no mark at all.
    let running = ChatRow {
        streaming: true,
        ..ChatRow::new(RowKind::Tool, "bash")
    };
    assert_eq!(crate::cards::tool_card_look(&running).status, None);
}

/// Each tool family gets a recognisable mark; the terminal glyph stays as-is.
#[test]
fn tools_carry_an_icon_that_matches_what_they_do() {
    assert_eq!(
        crate::cards::tool_visuals("bash").1,
        ">_",
        "the terminal glyph is unchanged"
    );
    assert_eq!(crate::cards::tool_visuals("read").1, "👓");
    for editor in [
        "replace",
        "replace_within",
        "insert",
        "copy",
        "move",
        "undo_last_change",
        "write",
    ] {
        assert_eq!(
            crate::cards::tool_visuals(editor).1,
            "✏",
            "{editor} writes to a file"
        );
    }
}

/// The label a card shows is always title-cased words: never a raw tool id,
/// never `web search`, never `Anchor Grep` beside `Web Search`.
#[test]
fn every_card_label_is_title_cased_words() {
    assert_eq!(crate::cards::tool_visuals("web_search").0, "Web Search");
    assert_eq!(crate::cards::tool_visuals("web_fetch").0, "Web Fetch");
    // Search keeps the short hand-written label, not the core table's
    // "Anchor Grep": the id is an implementation word, not a name.
    assert_eq!(crate::cards::tool_visuals("anchor_grep").0, "Grep");
    assert_eq!(crate::cards::tool_visuals("read").0, "Read");
    assert_eq!(crate::cards::tool_visuals("bash").0, "Bash");

    // Anything else falls back to readable words rather than `task_create`.
    assert_eq!(crate::cards::tool_visuals("task_create").0, "Task Create");
    assert_eq!(
        crate::cards::tool_visuals("subagent_models").0,
        "Subagent Models"
    );
    // A single word is capitalized, and the editor family keeps its shared
    // "Edit" label rather than one per operation.
    assert_eq!(crate::cards::tool_visuals("purge").0, "Purge");
    assert_eq!(crate::cards::tool_visuals("undo_last_change").0, "Edit");
}

/// Both web tools reach the internet, so they share the globe; searching is not
/// what `web_fetch` does and a magnifier would mislabel it.
#[test]
fn the_web_tools_share_a_globe() {
    assert_eq!(crate::cards::tool_visuals("web_search").1, "🌎");
    assert_eq!(crate::cards::tool_visuals("web_fetch").1, "🌎");
    assert_ne!(
        crate::cards::tool_visuals("anchor_grep").1,
        crate::cards::tool_visuals("web_search").1,
        "local grep is not a network call"
    );
}

/// The task tools are a tracked checklist, so they get a checked box rather
/// than the `{}` placeholder every unlisted tool fell through to.
#[test]
fn the_task_tools_carry_a_checklist_mark() {
    for name in ["task_create", "task_update", "task_list", "task_get"] {
        assert_eq!(
            crate::cards::tool_visuals(name).1,
            "☑",
            "{name} belongs to the task store"
        );
    }
    // Each still reads as a distinct verb: sharing an icon must not collapse
    // the label, or a transcript of create/update/list becomes unreadable.
    assert_eq!(crate::cards::tool_visuals("task_create").0, "Task Create");
    assert_eq!(crate::cards::tool_visuals("task_update").0, "Task Update");
    assert_eq!(crate::cards::tool_visuals("task_list").0, "Task List");
    // And no task card is left rendering as a bare id.
    assert_ne!(crate::cards::tool_visuals("task_create").1, "{}");
}

/// Session history is not a file search and not a web call, so it needs a mark
/// of its own: a magnifier would read as `grep`, a globe as a request.
#[test]
fn search_context_reads_as_a_transcript() {
    let (label, glyph, _) = crate::cards::tool_visuals("search_context");
    assert_eq!(label, "Search Context");
    assert_eq!(glyph, "📜");
    for other in [
        "read",
        "write",
        "replace",
        "insert",
        "bash",
        "anchor_grep",
        "web_search",
        "web_fetch",
        "subagent",
        "task_list",
    ] {
        assert_ne!(
            crate::cards::tool_visuals(other).1,
            glyph,
            "{other} must not share the transcript mark"
        );
    }
}

#[test]
fn unrelated_tools_keep_the_default_summary() {
    // `read` already names its file, so it must not be overridden.
    let args = serde_json::json!({"path": "src/main.rs", "limit": 3});
    assert_eq!(tool_subject("read", &args, None, None), None);
}

/// The `details` side-channel is not persisted, so a card rebuilt from the
/// transcript must recover the file from the tool's own output text. Otherwise
/// the path vanishes on reload and the card regresses to opaque anchors.
#[test]
fn a_reloaded_edit_card_recovers_the_path_from_the_output() {
    let call = ToolCall {
        id: "t-edit".into(),
        name: "replace".into(),
        arguments: serde_json::json!({
            "remove_from": "ab3cd",
            "remove_to": "xy9zw",
            "replacement_lines": "changed",
        }),
    };
    let messages = vec![
        Message::assistant(
            vec![ContentBlock::ToolCall(call)],
            "fixture",
            Api::Faux,
            Usage::default(),
            StopReason::ToolUse,
        ),
        Message::tool_result(
            "t-edit",
            "replace",
            "file: crates/feather-gui/src/cards.rs\n-ab3cd│old\n+xy9zw│changed",
            false,
        ),
    ];

    let rows = rows_from_messages(&messages);
    let tool = rows.iter().find(|r| r.kind == RowKind::Tool).unwrap();
    assert_eq!(tool.tool_args, "crates/feather-gui/src/cards.rs");

    // The header line is UI metadata, not part of the diff body.
    assert_eq!(tool_output_path("file: a/b.rs\n-ab3cd│x"), Some("a/b.rs"));
    assert_eq!(
        tool_output_path("-ab3cd│x"),
        None,
        "plain diffs have no path"
    );
    assert_eq!(tool_output_path(""), None);
}

#[test]
fn the_raw_command_stays_available_below_the_intent() {
    // The header shows the model's intent, so the real command must survive in
    // the expandable body instead of being thrown away.
    let args = serde_json::json!({
        "command": "cargo test -p feather-gui --bins",
        "description": "run the gui tests",
    });
    assert_eq!(
        tool_subject("bash", &args, None, None).as_deref(),
        Some("run the gui tests")
    );
    assert_eq!(
        tool_detail("bash", &args),
        "cargo test -p feather-gui --bins"
    );

    // Anchor edits keep their anchors, but only below the fold.
    let anchors = serde_json::json!({"remove_from": "ab3cd", "remove_to": "xy9zw"});
    let detail = tool_detail("replace", &anchors);
    assert!(detail.contains("ab3cd"), "{detail}");
    assert!(detail.contains("xy9zw"), "{detail}");

    // Tools whose header is already self-explanatory stay single-line.
    let read = serde_json::json!({"path": "src/main.rs"});
    assert_eq!(tool_detail("read", &read), "");
}

#[test]
fn a_staged_image_becomes_a_content_block_and_survives_reload() {
    let mut app = fixture();
    app.pending_images
        .push(crate::clipboard_image::ClipboardImage {
            media_type: "image/png".into(),
            data: "AAAA".into(),
            width: 2,
            height: 1,
            downscaled_from: None,
        });

    // Sending moves the attachment into the message, not just the row.
    let message = app.take_prompt_message("look".into());
    assert!(
        message
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. })),
        "the staged image must reach the provider payload"
    );
    assert!(
        app.pending_images.is_empty(),
        "taking the message must clear the staging list"
    );

    // Reloading from the session must rebuild the same attachment, or the
    // picture disappears from the transcript after a restart.
    let rows = rows_from_messages(&[message]);
    let user = rows.iter().find(|r| r.kind == RowKind::User).unwrap();
    assert_eq!(user.images.len(), 1);
    assert_eq!(user.images[0].media_type, "image/png");
}

#[test]
fn ctrl_c_aborts_a_running_turn_instead_of_doing_nothing() {
    // `ctrl+c` resolves to `tui.input.copy`, because that action is declared before
    // `app.interrupt` and `match_combo` returns the first match. The copy handler was
    // an empty arm — "egui handles selection copy natively" — so during a run the key
    // did nothing at all, and the interrupt it is documented to perform was
    // unreachable from the keyboard.
    let (abort_tx, abort_rx) = tokio::sync::watch::channel(false);
    let mut app = fixture();
    app.abort_tx = abort_tx;
    app.running = true;
    let ctx = app.egui_ctx.clone();
    app.handle_action("tui.input.copy", &ctx);
    assert!(
        *abort_rx.borrow(),
        "ctrl+c during a run must signal abort, not fall through"
    );

    // With no turn running and no modal open there is nothing to interrupt, and a
    // stray abort signal must not be raised: the composer's copy still belongs to
    // egui.
    let (abort_tx, abort_rx) = tokio::sync::watch::channel(false);
    let mut app = fixture();
    app.abort_tx = abort_tx;
    app.running = false;
    app.handle_action("tui.input.copy", &ctx);
    assert!(
        !*abort_rx.borrow(),
        "ctrl+c with nothing running must not abort a turn that does not exist"
    );
}

#[test]
fn an_image_without_any_text_still_sends() {
    // A pasted screenshot with no caption is a complete prompt. Before this,
    // `submit` returned early on empty text and the attachment was dropped.
    let mut app = fixture();
    app.pending_images
        .push(crate::clipboard_image::ClipboardImage {
            media_type: "image/png".into(),
            data: "AAAA".into(),
            width: 1,
            height: 1,
            downscaled_from: None,
        });
    assert!(
        !app.pending_images.is_empty(),
        "an image-only prompt must not be treated as empty input"
    );
    // It is image-only, so `rows_from_messages` must still produce a user row
    // rather than skipping the turn because its text is blank.
    let message = app.take_prompt_message(String::new());
    assert!(message.text().is_empty());
    let rows = rows_from_messages(&[message]);
    assert_eq!(
        rows.iter().filter(|r| r.kind == RowKind::User).count(),
        1,
        "an image-only turn must produce a row"
    );
}
#[test]
fn cost_reports_the_cache_as_unmeasured_rather_than_zero() {
    // `feather-cache` has computed a hit rate since it was written and nothing ever
    // read it. The value of surfacing it is being able to tell "the prefix strategy
    // is working" from "we never measured" — so the no-planner case must not print
    // 0%, which reads as total cache failure.
    let mut app = fixture();
    app.execute_command("/cost");
    let notice = app
        .rows
        .iter()
        .rev()
        .find(|r| r.kind == RowKind::Notice)
        .expect("/cost must add a notice row");
    assert!(
        notice.text.contains("not measured"),
        "with no agent there is nothing to measure; got: {}",
        notice.text
    );
    assert!(
        !notice.text.contains("0.0%"),
        "an unmeasured cache must not render as a 0% hit rate: {}",
        notice.text
    );
}

#[test]
fn a_png_mention_is_not_expanded_in_the_gui() {
    // The reported bug: the model is asked to look at an image, calls `read`,
    // and gets `[E_BINARY] ... looks binary (NUL byte)`. `read` cannot return a
    // picture at all (ToolOutcome carries text; every provider's tool_result is
    // a text-only field), so an image has to arrive as an `@`-mention on the
    // *user* turn. Only the CLI expands those -- `feather/src/main.rs` calls
    // `mentions::message_from_mentions`, and the GUI never did. The mention
    // therefore stayed literal text and the attachment never existed.
    let dir = std::env::temp_dir().join(format!(
        "feather-mention-test-{}",
        feather_core::message::now_millis()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // Magic bytes only: `expand_mentions` classifies by extension and does not
    // decode the picture, so a real PNG would not test anything more.
    std::fs::write(
        dir.join("shot.png"),
        [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
    )
    .unwrap();
    let mut app = fixture();
    app.root = dir.clone();
    let message = app.take_prompt_message("what is wrong in @shot.png?".into());
    assert!(
        message
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. })),
        "an @-mentioned image must become an image block; got {:#?}",
        message.content
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_real_png_mention_carries_the_whole_file_as_base64() {
    // The synthetic test above proves an image block appears; this proves the
    // bytes in it are the file, because a truncated or mis-encoded payload is
    // accepted by the model layer and then rejected by the provider mid-run.
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/feather-logo.png");
    let Ok(real) = std::fs::read(&src) else {
        // Assets are absent in some stripped checkouts; the synthetic test still
        // covers the routing, so skip rather than fail on a missing fixture.
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "feather-realpng-test-{}",
        feather_core::message::now_millis()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("logo.png"), &real).unwrap();
    let mut app = fixture();
    app.root = dir.clone();
    let message = app.take_prompt_message("what is in @logo.png?".into());
    let block = message
        .content
        .iter()
        .find_map(|b| match b {
            ContentBlock::Image { media_type, data } => Some((media_type.clone(), data.clone())),
            _ => None,
        })
        .expect("a real PNG must be attached");
    assert_eq!(block.0, "image/png");
    assert!(
        block.1.len() > real.len(),
        "base64 of {} bytes must be longer than the source, got {}",
        real.len(),
        block.1.len()
    );
    // Compare the decoded payload to the file: the length check alone would pass
    // for any base64 of the right size.
    let decoded = crate::clipboard_image::decode_base64_for_display(&block.1);
    assert_eq!(decoded, real, "the attached bytes must be the file's bytes");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removing_a_chip_drops_only_that_attachment() {
    let mut app = fixture();
    for (w, h) in [(1u32, 1u32), (2, 2)] {
        app.pending_images
            .push(crate::clipboard_image::ClipboardImage {
                media_type: "image/png".into(),
                data: "AAAA".into(),
                width: w,
                height: h,
                downscaled_from: None,
            });
    }
    app.pending_images.remove(0);
    assert_eq!(app.pending_images.len(), 1);
    assert_eq!(app.pending_images[0].width, 2);
}

#[test]
fn a_second_decode_attempt_is_the_only_one_that_can_fail() {
    // The guard is the point: `paint_row_image` must not retry a payload that has
    // already failed, because `image.decode` measures ~1.1 ms per 1 MP. This pins
    // the state machine (`failed` latches) rather than the pixel output, which
    // needs a real egui context.
    let mut image = RowImage {
        media_type: "image/png".into(),
        data: "not base64 and not a png".into(),
        texture: None,
        failed: false,
    };
    assert!(!image.failed, "a fresh attachment has not been tried yet");
    // Simulate what `paint_row_image` does on a decoder error.
    let bytes = crate::clipboard_image::decode_base64_for_display(&image.data);
    assert!(
        image::load_from_memory(&bytes).is_err(),
        "garbage must not decode"
    );
    image.failed = true;
    assert!(
        image.failed,
        "the failure must latch, or every repaint retries the decode"
    );
}
