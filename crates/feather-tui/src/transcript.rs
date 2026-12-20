//! Transcript projection: turns projected chat rows into a flat list of styled
//! visual rows that can be measured, scrolled and painted.
//!
//! Mirrors opencode v2's session transcript look: user cards with a raised
//! background, inline tool rows (`→ Read path`), block tools (`┃` gutter with the
//! actual output), assistant footers (`▣ model · duration · tokens`), and the
//! activity / exploration / reasoning / instructions group summaries.

use crate::format;
use crate::theme::{Rgba, Theme};
use crate::types::{ChatRow, RowKind};
use crate::ui::{self, Line, Span};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct ViewOptions {
    /// `config.session.thinking`: "show" => true, "hide" => false.
    pub thinking_visible: bool,
    /// `config.session.grouping != "none"`.
    pub group_exploration: bool,
    /// low | medium | high (default Low).
    pub verbosity: Verbosity,
    /// Prefix top-level blocks with their UTC timestamp.
    pub show_timestamps: bool,
    /// Whether spinner frames are allowed to animate.
    pub animations: bool,
    /// Inner content width in columns (>= 1).
    pub width: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Verbosity {
    #[default]
    Low,
    Medium,
    High,
}

/// A flattened, scrollable transcript.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub rows: Vec<RowLine>,
    /// Per-chat-row visual extents: (ui_key, first row index, row count).
    pub anchors: Vec<(u64, usize, usize)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowLine {
    pub spans: Line,
    pub ui_key: u64,
    pub is_spacing: bool,
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn detect_theme() -> Theme {
    Theme::dark()
}

fn indent(spans: &mut Line, cols: usize, bg: Option<Rgba>) {
    if cols == 0 {
        return;
    }
    let mut pad = Span::new(" ".repeat(cols));
    if let Some(bg) = bg {
        pad = pad.with_bg(bg);
    }
    let mut out = Vec::with_capacity(spans.len() + 1);
    out.push(pad);
    out.append(spans);
    *spans = out;
}

fn glyph(streaming: bool, error: bool, done: &'static str, pending: &'static str) -> &'static str {
    if error {
        "✗"
    } else if streaming {
        pending
    } else {
        done
    }
}

fn one_line(text: &str) -> String {
    text.split(['\n', '\r'])
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn fit(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    ui::truncate(text, width)
}

/// Collapse a body of output into `max` visible lines, noting how many were cut.
fn collapse_lines(output: &str, max: usize) -> (Vec<String>, Option<usize>) {
    let cleaned = format::strip_ansi(output);
    let trimmed = cleaned.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return (Vec::new(), None);
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() <= max {
        return (
            lines.into_iter().map(|line| line.to_string()).collect(),
            None,
        );
    }
    let skipped = lines.len() - max;
    let kept = lines[skipped..]
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    (kept, Some(skipped))
}

fn model_short(model: &str) -> String {
    let trimmed = model.trim();
    match trimmed.rsplit_once('/') {
        Some((_, id)) if !id.is_empty() => id.to_string(),
        _ => trimmed.to_string(),
    }
}

fn title_case(name: &str) -> String {
    let normalized = name.replace('_', " ").replace('-', " ");
    let mut out = String::new();
    for (index, word) in normalized.split_whitespace().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() {
        out.push_str(name);
    }
    out
}

// ---------------------------------------------------------------------------
// Assembly
// ---------------------------------------------------------------------------

/// Merge the per-row line groups into one sequence, with a blank visual row
/// between consecutive groups (callers add the trailing block spacing).
fn merge_parts(key: u64, groups: Vec<Vec<RowLine>>) -> Vec<RowLine> {
    let mut out: Vec<RowLine> = Vec::new();
    for (index, mut group) in groups.into_iter().enumerate() {
        if index > 0 && !out.is_empty() && !group.is_empty() {
            out.push(RowLine {
                spans: Vec::new(),
                ui_key: key,
                is_spacing: true,
            });
        }
        out.append(&mut group);
    }
    out
}

fn spacing(key: u64) -> Vec<RowLine> {
    vec![RowLine {
        spans: Vec::new(),
        ui_key: key,
        is_spacing: true,
    }]
}

fn single(spans: Line, key: u64) -> RowLine {
    RowLine {
        spans,
        ui_key: key,
        is_spacing: false,
    }
}

// ---------------------------------------------------------------------------
// Row renderers
// ---------------------------------------------------------------------------

fn render_user(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let raised = theme.bg_raised;
    let text_fg = theme.text_base;
    let border_fg = theme.border;
    let mut texts: Vec<String> = Vec::new();
    if !row.text.is_empty() {
        texts.extend(ui::wrap_text(&row.text, width.saturating_sub(4).max(1)));
    }
    for image in &row.images {
        let media = if image.media_type.is_empty() {
            "image".to_string()
        } else {
            image.media_type.clone()
        };
        texts.push(format!("[image: {media}]"));
    }

    let mut out: Vec<RowLine> = Vec::new();
    if width >= 20 {
        let inner = width - 4;
        out.push(single(
            vec![Span::new(format!("╭{}╮", "─".repeat(width - 2)))
                .with_fg(border_fg)
                .with_bg(raised)],
            row.ui_key,
        ));
        for text in &texts {
            out.push(single(
                vec![
                    Span::new("│ ").with_fg(border_fg).with_bg(raised),
                    Span::new(ui::pad_right(text, inner))
                        .with_fg(text_fg)
                        .with_bg(raised),
                    Span::new(" │").with_fg(border_fg).with_bg(raised),
                ],
                row.ui_key,
            ));
        }
        out.push(single(
            vec![Span::new(format!("╰{}╯", "─".repeat(width - 2)))
                .with_fg(border_fg)
                .with_bg(raised)],
            row.ui_key,
        ));
    } else {
        for text in &texts {
            out.push(single(
                vec![Span::new(text.clone()).with_fg(text_fg)],
                row.ui_key,
            ));
        }
    }

    vec![out, spacing(row.ui_key)]
}

fn thinking_body(thinking: &str, opts: &ViewOptions, theme: &Theme) -> Vec<RowLine> {
    let width = opts.width.max(1);
    let mut out: Vec<RowLine> = Vec::new();
    for raw in thinking.split('\n') {
        for piece in ui::wrap_text(raw, width.saturating_sub(2).max(1)) {
            out.push(single(
                vec![
                    Span::new("▏ ").with_fg(theme.border),
                    Span::new(piece).with_fg(theme.text_muted),
                ],
                0,
            ));
        }
    }
    out
}
fn assistant_footer(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Option<Vec<RowLine>> {
    let model = row.model.as_deref()?;
    if row.streaming {
        return None;
    }
    let width = opts.width.max(1);
    let mut spans: Line = Vec::new();
    spans.push(Span::new("▣ ").with_fg(theme.text_muted));
    spans.push(Span::new(model_short(model)).with_fg(theme.text_muted));
    let duration_ms = row.elapsed.map(|secs| (secs * 1000.0).round() as u64);
    if let Some(ms) = duration_ms {
        spans.push(Span::new(format!(" · {}", format::duration(ms))).with_fg(theme.text_muted));
    }
    if let Some(tokens) = row.output_tokens {
        spans.push(
            Span::new(format!(" · {} tok", format::compact_number(tokens),))
                .with_fg(theme.text_muted),
        );
    }
    let mut text = String::new();
    for span in &spans {
        text.push_str(&span.text);
    }
    if text.is_empty() {
        return None;
    }
    let wrapped = ui::wrap_text(&text, width);
    let mut out: Vec<RowLine> = Vec::new();
    for piece in wrapped {
        out.push(single(
            vec![Span::new(piece).with_fg(theme.text_muted)],
            row.ui_key,
        ));
    }
    Some(out)
}

fn render_assistant(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut groups: Vec<Vec<RowLine>> = Vec::new();
    let has_text = !row.text.trim().is_empty();
    let has_thinking = !row.thinking.trim().is_empty();

    if opts.thinking_visible && has_thinking {
        let mut body = thinking_body(&row.thinking, opts, theme);
        for line in &mut body {
            line.ui_key = row.ui_key;
        }
        groups.push(body);
    }

    if has_text {
        let mut content: Vec<RowLine> = Vec::new();
        let wrapped = ui::wrap_text(row.text.trim_end(), width);
        for piece in wrapped {
            content.push(single(
                vec![Span::new(piece).with_fg(theme.text_base)],
                row.ui_key,
            ));
        }
        if row.streaming {
            match content.last_mut() {
                Some(last) => last.spans.push(Span::new("▌").with_fg(theme.text_muted)),
                None => content.push(single(
                    vec![Span::new("▌").with_fg(theme.text_muted)],
                    row.ui_key,
                )),
            }
        }
        groups.push(content);
    }

    if let Some(footer) = assistant_footer(row, opts, theme) {
        groups.push(footer);
    }

    if groups.is_empty() {
        return vec![spacing(row.ui_key)];
    }
    let mut out = merge_parts(row.ui_key, groups);
    out.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![out]
}

fn block_body_lines(
    output: &str,
    max: usize,
    error: bool,
    opts: &ViewOptions,
    key: u64,
    theme: &Theme,
) -> Vec<RowLine> {
    let width = opts.width.max(1);
    let body_width = width.saturating_sub(2).max(1);
    let cleaned = format::strip_ansi(output);
    let trimmed = cleaned.trim_end_matches(['\n', '\r']);
    let mut out: Vec<RowLine> = Vec::new();
    let bg = theme.bg_raised;
    let fg = if error { theme.error } else { theme.text_base };
    if trimmed.is_empty() {
        return out;
    }
    let all: Vec<&str> = trimmed.lines().collect();
    // The marker occupies one of the `max` visible gutter rows, so the total
    // never exceeds `max`.
    let skipped = if all.len() > max {
        all.len() - max + 1
    } else {
        0
    };
    if skipped > 0 {
        // The marker occupies one of the `max` visible gutter rows, so the
        // total never exceeds `max`.
        out.push(single(
            vec![
                Span::new("┃ ").with_fg(theme.border).with_bg(bg),
                Span::new(format!("… {skipped} earlier lines"))
                    .with_fg(theme.text_muted)
                    .with_bg(bg),
            ],
            key,
        ));
    }
    for line in &all[skipped..] {
        for piece in ui::wrap_text(line, body_width) {
            out.push(single(
                vec![
                    Span::new("┃ ").with_fg(theme.border).with_bg(bg),
                    Span::new(ui::pad_right(&piece, body_width))
                        .with_fg(fg)
                        .with_bg(bg),
                ],
                key,
            ));
        }
    }
    out
}

fn render_shell(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let command = if !row.tool_detail.trim().is_empty() {
        row.tool_detail.clone()
    } else {
        row.tool_args.clone()
    };
    let command = command.trim().to_string();
    let mut header = if command.is_empty() {
        String::from("$ ")
    } else {
        format!("$ {command}")
    };
    if row.streaming && row.tool_output.is_none() {
        header.push_str(" …");
    }
    for piece in ui::wrap_text(&header, width) {
        let fg = if row.tool_error && !row.streaming {
            theme.error
        } else {
            theme.text_base
        };
        lines.push(single(vec![Span::new(piece).with_fg(fg)], row.ui_key));
    }
    if let Some(output) = row.tool_output.as_deref() {
        let body = block_body_lines(output, 10, row.tool_error, opts, row.ui_key, theme);
        if !body.is_empty() {
            lines.extend(body);
        }
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_read(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let icon = glyph(row.streaming, row.tool_error && !row.streaming, "→", "⚙");
    let fg = if row.tool_error && !row.streaming {
        theme.error
    } else {
        theme.text_base
    };
    let args = row.tool_args.trim();
    let text = if args.is_empty() {
        "Read".to_string()
    } else {
        format!("Read {args}")
    };
    let wrapped = ui::wrap_text(&text, width.saturating_sub(2).max(1));
    for (index, piece) in wrapped.iter().enumerate() {
        let mut spans: Line = Vec::new();
        if index == 0 {
            spans.push(Span::new(format!("{icon} ")).with_fg(theme.text_muted));
        } else {
            spans.push(Span::new("  ").with_fg(theme.text_muted));
        }
        spans.push(Span::new(piece.clone()).with_fg(fg));
        lines.push(single(spans, row.ui_key));
    }
    if let Some(output) = row.tool_output.as_deref() {
        if row.expanded || opts.verbosity == Verbosity::High {
            lines.extend(block_body_lines(
                output,
                8,
                row.tool_error,
                opts,
                row.ui_key,
                theme,
            ));
        }
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn diff_line_spans(line: &str, theme: &Theme) -> Line {
    if line.starts_with('+') {
        vec![Span::new(line.to_string())
            .with_fg(theme.diff_added)
            .with_bg(theme.diff_bg_added)]
    } else if line.starts_with('-') {
        vec![Span::new(line.to_string())
            .with_fg(theme.diff_removed)
            .with_bg(theme.diff_bg_removed)]
    } else if line.starts_with('@') {
        vec![Span::new(line.to_string()).with_fg(theme.diff_context)]
    } else {
        vec![Span::new(line.to_string()).with_fg(theme.text_muted)]
    }
}

fn render_edit(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let label = if row.tool_name.to_lowercase() == "write" {
        "Write"
    } else {
        "Edit"
    };
    let icon = glyph(row.streaming, row.tool_error && !row.streaming, "←", "⚙");
    let args = row.tool_args.trim();
    let header = if args.is_empty() {
        format!("{icon} {label}")
    } else {
        format!("{icon} {label} {args}")
    };
    for piece in ui::wrap_text(&header, width) {
        let fg = if row.tool_error && !row.streaming {
            theme.error
        } else {
            theme.text_muted
        };
        lines.push(single(vec![Span::new(piece).with_fg(fg)], row.ui_key));
    }
    if let Some(output) = row.tool_output.as_deref() {
        let cleaned = format::strip_ansi(output);
        let trimmed = cleaned.trim_end_matches(['\n', '\r']);
        if !trimmed.is_empty() {
            let all: Vec<&str> = trimmed.lines().collect();
            let max = 6;
            let skipped = all.len().saturating_sub(max);
            let start = skipped;
            for line in &all[start..] {
                let mut spans = diff_line_spans(line, theme);
                indent(&mut spans, 2, None);
                lines.push(single(spans, row.ui_key));
            }
            if skipped > 0 {
                lines.push(single(
                    vec![Span::new(format!("  … {skipped} more lines")).with_fg(theme.text_muted)],
                    row.ui_key,
                ));
            }
        }
    }
    let _ = width;
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_search(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let icon = glyph(row.streaming, row.tool_error && !row.streaming, "→", "⚙");
    let args = row.tool_args.trim();
    let header = if args.is_empty() {
        format!("{icon} Search")
    } else {
        format!("{icon} Search {args}")
    };
    for piece in ui::wrap_text(&header, width) {
        let fg = if row.tool_error && !row.streaming {
            theme.error
        } else {
            theme.text_muted
        };
        lines.push(single(vec![Span::new(piece).with_fg(fg)], row.ui_key));
    }
    if let Some(output) = row.tool_output.as_deref() {
        let (kept, skipped) = collapse_lines(output, 5);
        for line in &kept {
            let mut spans = vec![Span::new(line.clone()).with_fg(theme.text_muted)];
            indent(&mut spans, 2, None);
            lines.push(single(spans, row.ui_key));
        }
        if let Some(skipped) = skipped {
            lines.push(single(
                vec![Span::new(format!("  … {skipped} more lines")).with_fg(theme.text_muted)],
                row.ui_key,
            ));
        }
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_fetch(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let icon = glyph(row.streaming, row.tool_error && !row.streaming, "→", "⚙");
    let args = row.tool_args.trim();
    let header = if args.is_empty() {
        format!("{icon} Fetch")
    } else {
        format!("{icon} Fetch {args}")
    };
    for piece in ui::wrap_text(&header, width) {
        let fg = if row.tool_error && !row.streaming {
            theme.error
        } else {
            theme.text_muted
        };
        lines.push(single(vec![Span::new(piece).with_fg(fg)], row.ui_key));
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_websearch(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let icon = glyph(row.streaming, row.tool_error && !row.streaming, "→", "⚙");
    let args = row.tool_args.trim();
    let header = if args.is_empty() {
        format!("{icon} Search")
    } else {
        format!("{icon} Search \"{args}\"")
    };
    for piece in ui::wrap_text(&header, width) {
        let fg = if row.tool_error && !row.streaming {
            theme.error
        } else {
            theme.text_muted
        };
        lines.push(single(vec![Span::new(piece).with_fg(fg)], row.ui_key));
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_subagent(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let icon = glyph(row.streaming, row.tool_error && !row.streaming, "✓", "⚙");
    let fg = if row.tool_error && !row.streaming {
        theme.error
    } else {
        theme.text_base
    };
    let args = row.tool_args.trim();
    let text = if args.is_empty() {
        "Subagent".to_string()
    } else {
        args.to_string()
    };
    let wrapped = ui::wrap_text(&text, width.saturating_sub(2).max(1));
    for (index, piece) in wrapped.iter().enumerate() {
        let lead = if index == 0 {
            format!("{icon} ")
        } else {
            "  ".to_string()
        };
        lines.push(single(
            vec![
                Span::new(lead).with_fg(theme.text_muted),
                Span::new(piece.clone()).with_fg(fg),
            ],
            row.ui_key,
        ));
    }
    if !row.streaming {
        if let Some(output) = row.tool_output.as_deref() {
            let first = ui::truncate(&one_line(output), width.saturating_sub(2).max(1));
            if !first.is_empty() {
                lines.push(single(
                    vec![
                        Span::new("  ").with_fg(theme.text_muted),
                        Span::new(first).with_fg(theme.text_muted),
                    ],
                    row.ui_key,
                ));
            }
        }
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

/// Public helper: render a `todos` array (or `{ todos: [...] }`) as `# Todos` rows.
pub fn todo_lines(input: &serde_json::Value, theme: &Theme, width: usize) -> Vec<Line> {
    let width = width.max(1);
    let items: Vec<(&str, &str)> = match input {
        serde_json::Value::Array(array) => array
            .iter()
            .filter_map(parse_todo)
            .collect::<Vec<(&str, &str)>>(),
        serde_json::Value::Object(map) => map
            .get("todos")
            .and_then(|value| value.as_array())
            .map(|array| array.iter().filter_map(parse_todo).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut out: Vec<Line> = Vec::new();
    out.push(vec![Span::new("# Todos").with_fg(theme.text_muted)]);
    for (content, status) in items {
        let (marker, fg, bold, strike) = match status {
            "completed" => ("✓", theme.success, false, false),
            "in_progress" => ("•", theme.accent, true, false),
            "cancelled" => ("✗", theme.text_muted, false, true),
            _ => ("○", theme.text_muted, false, false),
        };
        let wrapped = ui::wrap_text(content, width.saturating_sub(2).max(1));
        for (index, piece) in wrapped.iter().enumerate() {
            let mut marker_span = match (index, status) {
                (0, _) => Span::new(format!("{marker} ")).with_fg(fg),
                _ => Span::new("  ").with_fg(fg),
            };
            if bold {
                marker_span = marker_span.bold();
            }
            let mut content_span = Span::new(piece.clone()).with_fg(fg);
            if bold {
                content_span = content_span.bold();
            }
            if strike {
                content_span = content_span.struck();
            }
            out.push(vec![marker_span, content_span]);
        }
    }
    out
}

fn parse_todo(value: &serde_json::Value) -> Option<(&str, &str)> {
    let object = value.as_object()?;
    let content = object
        .get("content")
        .and_then(|value| value.as_str())
        .or_else(|| object.get("title").and_then(|value| value.as_str()))?;
    if content.is_empty() {
        return None;
    }
    let status = object
        .get("status")
        .and_then(|value| value.as_str())
        .unwrap_or("pending");
    let status = match status {
        "completed" | "in_progress" | "cancelled" => status,
        _ => "pending",
    };
    Some((content, status))
}

fn render_todo(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let todos = row.tool_input.get("todos").and_then(|v| v.as_array());
    let has_todos = todos.map(|t| !t.is_empty()).unwrap_or(false);
    if has_todos {
        let lines = todo_lines(&row.tool_input, theme, width);
        let mut out: Vec<RowLine> = lines
            .into_iter()
            .map(|spans| single(spans, row.ui_key))
            .collect();
        out.push(RowLine {
            spans: Vec::new(),
            ui_key: row.ui_key,
            is_spacing: true,
        });
        return vec![out];
    }
    let header = if row.streaming {
        "⚙ Updating todos…".to_string()
    } else if row.tool_error {
        "✗ Todo update failed".to_string()
    } else {
        "✓ Todos".to_string()
    };
    let fg = if row.tool_error {
        theme.error
    } else {
        theme.text_muted
    };
    let mut out: Vec<RowLine> = ui_wrap_rows(&header, fg, row.ui_key, width);
    out.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![out]
}

fn ui_wrap_rows(text: &str, fg: Rgba, key: u64, width: usize) -> Vec<RowLine> {
    ui::wrap_text(text, width.max(1))
        .into_iter()
        .map(|piece| single(vec![Span::new(piece).with_fg(fg)], key))
        .collect()
}

fn render_question(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut text = row.tool_args.trim().to_string();
    if text.is_empty() {
        text = row.tool_output.as_deref().map(one_line).unwrap_or_default();
    }
    let header = if text.is_empty() {
        "? Question".to_string()
    } else {
        format!("? {text}")
    };
    let fg = if row.tool_error && !row.streaming {
        theme.error
    } else {
        theme.text_base
    };
    let mut out = ui_wrap_rows(&header, fg, row.ui_key, width);
    out.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![out]
}

fn parse_diagnostic_line(line: &str) -> Option<(String, String)> {
    let mut parts = line.splitn(4, ':');
    let _path = parts.next()?;
    let line_no: u32 = parts.next()?.trim().parse().ok()?;
    let col: u32 = parts.next()?.trim().parse().ok()?;
    let message = parts.next()?.trim();
    if message.is_empty() {
        return None;
    }
    Some((format!("{line_no}:{col}"), message.to_string()))
}

fn render_diagnostics(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut out: Vec<RowLine> = Vec::new();
    if let Some(output) = row.tool_output.as_deref() {
        let cleaned = format::strip_ansi(output);
        let mut count = 0usize;
        for line in cleaned.lines() {
            if count >= 3 {
                break;
            }
            if let Some((position, message)) = parse_diagnostic_line(line.trim()) {
                let text = format!("Error [{position}] {message}");
                for piece in ui::wrap_text(&text, width) {
                    out.push(single(
                        vec![Span::new(piece).with_fg(theme.error)],
                        row.ui_key,
                    ));
                }
                count += 1;
            }
        }
    }
    if out.is_empty() {
        out = ui_wrap_rows(
            &format!(
                "✗ {}",
                title_case(if row.tool_name.is_empty() {
                    "diagnostics"
                } else {
                    &row.tool_name
                })
            ),
            theme.error,
            row.ui_key,
            width,
        );
    }
    out.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![out]
}

fn render_generic(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let mut lines: Vec<RowLine> = Vec::new();
    let icon = glyph(row.streaming, row.tool_error && !row.streaming, "✓", "⚙");
    let title = title_case(if row.tool_name.is_empty() {
        "tool"
    } else {
        &row.tool_name
    });
    let args = row.tool_args.trim();
    let header = if args.is_empty() {
        format!("{icon} {title}")
    } else {
        format!("{icon} {title} {args}")
    };
    for piece in ui::wrap_text(&header, width) {
        lines.push(single(
            vec![
                Span::new(piece).with_fg(if row.tool_error && !row.streaming {
                    theme.error
                } else {
                    theme.text_base
                }),
            ],
            row.ui_key,
        ));
    }
    if let Some(output) = row.tool_output.as_deref() {
        let max = if row.expanded { 12 } else { 4 };
        let (kept, skipped) = collapse_lines(output, max);
        for line in &kept {
            for piece in ui::wrap_text(line, width.saturating_sub(3).max(1)) {
                let mut spans = vec![Span::new(piece).with_fg(if row.tool_error {
                    theme.error
                } else {
                    theme.text_muted
                })];
                indent(&mut spans, 3, None);
                lines.push(single(spans, row.ui_key));
            }
        }
        if let Some(skipped) = skipped {
            let mut spans =
                vec![Span::new(format!("… {skipped} more lines")).with_fg(theme.text_muted)];
            indent(&mut spans, 3, None);
            lines.push(single(spans, row.ui_key));
        }
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_notice(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let text = row.text.trim();
    let (body, rendered, diagnostic) =
        if let Some(rest) = text.strip_prefix("<feather-runtime-diagnostic>") {
            let rest = rest.trim_end_matches("</feather-runtime-diagnostic>");
            (rest.trim().to_string(), "feather-runtime-diagnostic", true)
        } else {
            (text.to_string(), "◇", false)
        };
    let mut lines: Vec<RowLine> = Vec::new();
    if diagnostic {
        let fg = theme.text_muted;
        for (index, raw) in body.split('\n').enumerate() {
            for piece in ui::wrap_text(raw, width) {
                let span = Span::new(piece).with_fg(fg).italic().dimmed();
                if index == 0 {
                    lines.push(single(vec![Span::new("◇ ").with_fg(fg), span], row.ui_key));
                } else {
                    let mut spans = vec![Span::new("  ").with_fg(fg), span];
                    for part in &mut spans {
                        part.dim = false;
                    }
                    lines.push(single(spans, row.ui_key));
                }
            }
        }
    } else {
        let first = format!("{rendered} {body}");
        lines = ui_wrap_rows(&first, theme.text_muted, row.ui_key, width);
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_error(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let width = opts.width.max(1);
    let body = row.text.trim();
    let text = if body.is_empty() {
        "✗ Error".to_string()
    } else {
        format!("✗ {body}")
    };
    let mut lines: Vec<RowLine> = Vec::new();
    for raw in text.split('\n') {
        for piece in ui::wrap_text(raw, width) {
            lines.push(single(
                vec![Span::new(piece).with_fg(theme.error)],
                row.ui_key,
            ));
        }
    }
    lines.push(RowLine {
        spans: Vec::new(),
        ui_key: row.ui_key,
        is_spacing: true,
    });
    vec![lines]
}

fn render_tool(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Vec<Vec<RowLine>> {
    let name = row.tool_name.to_lowercase();
    match name.as_str() {
        "bash" | "shell" => render_shell(row, opts, theme),
        "read" => render_read(row, opts, theme),
        "edit" | "write" | "replace" | "replace_within" | "insert" | "copy" | "move"
        | "undo_last_change" | "apply_patch" | "patch" => render_edit(row, opts, theme),
        "grep" | "glob" | "ls" | "list" => render_search(row, opts, theme),
        "webfetch" => render_fetch(row, opts, theme),
        "websearch" => render_websearch(row, opts, theme),
        "subagent" | "agent" | "task" => render_subagent(row, opts, theme),
        "todoread" | "todowrite" | "todo" => render_todo(row, opts, theme),
        "question" => render_question(row, opts, theme),
        "diagnostics" | "lsp" | "lsp_diagnostics" => render_diagnostics(row, opts, theme),
        _ => render_generic(row, opts, theme),
    }
}

/// Render one chat row in isolation, without grouping.
fn render_single(row: &ChatRow, opts: &ViewOptions) -> Vec<RowLine> {
    let theme = detect_theme();
    let groups = match row.kind {
        RowKind::User => render_user(row, opts, &theme),
        RowKind::Assistant => render_assistant(row, opts, &theme),
        RowKind::Tool => render_tool(row, opts, &theme),
        RowKind::Notice => render_notice(row, opts, &theme),
        RowKind::Error => render_error(row, opts, &theme),
    };
    let mut out: Vec<RowLine> = Vec::new();
    for group in groups {
        for mut line in group {
            line.ui_key = row.ui_key;
            out.push(line);
        }
    }
    out
}

fn trim_blank_rows(rows: &mut Vec<RowLine>) {
    while rows.first().map(|row| row.is_spacing).unwrap_or(false) {
        rows.remove(0);
    }
    while rows.last().map(|row| row.is_spacing).unwrap_or(false) {
        rows.pop();
    }
}

// ---------------------------------------------------------------------------
// Grouping
// ---------------------------------------------------------------------------

const EXPLORATION_TOOLS: [&str; 6] = ["read", "glob", "grep", "webfetch", "websearch", "list"];

fn is_exploration_tool(name: &str) -> bool {
    EXPLORATION_TOOLS.contains(&name.to_lowercase().as_str())
}

fn is_thinking_row(row: &ChatRow) -> bool {
    row.kind == RowKind::Assistant
        && row.text.trim().is_empty()
        && (!row.thinking.trim().is_empty() || row.model.is_some())
}

fn row_expanded(
    row: &ChatRow,
    callback: &dyn Fn(u64) -> Option<bool>,
    verbosity: Verbosity,
) -> bool {
    if let Some(value) = row.group_expanded {
        return value;
    }
    if let Some(value) = callback(row.ui_key) {
        return value;
    }
    verbosity == Verbosity::High
}

fn count_phrase(counts: &[(String, usize)]) -> String {
    counts
        .iter()
        .map(|(name, count)| {
            let plural = if *count == 1 {
                name.clone()
            } else if name == "search" || name == "fetch" {
                format!("{name}es")
            } else {
                format!("{name}s")
            };
            format!("{count} {plural}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn tool_counts<'a>(tools: impl Iterator<Item = &'a ChatRow>) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for tool in tools {
        let name = tool.tool_name.to_lowercase();
        let key = match name.as_str() {
            "grep" | "glob" | "websearch" => "search",
            "webfetch" => "fetch",
            "read" => "read",
            "ls" | "list" => "list",
            other => other,
        };
        match counts.iter_mut().find(|(name, _)| name == key) {
            Some((_, count)) => *count += 1,
            None => counts.push((key.to_string(), 1)),
        }
    }
    counts
}

fn thinking_summary(row: &ChatRow) -> String {
    let first = row
        .thinking
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    fit(first, 48)
}

/// Build the contents of a group header row (icon + label + optional detail).
fn group_header(
    icon: &str,
    label: String,
    detail: Option<String>,
    key: u64,
    theme: &Theme,
) -> RowLine {
    let mut spans: Line = Vec::new();
    spans.push(Span::new(format!("{icon} ")).with_fg(theme.text_muted));
    spans.push(Span::new(label).with_fg(theme.text_muted));
    if let Some(detail) = detail {
        spans.push(Span::new(format!(": {detail}")).with_fg(theme.text_muted));
    }
    single(spans, key)
}

fn group_children(
    members: &[usize],
    rows: &[ChatRow],
    opts: &ViewOptions,
    _theme: &Theme,
    indent_cols: usize,
) -> Vec<RowLine> {
    let mut out: Vec<RowLine> = Vec::new();
    for (index, member) in members.iter().enumerate() {
        let row = &rows[*member];
        if index > 0 && !out.is_empty() {
            out.push(RowLine {
                spans: Vec::new(),
                ui_key: rows[members[0]].ui_key,
                is_spacing: true,
            });
        }
        let mut child = render_single(row, opts);
        if child.first().map(|line| line.is_spacing).unwrap_or(false) {
            child.remove(0);
        }
        if child.last().map(|line| line.is_spacing).unwrap_or(false) {
            child.pop();
        }
        for mut line in child {
            indent(&mut line.spans, indent_cols, None);
            line.ui_key = rows[members[0]].ui_key;
            out.push(line);
        }
    }
    out
}

fn thinking_group(
    members: &[usize],
    rows: &[ChatRow],
    opts: &ViewOptions,
    theme: &Theme,
    expanded_cb: &dyn Fn(u64) -> Option<bool>,
) -> Vec<RowLine> {
    let first = &rows[members[0]];
    let key = first.ui_key;
    let latest = members
        .iter()
        .map(|index| &rows[*index])
        .filter(|row| !row.thinking.trim().is_empty())
        .last()
        .map(thinking_summary)
        .unwrap_or_default();
    let any_streaming = members.iter().any(|index| rows[*index].streaming);
    let expanded = row_expanded(first, expanded_cb, opts.verbosity);
    let icon = if expanded { "−" } else { "+" };
    let label = if any_streaming {
        format!("Thinking: {latest}")
    } else {
        "Thought".to_string()
    };
    if expanded {
        let mut out: Vec<RowLine> = Vec::new();
        out.push(group_header(icon, label, None, key, theme));
        let mut body: Vec<RowLine> = Vec::new();
        for member in members {
            let row = &rows[*member];
            if row.thinking.trim().is_empty() {
                continue;
            }
            for raw in row.thinking.split('\n') {
                for piece in ui::wrap_text(raw, opts.width.saturating_sub(5).max(1)) {
                    let mut spans = vec![
                        Span::new("▏ ").with_fg(theme.border),
                        Span::new(piece).with_fg(theme.text_muted),
                    ];
                    indent(&mut spans, 3, None);
                    body.push(single(spans, key));
                }
            }
        }
        if !body.is_empty() {
            out.push(RowLine {
                spans: Vec::new(),
                ui_key: key,
                is_spacing: true,
            });
            out.extend(body);
        }
        return out;
    }
    let detail = if latest.is_empty() {
        None
    } else {
        Some(latest.clone())
    };
    let mut out: Vec<RowLine> = Vec::new();
    let mut header = group_header(icon, label, detail, key, theme);
    if members.len() > 1 {
        header
            .spans
            .push(Span::new(format!(" · {} steps", members.len())).with_fg(theme.text_muted));
    }
    out.push(header);
    out
}

fn exploration_group(
    members: &[usize],
    rows: &[ChatRow],
    opts: &ViewOptions,
    theme: &Theme,
    expanded_cb: &dyn Fn(u64) -> Option<bool>,
) -> Vec<RowLine> {
    let first = &rows[members[0]];
    let key = first.ui_key;
    let tools: Vec<&ChatRow> = members.iter().map(|index| &rows[*index]).collect();
    let completed = tools.iter().all(|tool| !tool.streaming);
    let counts = count_phrase(&tool_counts(
        tools
            .iter()
            .map(|tool| *tool)
            .filter(|tool| is_exploration_tool(&tool.tool_name)),
    ));
    let label = format!(
        "{}: {}",
        if completed { "Explored" } else { "Exploring" },
        counts
    );
    let expanded = row_expanded(first, expanded_cb, opts.verbosity);
    let icon = if expanded { "−" } else { "+" };
    let mut out: Vec<RowLine> = Vec::new();
    out.push(group_header(icon, label, None, key, theme));
    if expanded {
        out.extend(group_children(members, rows, opts, theme, 2));
    }
    out
}

fn activity_group(
    members: &[usize],
    rows: &[ChatRow],
    opts: &ViewOptions,
    theme: &Theme,
    expanded_cb: &dyn Fn(u64) -> Option<bool>,
) -> Vec<RowLine> {
    let first = &rows[members[0]];
    let key = first.ui_key;
    let tools: Vec<&ChatRow> = members
        .iter()
        .map(|index| &rows[*index])
        .filter(|row| row.is_tool())
        .collect();
    let thoughts = members
        .iter()
        .map(|index| &rows[*index])
        .filter(|row| !row.thinking.trim().is_empty())
        .count();
    let any_streaming = members.iter().any(|index| rows[*index].streaming);
    let counts = if tools.is_empty() {
        String::new()
    } else {
        count_phrase(&tool_counts(tools.iter().copied()))
    };
    let mut parts: Vec<String> = Vec::new();

    if thoughts > 0 {
        parts.push(format!(
            "{thoughts} thought{}",
            if thoughts == 1 { "" } else { "s" }
        ));
    }
    if !counts.is_empty() {
        parts.push(counts);
    }
    let label = if parts.is_empty() {
        String::from("Activity")
    } else {
        parts.join(", ")
    };
    let expanded = row_expanded(first, expanded_cb, opts.verbosity);
    let icon = if expanded { "−" } else { "+" };
    let mut out: Vec<RowLine> = Vec::new();
    let plain = if any_streaming {
        format!("{label} …")
    } else {
        label
    };
    out.push(group_header(icon, plain, None, key, theme));
    if expanded {
        out.extend(group_children(members, rows, opts, theme, 2));
    }
    out
}

fn instructions_group(
    members: &[usize],
    rows: &[ChatRow],
    opts: &ViewOptions,
    theme: &Theme,
    expanded_cb: &dyn Fn(u64) -> Option<bool>,
) -> Vec<RowLine> {
    let first = &rows[members[0]];
    let key = first.ui_key;
    let count = members.len();
    let label = format!(
        "Instructions: {count} {}",
        if count == 1 { "file" } else { "files" }
    );

    let expanded = row_expanded(first, expanded_cb, opts.verbosity);
    let mut out: Vec<RowLine> = Vec::new();
    out.push(group_header("◈", label, None, key, theme));
    if expanded {
        out.extend(group_children(members, rows, opts, theme, 2));
    }
    out
}

fn is_instruction_notice(row: &ChatRow) -> bool {
    if row.kind != RowKind::Notice {
        return false;
    }
    let text = row.text.trim_start();
    text.starts_with("Instructions from") || text.starts_with("Loaded ")
}

fn is_groupable_leaf(row: &ChatRow, _opts: &ViewOptions) -> bool {
    if row.kind == RowKind::Assistant {
        if !row.text.trim().is_empty() {
            return false;
        }
        return is_thinking_row(row);
    }
    if row.kind == RowKind::Tool {
        return is_exploration_tool(&row.tool_name);
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn run_group(
    members: Vec<usize>,
    rows: &[ChatRow],
    opts: &ViewOptions,
    theme: &Theme,
    expanded_cb: &dyn Fn(u64) -> Option<bool>,
) -> Option<Vec<RowLine>> {
    let tool_count = members
        .iter()
        .filter(|index| rows[**index].is_tool())
        .count();
    let thought_count = members
        .iter()
        .filter(|index| !rows[**index].thinking.trim().is_empty())
        .count();
    if tool_count > 0 && thought_count == 0 {
        if !opts.group_exploration {
            return None;
        }
        return Some(exploration_group(&members, rows, opts, theme, expanded_cb));
    }
    if tool_count > 0 && thought_count > 0 {
        if !opts.group_exploration {
            return None;
        }
        return Some(activity_group(&members, rows, opts, theme, expanded_cb));
    }
    if thought_count > 0 {
        if opts.thinking_visible {
            return None;
        }
        return Some(thinking_group(&members, rows, opts, theme, expanded_cb));
    }
    None
}

// ---------------------------------------------------------------------------
// Public build API
// ---------------------------------------------------------------------------

/// Append the visual rows and anchors for the chat rows `rows[start..]`.
///
/// Each row's visual extent is recorded as it is appended; the extent of one
/// row never overlaps another's, and every extent only moves earlier when the
/// shared trailing-blank trim pops rows off the very end of `out`.
fn append_rows(
    out: &mut Vec<RowLine>,
    anchors: &mut Vec<(u64, usize, usize)>,
    rows: &[ChatRow],
    start: usize,
    opts: &ViewOptions,
    theme: &Theme,
    expanded: &dyn Fn(u64) -> Option<bool>,
) {
    let mut index = start;

    while index < rows.len() {
        let row = &rows[index];

        // Instruction notices group together.
        if is_instruction_notice(row) {
            let mut members = vec![index];
            while index + members.len() < rows.len()
                && is_instruction_notice(&rows[index + members.len()])
            {
                members.push(index + members.len());
            }
            let key = row.ui_key;
            let start = out.len();
            let block = instructions_group(&members, rows, opts, theme, expanded);
            out.extend(block);
            let end = out.len();
            anchors.push((key, start, end - start));
            if end > start && !out.last().map(|line| line.is_spacing).unwrap_or(false) {
                out.push(RowLine {
                    spans: Vec::new(),
                    ui_key: key,
                    is_spacing: true,
                });
            }
            index = *members.last().unwrap() + 1;
            continue;
        }

        // Groupable runs: thinking rows + exploration tools.
        if is_groupable_leaf(row, opts) {
            let mut members = vec![index];
            let mut cursor = index + 1;
            while cursor < rows.len() && is_groupable_leaf(&rows[cursor], opts) {
                members.push(cursor);
                cursor += 1;
            }
            if let Some(block) = run_group(members.clone(), rows, opts, theme, expanded) {
                let key = row.ui_key;
                let start = out.len();
                out.extend(block);
                let end = out.len();
                anchors.push((key, start, end - start));
                if end > start && !out.last().map(|line| line.is_spacing).unwrap_or(false) {
                    out.push(RowLine {
                        spans: Vec::new(),
                        ui_key: key,
                        is_spacing: true,
                    });
                }
            } else {
                for member in &members {
                    let block = render_single(&rows[*member], opts);
                    let key = rows[*member].ui_key;
                    let start = out.len();
                    out.extend(block);
                    let end = out.len();
                    anchors.push((key, start, end - start));
                }
            }
            index = cursor;
            continue;
        }

        let block = render_single(row, opts);
        let key = row.ui_key;
        let start = out.len();
        out.extend(block);
        let end = out.len();
        anchors.push((key, start, end - start));
        index += 1;
    }
}

/// Build the full transcript from projected chat rows.
pub fn build_transcript(
    rows: &[ChatRow],
    opts: &ViewOptions,
    expanded: &dyn Fn(u64) -> Option<bool>,
) -> Transcript {
    let theme = detect_theme();
    let mut out: Vec<RowLine> = Vec::new();
    let mut anchors: Vec<(u64, usize, usize)> = Vec::new();
    append_rows(&mut out, &mut anchors, rows, 0, opts, &theme, expanded);
    trim_blank_rows(&mut out);
    Transcript { rows: out, anchors }
}

// ---------------------------------------------------------------------------
// Incremental cache
// ---------------------------------------------------------------------------
/// The render-relevant `ViewOptions` fields; any change forces a full rebuild.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewSignature {
    width: usize,
    thinking_visible: bool,
    group_exploration: bool,
    verbosity: u8,
    show_timestamps: bool,
    animations: bool,
}

#[allow(dead_code)]
impl ViewSignature {
    fn from_opts(opts: &ViewOptions) -> Self {
        ViewSignature {
            width: opts.width,
            thinking_visible: opts.thinking_visible,
            group_exploration: opts.group_exploration,
            verbosity: match opts.verbosity {
                Verbosity::Low => 0,
                Verbosity::Medium => 1,
                Verbosity::High => 2,
            },
            show_timestamps: opts.show_timestamps,
            animations: opts.animations,
        }
    }
}

#[allow(dead_code)]
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

#[inline]
#[allow(dead_code)]
fn mix_u64(state: u64, value: u64) -> u64 {
    (state ^ value).wrapping_mul(0x0000_0100_0000_01b3)
}

#[inline]
#[allow(dead_code)]
fn mix_byte(state: u64, byte: u8) -> u64 {
    mix_u64(state, byte as u64)
}

/// Mix a string's length and a bounded probe of its head and tail (no
/// allocation, O(1) per string). Streaming appends change the length; equal
/// length replacements are caught by the head/tail bytes.
#[inline]
#[allow(dead_code)]
fn mix_str(state: u64, text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut state = mix_u64(state, bytes.len() as u64);
    let head = bytes.len().min(8);
    for &byte in &bytes[..head] {
        state = mix_byte(state, byte);
    }
    for &byte in &bytes[bytes.len() - head..] {
        state = mix_byte(state, byte);
    }
    state
}

#[inline]
#[allow(dead_code)]
fn mix_opt_str(state: u64, text: Option<&str>) -> u64 {
    match text {
        Some(text) => mix_str(mix_u64(state, 1), text),
        None => mix_u64(state, 0),
    }
}

/// A cheap fingerprint of everything in a row (plus the caller-supplied
/// expansion flag) that can change its rendering.
#[allow(dead_code)]
fn row_signature(row: &ChatRow, expanded: Option<bool>) -> u64 {
    let mut state = FNV_OFFSET;
    state = mix_u64(state, row.ui_key);
    state = mix_u64(
        state,
        match row.kind {
            RowKind::User => 0,
            RowKind::Assistant => 1,
            RowKind::Tool => 2,
            RowKind::Notice => 3,
            RowKind::Error => 4,
        },
    );
    state = mix_str(state, &row.text);
    state = mix_str(state, &row.thinking);
    state = mix_str(state, &row.tool_name);
    state = mix_opt_str(state, row.tool_output.as_deref());
    state = mix_u64(state, row.tool_error as u64);
    state = mix_u64(state, row.streaming as u64);
    state = mix_u64(state, expanded.map_or(2, |v| v as u64));
    state = mix_u64(state, row.group_expanded.map_or(2, |v| v as u64));
    state = mix_opt_str(state, row.model.as_deref());
    state = mix_u64(state, row.timestamp_ms.unwrap_or(u64::MAX));
    state = mix_u64(
        state,
        match row.stop_reason {
            None => 0,
            Some(feather_core::message::StopReason::Stop) => 1,
            Some(feather_core::message::StopReason::ToolUse) => 2,
            Some(feather_core::message::StopReason::Length) => 3,
            Some(feather_core::message::StopReason::Aborted) => 4,
            Some(feather_core::message::StopReason::Error) => 5,
        },
    );
    state = mix_u64(state, row.output_tokens.unwrap_or(u64::MAX));
    state = mix_u64(state, row.elapsed.map(f64::to_bits).unwrap_or(u64::MAX));
    state = mix_str(state, &row.tool_args);
    state = mix_str(state, &row.tool_detail);
    state = mix_u64(state, row.images.len() as u64);
    for image in &row.images {
        state = mix_str(state, &image.media_type);
        state = mix_str(state, &image.data);
    }
    state = mix_u64(state, row.tool_details.is_some() as u64);
    // `tool_input` is only rendered for todo rows (`render_todo` reads the
    // `todos` array). Include a null flag everywhere and, for todo rows, the
    // array length plus a probe of the first entry so streaming todo updates
    // invalidate the row. (Other tools use the row's `tool_args` instead.)
    let name = row.tool_name.to_lowercase();
    let todos = if row.kind == RowKind::Tool
        && matches!(name.as_str(), "todoread" | "todowrite" | "todo")
    {
        row.tool_input.get("todos").and_then(|v| v.as_array())
    } else {
        None
    };
    state = mix_u64(state, todos.map_or(0, |array| array.len() as u64 + 1));
    if let Some(first) = todos.and_then(|array| array.first()) {
        state = mix_str(state, &first.to_string());
    }
    state
}
#[allow(dead_code)]
/// Where a block of chat rows lives in the cached transcript. `start` is the
/// first visual row and `len` covers every visual row the block appended,
/// including any trailing spacing row, so consecutive blocks tile the output
/// without overlaps or gaps (until the trailing-blank trim at the very end).
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
struct BlockExtent {
    start: usize,
    len: usize,
    /// First chat-row index of the block.
    row_start: usize,
    /// Number of chat rows the block covers (1 for lone rows, the run length
    /// for instruction notices and grouped runs, and 1 per member when a
    /// groupable run collapsed to individual rows).
    row_count: usize,
    /// Index in `Transcript::anchors` of the block's first anchor.
    anchor_index: usize,
    anchor_count: usize,
}

#[derive(Default)]
pub struct TranscriptCache {
    view: Option<ViewSignature>,
    /// Signatures of the chat rows from the last update, in row order.
    signatures: Vec<u64>,
    /// Block extents from the last update, in order. Blocks tile the
    /// transcript rows plus `trimmed_tail`.
    blocks: Vec<BlockExtent>,
    /// Trailing blank visual rows produced by the last suffix build that the
    /// shared trailing-blank trim removed from `transcript.rows`. They are
    /// kept aside (not re-attached) so a later splice can resume from the
    /// untrimmed end without re-laying out any prefix row.
    trimmed_tail: Vec<RowLine>,
    /// The trimmed projection returned to callers. This is the canonical
    /// storage: prefix rows are kept in place across updates instead of being
    /// cloned out of a separate untrimmed buffer.
    transcript: Transcript,
}

#[allow(dead_code)]
impl TranscriptCache {
    pub fn new() -> Self {
        TranscriptCache::default()
    }

    /// Return the transcript for `rows` under `opts`, reusing previous work when possible.
    pub fn update<'a>(
        &'a mut self,
        rows: &[ChatRow],
        opts: &ViewOptions,
        expanded: &dyn Fn(u64) -> Option<bool>,
    ) -> &'a Transcript {
        let view = ViewSignature::from_opts(opts);
        let theme = detect_theme();

        // O(rows) cheap signatures: no string hashing beyond a few boundary
        // bytes and no allocations per row.
        let new_signatures: Vec<u64> = rows
            .iter()
            .map(|row| row_signature(row, expanded(row.ui_key)))
            .collect();

        if self.view != Some(view) {
            // Layout options changed: rebuild everything.
            self.rebuild(rows, opts, &theme, expanded);
            self.view = Some(view);
            self.signatures = new_signatures;
            return &self.transcript;
        }

        // First chat row whose signature differs, or the first new row.
        let old_len = self.signatures.len();
        let mut k = 0usize;
        while k < old_len && k < new_signatures.len() && self.signatures[k] == new_signatures[k] {
            k += 1;
        }
        if k == old_len && k == new_signatures.len() {
            // Nothing changed at all.
            return &self.transcript;
        }

        // Find the first row of the block containing `k`. When rows were
        // Find the first row that must be re-laid out: the start of the old
        // block that overlaps row `k` (blocks may have grouped several rows),
        // then walk back over the run of same-kind rows in the new rows — the
        // same two predicates `append_rows` groups by: consecutive instruction
        // notices and consecutive groupable leaves.
        let mut j = k.min(rows.len());
        if let Some(block) = self
            .blocks
            .iter()
            .find(|block| block.row_start <= j && j < block.row_start + block.row_count)
        {
            j = j.min(block.row_start);
        } else if j == rows.len() && j > 0 {
            if let Some(block) = self.blocks.iter().rev().find(|block| block.row_start < j) {
                j = block.row_start;
            }
        }
        while j > 0 && j < rows.len() && same_block(&rows[j - 1], &rows[j], opts) {
            j -= 1;
        }
        let row_start = j;

        // Keep the blocks strictly before row `row_start`; they tile the
        // untrimmed visual rows, so the prefix ends exactly where the first
        // dropped block starts. Blocks stamped after the last update's trim
        // still point past the trimmed end; re-attach the trailing blanks so
        // `len`, `start` and the anchors stay in untrimmed coordinates.
        self.restore_trimmed_tail();
        let kept_blocks = self
            .blocks
            .iter()
            .position(|block| block.row_start + block.row_count > row_start)
            .unwrap_or(self.blocks.len());
        let prefix_rows = self
            .blocks
            .get(kept_blocks)
            .map(|block| block.start)
            .unwrap_or(self.transcript.rows.len());
        let prefix_anchors = self
            .blocks
            .get(kept_blocks)
            .map(|block| block.anchor_index)
            .unwrap_or(self.transcript.anchors.len());
        let prefix_rows = prefix_rows.min(self.transcript.rows.len());
        let prefix_anchors = prefix_anchors.min(self.transcript.anchors.len());
        // Drop the suffix in place: truncating keeps the prefix rows' and
        // anchors' allocations, so nothing is cloned.
        self.transcript.rows.truncate(prefix_rows);
        self.transcript.anchors.truncate(prefix_anchors);
        self.blocks.truncate(kept_blocks);

        self.rebuild_suffix(rows, row_start, opts, &theme, expanded);
        self.trim_trailing_tail();

        self.view = Some(view);
        self.signatures = new_signatures;
        &self.transcript
    }

    /// Re-attach the trailing blank rows the last update moved into
    /// `trimmed_tail`, putting `transcript.rows.len()` back to the untrimmed
    /// extent that `blocks` and `anchors` describe.
    fn restore_trimmed_tail(&mut self) {
        if !self.trimmed_tail.is_empty() {
            self.transcript.rows.append(&mut self.trimmed_tail);
        }
    }

    /// Move trailing blank rows off the end of `transcript.rows` into
    /// `trimmed_tail` (popped in reverse order; `restore_trimmed_tail` puts
    /// them back). The public transcript therefore matches
    /// `build_transcript`'s trimmed rows while the untrimmed extent of the
    /// last blocks stays recoverable.
    fn trim_trailing_tail(&mut self) {
        self.trimmed_tail.clear();
        while self
            .transcript
            .rows
            .last()
            .map(|row| row.is_spacing)
            .unwrap_or(false)
        {
            if let Some(row) = self.transcript.rows.pop() {
                self.trimmed_tail.push(row);
            }
        }
    }

    /// Lay out `rows[row_start..]` and append its block extents, in order,
    /// after the unchanged prefix blocks already recorded.
    fn rebuild_suffix(
        &mut self,
        rows: &[ChatRow],
        row_start: usize,
        opts: &ViewOptions,
        theme: &Theme,
        expanded: &dyn Fn(u64) -> Option<bool>,
    ) {
        let mut index = row_start;
        while index < rows.len() {
            let start = self.transcript.rows.len();
            let anchor_index = self.transcript.anchors.len();
            let row = &rows[index];
            if is_instruction_notice(row) {
                let mut end = index;
                while end < rows.len() && is_instruction_notice(&rows[end]) {
                    end += 1;
                }
                let members: Vec<usize> = (index..end).collect();
                let key = row.ui_key;
                let block = instructions_group(&members, rows, opts, theme, expanded);
                let block_len = block.len();
                self.transcript.rows.extend(block);
                self.transcript.anchors.push((key, start, block_len));
                if block_len > 0
                    && !self
                        .transcript
                        .rows
                        .last()
                        .map(|line| line.is_spacing)
                        .unwrap_or(false)
                {
                    self.transcript.rows.push(RowLine {
                        spans: Vec::new(),
                        ui_key: key,
                        is_spacing: true,
                    });
                }
                let len = self.transcript.rows.len() - start;
                self.blocks.push(BlockExtent {
                    start,
                    len,
                    row_start: index,
                    row_count: end - index,
                    anchor_index,
                    anchor_count: 1,
                });
                index = end;
                continue;
            }
            if is_groupable_leaf(row, opts) {
                let mut end = index;
                while end < rows.len() && is_groupable_leaf(&rows[end], opts) {
                    end += 1;
                }
                let members: Vec<usize> = (index..end).collect();
                if let Some(block) = run_group(members.clone(), rows, opts, theme, expanded) {
                    let key = row.ui_key;
                    let block_len = block.len();
                    self.transcript.rows.extend(block);
                    self.transcript.anchors.push((key, start, block_len));
                    if block_len > 0
                        && !self
                            .transcript
                            .rows
                            .last()
                            .map(|line| line.is_spacing)
                            .unwrap_or(false)
                    {
                        self.transcript.rows.push(RowLine {
                            spans: Vec::new(),
                            ui_key: key,
                            is_spacing: true,
                        });
                    }
                    let len = self.transcript.rows.len() - start;
                    self.blocks.push(BlockExtent {
                        start,
                        len,
                        row_start: index,
                        row_count: end - index,
                        anchor_index,
                        anchor_count: 1,
                    });
                } else {
                    for member in &members {
                        self.push_single(*member, &rows[*member], opts);
                    }
                }
                index = end;
                continue;
            }
            self.push_single(index, row, opts);
            index += 1;
        }
    }

    fn push_single(&mut self, row_index: usize, row: &ChatRow, opts: &ViewOptions) {
        let start = self.transcript.rows.len();
        let anchor_index = self.transcript.anchors.len();
        let block = render_single(row, opts);
        let block_len = block.len();
        let key = row.ui_key;
        self.transcript.rows.extend(block);
        self.transcript.anchors.push((key, start, block_len));
        let len = self.transcript.rows.len() - start;
        self.blocks.push(BlockExtent {
            start,
            len,
            row_start: row_index,
            row_count: 1,
            anchor_index,
            anchor_count: 1,
        });
    }

    fn rebuild(
        &mut self,
        rows: &[ChatRow],
        opts: &ViewOptions,
        theme: &Theme,
        expanded: &dyn Fn(u64) -> Option<bool>,
    ) {
        self.transcript.rows.clear();
        self.transcript.anchors.clear();
        self.trimmed_tail.clear();
        self.blocks.clear();
        self.rebuild_suffix(rows, 0, opts, theme, expanded);
        // `build_transcript` drops leading blanks before trailing ones; nothing
        // a row renderer emits can start with a spacing row, but mirror the
        // trim anyway so `update` stays byte-identical if that ever changes.
        while self
            .transcript
            .rows
            .first()
            .map(|row| row.is_spacing)
            .unwrap_or(false)
        {
            self.transcript.rows.remove(0);
        }
        self.trim_trailing_tail();
    }
}

#[allow(dead_code)]
fn same_block(a: &ChatRow, b: &ChatRow, opts: &ViewOptions) -> bool {
    (is_instruction_notice(a) && is_instruction_notice(b))
        || (is_groupable_leaf(a, opts) && is_groupable_leaf(b, opts))
}

/// Return visual-row spans for a single chat row in isolation (used by tests).
#[cfg(test)]
pub fn render_row(row: &ChatRow, opts: &ViewOptions, theme: &Theme) -> Transcript {
    let _ = theme;
    let mut rows = render_single(row, opts);
    trim_blank_rows(&mut rows);
    let count = rows.len();
    Transcript {
        rows,
        anchors: vec![(row.ui_key, 0, count)],
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Paint the visible window into `area`, scrolled so row `scroll` is the top line.
pub fn draw_transcript(
    buf: &mut Buffer,
    area: Rect,
    transcript: &Transcript,
    scroll: usize,
    theme: &Theme,
) -> usize {
    ui::fill(buf, area, theme.bg_base);
    if area.width == 0 || area.height == 0 {
        return 0;
    }
    let height = area.height as usize;
    let max_scroll = transcript.rows.len().saturating_sub(height);
    let scroll = scroll.min(max_scroll);
    for visible in 0..height {
        let index = scroll + visible;
        let Some(row) = transcript.rows.get(index) else {
            break;
        };
        if row.is_spacing {
            continue;
        }
        let y = area.top() as i32 + visible as i32;
        ui::draw_line(
            buf,
            area,
            area.left() as i32,
            y,
            &row.spans,
            theme.text_base,
            theme.bg_base,
        );
    }
    max_scroll
}

#[cfg(test)]
pub fn row_visual_span(transcript: &Transcript, ui_key: u64) -> Option<(usize, usize)> {
    transcript
        .anchors
        .iter()
        .find(|(key, _, _)| *key == ui_key)
        .map(|(_, start, len)| (*start, *len))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ChatRow, RowImage, RowKind};
    use serde_json::json;

    fn opts(width: usize) -> ViewOptions {
        ViewOptions {
            thinking_visible: false,
            group_exploration: true,
            verbosity: Verbosity::Low,
            show_timestamps: false,
            animations: false,
            width,
        }
    }

    fn no_expand() -> impl Fn(u64) -> Option<bool> {
        |_| None
    }

    fn text_of(transcript: &Transcript) -> String {
        transcript
            .rows
            .iter()
            .map(|row| {
                row.spans
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn user_card_draws_box() {
        let row = ChatRow::new(RowKind::User, "hello");
        let transcript = build_transcript(&[row], &opts(60), &no_expand());
        let text = text_of(&transcript);
        assert!(text.contains('╭'), "missing top border: {text}");
        assert!(text.contains("hello"), "missing body: {text}");
        assert!(text.contains('╰'), "missing bottom border: {text}");
    }

    #[test]
    fn shell_output_collapses_to_ten_lines() {
        let mut row = ChatRow::new(RowKind::Tool, "");
        row.tool_name = "bash".into();
        row.tool_detail = "seq 20".into();
        row.tool_output = Some(
            (1..=20)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let theme = Theme::dark();
        let transcript = render_row(&row, &opts(80), &theme);
        let text = text_of(&transcript);
        let gutters = text
            .lines()
            .filter(|line| line.trim_start().starts_with('┃'))
            .count();
        assert!(gutters <= 10, "too many gutter lines: {gutters}\n{text}");
        // The collapsing marker rides in its own gutter row and colours the
        // omitted count muted.
        let marker = "11 earlier lines";
        let marked = transcript.rows.iter().any(|line| {
            line.spans.iter().any(|span| {
                span.text.contains(marker)
                    && span.fg == Some(theme.text_muted)
                    && span.bg == Some(theme.bg_raised)
            })
        });
        assert!(marked, "missing marker: {text}");
    }

    #[test]
    fn collapsed_exploration_header_counts() {
        let mut read1 = ChatRow::new(RowKind::Tool, "");
        read1.tool_name = "read".into();
        read1.tool_args = "src/a.rs".into();
        let mut read2 = ChatRow::new(RowKind::Tool, "");
        read2.tool_name = "read".into();
        read2.tool_args = "src/b.rs".into();
        let mut grep = ChatRow::new(RowKind::Tool, "");
        grep.tool_name = "grep".into();
        grep.tool_args = "fn main".into();
        let rows = vec![read1, read2, grep];

        let transcript = build_transcript(&rows, &opts(80), &no_expand());
        let text = text_of(&transcript);
        assert!(
            text.contains("Explored: 2 reads, 1 search"),
            "missing counts: {text}"
        );

        let expand = |_key: u64| Some(true);
        let expanded = build_transcript(&rows, &opts(80), &expand);
        let text = text_of(&expanded);
        assert!(text.contains("Read "), "children missing: {text}");
    }

    #[test]
    fn hidden_thinking_groups_with_steps() {
        let mut first = ChatRow::new(RowKind::Assistant, "");
        first.thinking = "first thought".into();
        let mut second = ChatRow::new(RowKind::Assistant, "");
        second.thinking = "second thought".into();
        let rows = vec![first, second];

        let hidden = build_transcript(&rows, &opts(80), &no_expand());
        let text = text_of(&hidden);
        assert!(text.contains("Thought"), "missing header: {text}");
        assert!(text.contains("2 steps"), "missing steps: {text}");

        let mut visible_opts = opts(80);
        visible_opts.thinking_visible = true;
        let visible = build_transcript(&rows, &visible_opts, &no_expand());
        let visible_text = text_of(&visible);
        assert!(
            visible_text.contains("first thought") && visible_text.contains("second thought"),
            "thinking hidden: {visible_text}"
        );
    }

    #[test]
    fn todo_render_markers() {
        let mut row = ChatRow::new(RowKind::Tool, "");
        row.tool_name = "todowrite".into();
        row.tool_input = json!({
            "todos": [
                {"content": "done thing", "status": "completed"},
                {"content": "doing thing", "status": "in_progress"},
                {"content": "todo thing", "status": "pending"}
            ]
        });
        let transcript = render_row(&row, &opts(80), &Theme::dark());
        let text = text_of(&transcript);
        assert!(text.contains('✓'), "missing completed marker: {text}");
        assert!(text.contains('•'), "missing in-progress marker: {text}");
        assert!(text.contains('○'), "missing pending marker: {text}");
        assert!(text.contains("# Todos"), "missing title: {text}");
    }

    #[test]
    fn assistant_footer_shows_model() {
        let mut row = ChatRow::new(RowKind::Assistant, "hello");
        row.model = Some("anthropic/claude-sonnet-4".into());
        row.output_tokens = Some(120);
        let transcript = render_row(&row, &opts(80), &Theme::dark());
        let text = text_of(&transcript);
        assert!(text.contains("claude-sonnet-4"), "missing model: {text}");
        assert!(text.contains("120 tok"), "missing tokens: {text}");
    }

    #[test]
    fn draw_transcript_clamps_scroll() {
        let rows: Vec<RowLine> = (0..30)
            .map(|index| RowLine {
                spans: vec![Span::new(format!("row {index}"))],
                ui_key: index as u64,
                is_spacing: false,
            })
            .collect();
        let transcript = Transcript {
            rows,
            anchors: Vec::new(),
        };
        let area = Rect::new(0, 0, 20, 10);
        let mut buf = Buffer::empty(area);
        let theme = Theme::dark();
        let max = draw_transcript(&mut buf, area, &transcript, 100, &theme);
        assert_eq!(max, 20);
    }

    #[test]
    fn error_row_uses_error_color() {
        let row = ChatRow::new(RowKind::Error, "boom");
        let theme = Theme::dark();
        let transcript = render_row(&row, &opts(80), &theme);
        let has_error = transcript
            .rows
            .iter()
            .flat_map(|row| row.spans.iter())
            .any(|span| span.fg == Some(theme.error));
        assert!(
            has_error,
            "error row not colored: {:?}",
            text_of(&transcript)
        );
    }

    // -----------------------------------------------------------------------
    // TranscriptCache
    // -----------------------------------------------------------------------

    fn assert_cache_matches_full(
        cache: &mut TranscriptCache,
        rows: &[ChatRow],
        opts: &ViewOptions,
        expanded: &dyn Fn(u64) -> Option<bool>,
        step: &str,
    ) {
        let cached = cache.update(rows, opts, expanded).clone();
        let full = build_transcript(rows, opts, expanded);
        let first_diff = cached
            .rows
            .iter()
            .zip(full.rows.iter())
            .position(|(a, b)| a != b)
            .or_else(|| {
                (cached.rows.len() != full.rows.len())
                    .then_some(cached.rows.len().min(full.rows.len()))
            });
        assert!(
            first_diff.is_none(),
            "rows mismatch after {step} at {:?}: len cache={} full={}; cache={:?} full={:?}",
            first_diff,
            cached.rows.len(),
            full.rows.len(),
            first_diff.and_then(|i| cached.rows.get(i)),
            first_diff.and_then(|i| full.rows.get(i)),
        );
        assert_eq!(
            cached.anchors, full.anchors,
            "anchors mismatch after {step}: cache={:?} full={:?}",
            cached.anchors, full.anchors
        );
        assert_eq!(cached, full, "transcript mismatch after {step}");
    }

    /// One mixed stream covering every row kind, grouping run and collapse
    /// path: user card, streaming assistant, finalised assistant with footer,
    /// exploration tools, thinking-only rows, instruction notices, shell with
    /// output, todo, error, notice, diagnostics.
    fn seed_rows() -> Vec<ChatRow> {
        let mut rows: Vec<ChatRow> = Vec::new();

        let mut user = ChatRow::new(
            RowKind::User,
            "please read the files and check the todo list",
        );
        user.images = vec![RowImage {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        }];
        rows.push(user);

        // A streaming assistant row that is later appended to and finalised.
        let mut assistant = ChatRow::new(RowKind::Assistant, "Working on it: ");
        assistant.thinking = "Considering the task".into();
        assistant.streaming = true;
        rows.push(assistant);

        // Exploration run (grouped when group_exploration is on).
        for (name, args) in [
            ("read", "src/a.rs"),
            ("read", "src/b.rs"),
            ("grep", "fn main"),
        ] {
            let mut tool = ChatRow::new(RowKind::Tool, "");
            tool.tool_name = name.into();
            tool.tool_args = args.into();
            tool.streaming = true;
            rows.push(tool);
        }

        // Hidden thinking rows (thinking_visible == false) group together.
        for text in ["first thought", "second thought"] {
            let mut thought = ChatRow::new(RowKind::Assistant, "");
            thought.thinking = text.into();
            thought.model = Some("anthropic/claude-sonnet-4".into());
            rows.push(thought);
        }

        // Instruction notices group together.
        rows.push(ChatRow::new(
            RowKind::Notice,
            "Instructions from ~/AGENTS.md loaded",
        ));
        rows.push(ChatRow::new(RowKind::Notice, "Loaded ~/CLAUDE.md"));

        // Block tool with output.
        let mut shell = ChatRow::new(RowKind::Tool, "");
        shell.tool_name = "bash".into();
        shell.tool_detail = "seq 30".into();
        shell.tool_output = Some(
            (1..=30)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        shell.streaming = true;
        rows.push(shell);

        // Todo row (reads tool_input["todos"]).
        let mut todo = ChatRow::new(RowKind::Tool, "");
        todo.tool_name = "todowrite".into();
        todo.tool_input = json!({
            "todos": [
                {"content": "done thing", "status": "completed"},
                {"content": "doing thing", "status": "in_progress"}
            ]
        });
        rows.push(todo);

        // A finalized assistant row with a footer.
        let mut final_assistant = ChatRow::new(RowKind::Assistant, "All done here.");
        final_assistant.model = Some("anthropic/claude-sonnet-4".into());
        final_assistant.output_tokens = Some(120);
        final_assistant.elapsed = Some(1.25);
        rows.push(final_assistant);

        // Error + diagnostic notice + diagnostic tool.
        rows.push(ChatRow::new(RowKind::Error, "something blew up"));
        rows.push(ChatRow::new(
            RowKind::Notice,
            "<feather-runtime-diagnostic>runtime diagnostic line</feather-runtime-diagnostic>",
        ));
        let mut diagnostics = ChatRow::new(RowKind::Tool, "");
        diagnostics.tool_name = "diagnostics".into();
        diagnostics.tool_args = "src/a.rs".into();
        diagnostics.streaming = true;
        rows.push(diagnostics);

        // Trailing exploration tools so there's a tail block to splice.
        for (name, args) in [("webfetch", "https://example.com"), ("glob", "**/*.rs")] {
            let mut tool = ChatRow::new(RowKind::Tool, "");
            tool.tool_name = name.into();
            tool.tool_args = args.into();
            rows.push(tool);
        }

        rows
    }

    fn expanded_for(keys: &[u64]) -> impl Fn(u64) -> Option<bool> + '_ {
        move |key: u64| keys.contains(&key).then_some(true)
    }

    #[test]
    fn cache_matches_full_build_through_many_mutations() {
        let mut cache = TranscriptCache::new();
        let mut rows = seed_rows();
        let mut opts = opts(80);
        let mut expanded_keys: Vec<u64> = Vec::new();
        let mut step = 0usize;

        // First update: everything built fresh.
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "initial");
        }

        // Unchanged update: the cache must return the same transcript.
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "unchanged");
        }

        // Append chars to the last streaming assistant row's text and
        // thinking, flip streaming, and finalize by replacing both.
        let assistant_index = rows
            .iter()
            .position(|row| row.kind == RowKind::Assistant && row.streaming)
            .unwrap();
        for suffix in ["a", "bc", "\nsecond line", " and more text"] {
            rows[assistant_index].text.push_str(suffix);
            rows[assistant_index].thinking.push_str(suffix);
            step += 1;
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(
                &mut cache,
                &rows,
                &opts,
                &expanded,
                &format!("append chars {step}"),
            );
        }
        rows[assistant_index].streaming = false;
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "flip streaming");
        }
        rows[assistant_index].text = "Final answer text".into();
        rows[assistant_index].thinking = "Final thought".into();
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "finalize last");
        }

        // Change tool_output on a shell tool (grow, then shrink to same-length
        // different content to exercise the content probe).
        let shell_index = rows
            .iter()
            .position(|row| row.kind == RowKind::Tool && row.tool_name == "bash")
            .unwrap();
        rows[shell_index].tool_output = Some("only one line".into());
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "change tool_output");
        }
        rows[shell_index].tool_output = Some("only ONE line".into());
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(
                &mut cache,
                &rows,
                &opts,
                &expanded,
                "same-length tool_output replacement",
            );
        }

        // Flip `expanded` on a middle row (a shell row is shown in full).
        rows[shell_index].expanded = true;
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "flip expanded");
        }

        // Flip `group_expanded` on a middle tool row.
        let middle_tool = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.kind == RowKind::Tool && row.tool_name == "read")
            .map(|(index, _)| index)
            .unwrap();
        rows[middle_tool].group_expanded = Some(true);
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "flip group_expanded");
        }

        // Flip `expanded` via the callback for a middle row.
        expanded_keys.push(rows[middle_tool + 1].ui_key);
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(
                &mut cache,
                &rows,
                &opts,
                &expanded,
                "flip callback expanded",
            );
        }

        // Toggle view options one at a time.
        for (label, mutate) in [
            (
                "verbosity medium",
                (|o: &mut ViewOptions| o.verbosity = Verbosity::Medium) as fn(&mut ViewOptions),
            ),
            ("verbosity high", |o: &mut ViewOptions| {
                o.verbosity = Verbosity::High
            }),
            ("verbosity low", |o: &mut ViewOptions| {
                o.verbosity = Verbosity::Low
            }),
            ("timestamps", |o: &mut ViewOptions| o.show_timestamps = true),
            ("timestamps off", |o: &mut ViewOptions| {
                o.show_timestamps = false
            }),
            ("thinking visible", |o: &mut ViewOptions| {
                o.thinking_visible = true
            }),
            ("thinking hidden", |o: &mut ViewOptions| {
                o.thinking_visible = false
            }),
            ("no grouping", |o: &mut ViewOptions| {
                o.group_exploration = false
            }),
            ("grouping", |o: &mut ViewOptions| o.group_exploration = true),
            ("narrow", |o: &mut ViewOptions| o.width = 40),
            ("wide", |o: &mut ViewOptions| o.width = 120),
            ("animations", |o: &mut ViewOptions| o.animations = true),
        ] {
            mutate(&mut opts);
            step += 1;
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, label);
        }

        // Pop a row from the end, then truncate to fewer rows, then truncate
        // right into the middle of a grouped run.
        rows.pop();
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "pop last");
        }
        for keep in [rows.len().saturating_sub(3), 8, 5, 1, 0] {
            rows.truncate(keep);
            step += 1;
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(
                &mut cache,
                &rows,
                &opts,
                &expanded,
                &format!("truncate {keep}"),
            );
        }

        // Re-append rows (grow back from empty), including notices and
        // groupable runs, to exercise the append path from a small cache.
        rows = seed_rows();
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "re-append seed rows");
        }

        // Append a new row on the end.
        let mut extra = ChatRow::new(RowKind::Assistant, "");
        extra.thinking = "late thought".into();
        extra.streaming = true;
        rows.push(extra);
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "append one row");
        }
        rows.last_mut().unwrap().thinking.push_str(" more");
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "append to new row");
        }

        // Change a todo row's tool_input and a row's ui_key.
        let todo_index = rows
            .iter()
            .position(|row| row.tool_name == "todowrite")
            .unwrap();
        rows[todo_index].tool_input = json!({"todos": []});
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "todo emptied");
        }
        rows[todo_index].ui_key = 424242;
        step += 1;
        {
            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(&mut cache, &rows, &opts, &expanded, "ui_key changed");
        }
        let _ = step;
    }

    #[test]
    fn cache_splices_trailing_rows_without_rebuilding_prefix() {
        let mut cache = TranscriptCache::new();
        let mut rows = seed_rows();
        let opts = opts(80);
        let expanded = no_expand();

        let first = cache.update(&rows, &opts, &expanded).clone();
        assert_eq!(first, build_transcript(&rows, &opts, &expanded));

        // Appending to the last row must keep the earlier anchors untouched,
        // and the result must still be identical to a full build.
        let last = rows.len() - 1;
        rows[last].tool_args.push_str("/extra/path");
        let cached = cache.update(&rows, &opts, &expanded).clone();
        let full = build_transcript(&rows, &opts, &expanded);
        assert_eq!(cached, full, "cached transcript diverged after tail edit");

        // The cached transcript is itself a valid source for drawing/anchors.
        let key = rows[last].ui_key;
        assert_eq!(
            row_visual_span(&cached, key),
            row_visual_span(&full, key),
            "tail row anchor diverged"
        );
        // And a few earlier anchors agree too.
        for row in rows.iter().take(4) {
            assert_eq!(
                row_visual_span(&cached, row.ui_key),
                row_visual_span(&full, row.ui_key),
                "anchor diverged for key {}",
                row.ui_key
            );
        }

        // An unchanged update returns an equal transcript.
        let again = cache.update(&rows, &opts, &expanded).clone();
        assert_eq!(again, full);
    }

    /// A suffix-only update must move the unchanged prefix rows instead of
    /// cloning them. The heap buffers backing a prefix row's spans and the
    /// backing buffer of `transcript.anchors` must therefore keep the same
    /// addresses across the update (the outer `Vec`s may reallocate, but the
    /// inner allocations are only copied if the prefix row was deep-cloned).
    #[test]
    fn cache_splice_keeps_prefix_allocations() {
        let mut cache = TranscriptCache::new();
        let mut rows = seed_rows();
        let opts = opts(80);
        let expanded = no_expand();

        cache.update(&rows, &opts, &expanded);
        // The first row is the user card's top border, a non-spacing row in
        // the unchanged prefix.
        let prefix_row = |rows: &[RowLine]| -> *const u8 {
            let row = &rows[0];
            assert!(!row.spans.is_empty(), "prefix row lost its spans");
            let span = &row.spans[0];
            assert!(!span.text.is_empty(), "prefix span lost its text");
            span.text.as_ptr()
        };
        let row_span_ptr = prefix_row(&cache.transcript.rows);
        let span_table_ptr = cache.transcript.rows[0].spans.as_ptr() as *const Span;
        let anchors_ptr = cache.transcript.anchors.as_ptr();
        let anchors_len = cache.transcript.anchors.len();
        assert!(anchors_len > 8, "seed should have many anchors");

        // Grow the last row's tool args: only the trailing block is re-laid out.
        let last = rows.len() - 1;
        rows[last].tool_args.push_str("/extra/path");
        cache.update(&rows, &opts, &expanded);

        assert_eq!(
            prefix_row(&cache.transcript.rows),
            row_span_ptr,
            "prefix row text was reallocated/cloned by the splice"
        );
        assert_eq!(
            cache.transcript.rows[0].spans.as_ptr() as *const Span,
            span_table_ptr,
            "prefix row span table was reallocated/cloned by the splice"
        );
        // Anchors for the untouched prefix stay at the same addresses: the
        // anchor vector is truncated in place, not rebuilt from a clone.
        for (offset, anchor) in cache.transcript.anchors[..anchors_len - 1]
            .iter()
            .enumerate()
        {
            let current = anchor as *const (u64, usize, usize);
            assert_eq!(
                current,
                unsafe { anchors_ptr.add(offset) },
                "anchor {offset} was moved by the splice"
            );
        }
        assert_eq!(
            cache.transcript.anchors.as_slice(),
            build_transcript(&rows, &opts, &expanded).anchors.as_slice(),
            "cached anchors diverged"
        );
    }

    /// Deterministic pseudo-random mutation walk over the seed rows with an
    /// LCG, checking every single step against `build_transcript`.
    #[test]
    fn cache_matches_full_build_under_randomized_mutations() {
        let mut state: u64 = 0x5eed_1234_abcd_9876;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u32
        };

        let mut cache = TranscriptCache::new();
        let mut rows = seed_rows();
        let mut opts = opts(80);
        let mut expanded_keys: Vec<u64> = Vec::new();

        for step in 0..400u32 {
            let roll = next() % 100;
            match roll {
                0..=24 if !rows.is_empty() => {
                    // Touch a random row's text/thinking/tool_output.
                    let index = next() as usize % rows.len();
                    match next() % 4 {
                        0 => rows[index].text.push_str(" x"),
                        1 => rows[index].thinking.push_str("思考"),
                        2 => {
                            let out = rows[index].tool_output.clone().unwrap_or_default();
                            rows[index].tool_output = Some(format!("{out}\n尾 tail"));
                        }
                        _ => rows[index].streaming = !rows[index].streaming,
                    }
                }
                25..=34 if !rows.is_empty() => {
                    // Pop a random row (often the last).
                    let index = if next() % 2 == 0 {
                        rows.len() - 1
                    } else {
                        next() as usize % rows.len()
                    };
                    rows.remove(index);
                }
                35..=44 => {
                    // Truncate to a random prefix.
                    let keep = next() as usize % (rows.len() + 1);
                    rows.truncate(keep);
                }
                45..=59 => {
                    // Append a random row kind.
                    let mut row = match next() % 5 {
                        0 => ChatRow::new(RowKind::User, format!("user {step}")),
                        1 | 2 => {
                            let mut r = ChatRow::new(RowKind::Assistant, format!("answer {step}"));
                            r.thinking = format!("thought {step}");
                            r.streaming = next() % 2 == 0;
                            r.model = (next() % 2 == 0).then(|| "openai/gpt-5".to_string());
                            r
                        }
                        3 => {
                            let names = ["read", "grep", "bash", "webfetch", "todowrite"];
                            let mut r = ChatRow::new(RowKind::Tool, "");
                            r.tool_name = names[next() as usize % names.len()].into();
                            r.tool_args = format!("arg-{}", next() % 7);
                            r.streaming = next() % 2 == 0;
                            r.tool_output = (next() % 2 == 0).then(|| format!("out {step}"));
                            if r.tool_name == "todowrite" {
                                r.tool_input = json!({"todos": [{"content": format!("t{step}"), "status": "pending"}]});
                            }
                            r
                        }
                        _ => {
                            let n = next() % 3;
                            let text = match n {
                                0 => format!("Instructions from ~/x{step}.md"),
                                1 => format!("Loaded ~/y{step}.md"),
                                _ => format!("notice {step}"),
                            };
                            ChatRow::new(RowKind::Notice, text)
                        }
                    };
                    row.ui_key = 100_000 + step as u64;
                    rows.push(row);
                }
                60..=69 if !rows.is_empty() => {
                    // Flip `expanded`, `group_expanded` or toggle callback expansion.
                    let index = next() as usize % rows.len();
                    match next() % 3 {
                        0 => rows[index].expanded = !rows[index].expanded,
                        1 => rows[index].group_expanded = Some(next() % 2 == 0),
                        _ => {
                            let key = rows[index].ui_key;
                            if let Some(pos) = expanded_keys.iter().position(|k| *k == key) {
                                expanded_keys.remove(pos);
                            } else {
                                expanded_keys.push(key);
                            }
                        }
                    }
                }
                70..=79 => {
                    // Toggle a view option.
                    match next() % 5 {
                        0 => opts.thinking_visible = !opts.thinking_visible,
                        1 => opts.group_exploration = !opts.group_exploration,
                        2 => {
                            opts.verbosity = match next() % 3 {
                                0 => Verbosity::Low,
                                1 => Verbosity::Medium,
                                _ => Verbosity::High,
                            }
                        }
                        3 => opts.show_timestamps = !opts.show_timestamps,
                        _ => {
                            opts.width = [20, 40, 80, 120][next() as usize % 4];
                        }
                    }
                }
                80..=89 if !rows.is_empty() => {
                    // Shrink a string with a same-length replacement.
                    let index = next() as usize % rows.len();
                    if rows[index].text.len() >= 2 {
                        let len = rows[index].text.len();
                        let prefix: String = rows[index]
                            .text
                            .chars()
                            .next()
                            .map(|c| c.to_string())
                            .unwrap_or_default();
                        rows[index].text = format!("{prefix}{}", "z".repeat(len - prefix.len()));
                    }
                }
                90..=94 if !rows.is_empty() => {
                    // Finalize the last row.
                    if let Some(last) = rows.last_mut() {
                        last.streaming = false;
                        last.stop_reason = Some(feather_core::message::StopReason::Stop);
                        last.output_tokens = Some(next() as u64 % 500);
                        last.elapsed = Some((next() % 5000) as f64 / 1000.0);
                    }
                }
                _ => {
                    // Reset to the seed.
                    rows = seed_rows();
                }
            }

            let expanded = expanded_for(&expanded_keys);
            assert_cache_matches_full(
                &mut cache,
                &rows,
                &opts,
                &expanded,
                &format!("random step {step} (roll {roll})"),
            );
        }
    }
}
