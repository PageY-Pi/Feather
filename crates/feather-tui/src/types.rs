//! Shared transcript row model projected from Feather's raw audit messages.
//!
//! Mirrors `feather-gui`'s `ChatRow` / `rows_from_messages` so live runs and
//! reloaded sessions render identically, with extra raw-argument fields for
//! opencode-style tool cards.

use feather_core::message::{ContentBlock, Message, Role};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    User,
    Assistant,
    Tool,
    Notice,
    Error,
}

#[derive(Clone, Debug)]
pub struct RowImage {
    pub media_type: String,
    pub data: String,
}

#[derive(Clone, Debug)]
pub struct ChatRow {
    pub ui_key: u64,
    pub kind: RowKind,
    pub text: String,
    pub thinking: String,
    pub tool_name: String,
    pub tool_output: Option<String>,
    pub tool_error: bool,
    pub tool_id: Option<String>,
    /// One-line subject: file path, intent, or args summary.
    pub tool_args: String,
    /// Raw command or argument detail, revealed when expanded.
    pub tool_detail: String,
    /// Raw tool arguments JSON for structured rendering (todos, diag, etc.).
    pub tool_input: serde_json::Value,
    /// Structured `details` side-channel (path / model / id).
    pub tool_details: Option<serde_json::Value>,
    pub streaming: bool,
    pub started_at: Option<f64>,
    /// Model id (assistant rows) for the footer line.
    pub model: Option<String>,
    /// UTC milliseconds of the message timestamp (assistant footer duration anchor).
    pub timestamp_ms: Option<u64>,
    /// Stop reason of a finalized assistant message.
    pub stop_reason: Option<feather_core::message::StopReason>,
    /// Output tokens of a finalized assistant message.
    pub output_tokens: Option<u64>,
    pub elapsed: Option<f64>,
    pub images: Vec<RowImage>,
    pub expanded: bool,
    /// Collapsed/expanded override for this row's group summary (opencode
    /// `setGroupExpanded`), None = default.
    pub group_expanded: Option<bool>,
}

impl ChatRow {
    pub fn new(kind: RowKind, text: impl Into<String>) -> Self {
        static ROW_KEY: AtomicU64 = AtomicU64::new(1);
        ChatRow {
            ui_key: ROW_KEY.fetch_add(1, Ordering::Relaxed),
            kind,
            text: text.into(),
            thinking: String::new(),
            tool_name: String::new(),
            tool_output: None,
            tool_error: false,
            tool_id: None,
            tool_args: String::new(),
            tool_detail: String::new(),
            tool_input: serde_json::Value::Null,
            tool_details: None,
            streaming: false,
            started_at: None,
            model: None,
            timestamp_ms: None,
            stop_reason: None,
            output_tokens: None,
            elapsed: None,
            images: Vec::new(),
            expanded: false,
            group_expanded: None,
        }
    }

    pub fn is_tool(&self) -> bool {
        self.kind == RowKind::Tool
    }
}

pub fn truncate_utf8(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Same truncation as feather-gui's `truncate_owned` (used for live tool output).
pub fn truncate_owned(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("\n… (truncated)");
    text
}

pub fn tool_summary(args: &serde_json::Value) -> String {
    for key in ["path", "command", "pattern", "task", "url", "query"] {
        if let Some(value) = args.get(key).and_then(|v| v.as_str()) {
            return truncate_utf8(value.lines().next().unwrap_or(value), 180);
        }
    }
    feather_core::tool::tool_args_summary(args, 180)
}

const TOOL_FILE_HEADER: &str = "file: ";

pub fn tool_output_path(output: &str) -> Option<&str> {
    let first = output.lines().next()?;
    first
        .strip_prefix(TOOL_FILE_HEADER)
        .map(str::trim)
        .filter(|p| !p.is_empty())
}

/// What a tool call is actually about (file path, stated intent, subagent label).
/// Mirrors `feather-gui`'s `tool_subject`.
pub fn tool_subject(
    name: &str,
    args: &serde_json::Value,
    details: Option<&serde_json::Value>,
    output: Option<&str>,
) -> Option<String> {
    let reported = details
        .and_then(|d| d.get("path"))
        .and_then(|p| p.as_str())
        .filter(|p| !p.is_empty())
        .or_else(|| output.and_then(tool_output_path));

    match name {
        "replace" | "replace_within" | "insert" | "copy" | "move" | "undo_last_change"
        | "write" | "read" | "edit" => {
            let path = reported.map(str::to_string).or_else(|| {
                args.get("path")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            });
            match path {
                Some(path) => Some(truncate_utf8(path.trim_start_matches("./"), 180)),
                None => Some(String::new()),
            }
        }
        "bash" | "shell" => {
            let intent = args
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match intent {
                Some(intent) => Some(truncate_utf8(intent, 180)),
                None => Some(String::new()),
            }
        }
        "subagent" | "agent" => {
            let label = args
                .get("label")
                .or_else(|| args.get("description"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let model = details
                .and_then(|d| d.get("model"))
                .and_then(|m| m.as_str())
                .filter(|m| !m.is_empty())
                .or_else(|| args.get("model").and_then(|m| m.as_str()));
            match (label, model) {
                (Some(label), Some(model)) => {
                    Some(truncate_utf8(&format!("{label} · {model}"), 180))
                }
                (Some(label), None) => Some(truncate_utf8(label, 180)),
                (None, Some(model)) => Some(truncate_utf8(model, 180)),
                (None, None) => Some(String::new()),
            }
        }
        _ => None,
    }
}

/// Raw arguments revealed under a card.
pub fn tool_detail(name: &str, args: &serde_json::Value) -> String {
    match name {
        "bash" | "shell" => args
            .get("command")
            .and_then(|v| v.as_str())
            .map(|c| c.trim().to_string())
            .unwrap_or_default(),
        "replace" | "replace_within" | "insert" | "copy" | "move" | "undo_last_change" => {
            feather_core::tool::tool_args_summary(args, 300)
        }
        "subagent" | "agent" => args
            .get("task")
            .or_else(|| args.get("prompt"))
            .and_then(|v| v.as_str())
            .map(|t| t.trim().to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Render an original audit page (or live delta row) into transcript rows.
pub fn rows_from_messages(messages: &[Message]) -> Vec<ChatRow> {
    let mut rows: Vec<ChatRow> = Vec::new();
    for message in messages {
        match message.role {
            Role::User => {
                let text = message.text();
                if text.starts_with("<feather-runtime-diagnostic>") {
                    rows.push(ChatRow::new(RowKind::Notice, text));
                    continue;
                }
                let images: Vec<RowImage> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Image { media_type, data } => Some(RowImage {
                            media_type: media_type.clone(),
                            data: data.clone(),
                        }),
                        _ => None,
                    })
                    .collect();
                if !text.is_empty() || !images.is_empty() {
                    let mut row = ChatRow::new(RowKind::User, text);
                    row.images = images;
                    row.timestamp_ms = Some(message.timestamp);
                    rows.push(row);
                }
            }
            Role::Assistant => {
                let text = message.text();
                let thinking = message.thinking();
                let calls = message.tool_calls();
                let has_content = !text.is_empty() || !thinking.is_empty();
                if has_content || !calls.is_empty() {
                    let mut row = ChatRow::new(
                        RowKind::Assistant,
                        if has_content { text } else { String::new() },
                    );
                    row.thinking = thinking;
                    row.model = message.model.clone();
                    row.timestamp_ms = Some(message.timestamp);
                    row.stop_reason = message.stop_reason;
                    row.output_tokens = message.usage.map(|u| u.output);
                    rows.push(row);
                }
                for call in calls {
                    let mut row = ChatRow::new(RowKind::Tool, "");
                    row.tool_name = call.name.clone();
                    row.tool_id = Some(call.id.clone());
                    row.tool_args = tool_subject(&call.name, &call.arguments, None, None)
                        .unwrap_or_else(|| tool_summary(&call.arguments));
                    row.tool_detail = tool_detail(&call.name, &call.arguments);
                    row.tool_input = call.arguments.clone();
                    row.streaming = true;
                    rows.push(row);
                }
            }
            Role::ToolResult => {
                let output = truncate_chars(&message.text(), 20_000);
                let id = message.tool_call_id.clone();
                if let Some(row) = rows
                    .iter_mut()
                    .rev()
                    .find(|row| row.tool_id == id && row.tool_output.is_none())
                {
                    if let Some(path) = tool_output_path(&output) {
                        if row.tool_args.is_empty() {
                            row.tool_args = truncate_utf8(path.trim_start_matches("./"), 180);
                        }
                    }
                    row.tool_output = Some(output);
                    row.tool_error = message.is_error;
                    row.streaming = false;
                } else {
                    let mut row = ChatRow::new(RowKind::Tool, "");
                    row.tool_name = message.tool_name.clone().unwrap_or_default();
                    row.tool_id = id;
                    row.tool_output = Some(output);
                    row.tool_error = message.is_error;
                    rows.push(row);
                }
            }
            Role::System => {}
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_tool_call_and_result_into_one_row() {
        let mut call = feather_core::message::ToolCall {
            id: "t1".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command": "ls", "description": "List files"}),
        };
        call.id = "t1".into();
        let assistant = Message::assistant(
            vec![
                ContentBlock::Text {
                    text: "Checking".into(),
                },
                ContentBlock::ToolCall(call.clone()),
            ],
            "m",
            feather_core::message::Api::AnthropicMessages,
            Default::default(),
            feather_core::message::StopReason::ToolUse,
        );
        let result = Message::tool_result("t1", "bash", "ok", false);
        let rows = rows_from_messages(&[assistant, result]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, RowKind::Assistant);
        assert_eq!(rows[1].kind, RowKind::Tool);
        assert_eq!(rows[1].tool_name, "bash");
        assert_eq!(rows[1].tool_args, "List files");
        assert_eq!(rows[1].tool_detail, "ls");
        assert_eq!(rows[1].tool_output.as_deref(), Some("ok"));
        assert!(!rows[1].tool_error);
    }

    #[test]
    fn image_only_user_message_survives() {
        let mut msg = Message::user_text("");
        msg.content.push(ContentBlock::Image {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        });
        let rows = rows_from_messages(&[msg]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].images.len(), 1);
    }

    #[test]
    fn tool_output_path_names_the_edited_file() {
        let mut call = feather_core::message::ToolCall {
            id: "t2".into(),
            name: "replace".into(),
            arguments: serde_json::json!({"anchor": "abcd", "content": "x"}),
        };
        call.id = "t2".into();
        let assistant = Message::assistant(
            vec![ContentBlock::ToolCall(call.clone())],
            "m",
            feather_core::message::Api::AnthropicMessages,
            Default::default(),
            feather_core::message::StopReason::ToolUse,
        );
        let result = Message::tool_result("t2", "replace", "file: crates/foo.rs\napplied", false);
        let rows = rows_from_messages(&[assistant, result]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].tool_args, "crates/foo.rs");
        assert!(rows[1].tool_output.as_deref().unwrap().contains("applied"));
    }
}
