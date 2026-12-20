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
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub rows: Vec<RowLine>,
    /// Per-chat-row visual extents: (ui_key, first row index, row count).
    pub anchors: Vec<(u64, usize, usize)>,
}

#[derive(Clone, Debug)]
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

/// Build the full transcript from projected chat rows.
pub fn build_transcript(
    rows: &[ChatRow],
    opts: &ViewOptions,
    expanded: &dyn Fn(u64) -> Option<bool>,
) -> Transcript {
    let theme = detect_theme();
    let mut out: Vec<RowLine> = Vec::new();
    let mut anchors: Vec<(u64, usize, usize)> = Vec::new();
    let mut index = 0usize;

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
            let block = instructions_group(&members, rows, opts, &theme, expanded);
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
            if let Some(block) = run_group(members.clone(), rows, opts, &theme, expanded) {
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

    trim_blank_rows(&mut out);
    Transcript { rows: out, anchors }
}

/// Return visual-row spans for a single chat row in isolation (used by tests).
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

pub fn row_visual_span(transcript: &Transcript, ui_key: u64) -> Option<(usize, usize)> {
    transcript
        .anchors
        .iter()
        .find(|(key, _, _)| *key == ui_key)
        .map(|(_, start, len)| (*start, *len))
}

pub fn group_icon(expanded: bool) -> &'static str {
    if expanded {
        "−"
    } else {
        "+"
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ChatRow, RowKind};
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
}
