//! Session sidebar (opencode `routes/session/sidebar.tsx` + its plugin slots).
//!
//! Opencode v2.6.3 lays the sidebar out as a `background.raised.base` column of
//! `SESSION_SIDEBAR_WIDTH` (42) cells with `padding: y 1 / x 2`. The body is a
//! scroll box containing:
//!
//! * the session title (`text.base`, bold, `paddingRight 2`, `paddingBottom 1`),
//! * `sidebar.content` slots — `Context` (`sidebar_context.tsx`) and `Todo`
//!   (`sidebar_todo.tsx` + `component/todo-item.tsx`),
//!
//! and the footer (`sidebar_footer.tsx`) is pinned to the bottom: a blank row at
//! the top of the footer slot, then the working directory rendered through
//! `ui/file-path.tsx` (`maxWidth 38`, `text.muted`).
//!
//! Every number of rows here is derived from that structure rather than from a
//! live flex solver, but the colours, labels, markers and truncation rules are
//! a straight port of the reference.

use crate::format::{compact_number, format_path, money, truncate_width, width};
use crate::theme::{Rgba, Theme};
use crate::ui::{draw_line, fill, line, wrap_text, Line, Span};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// `SESSION_SIDEBAR_WIDTH` — fixed sidebar column width.
pub const SIDEBAR_WIDTH: u16 = 42;
/// `SESSION_SIDEBAR_MAX_WIDTH` — upper bound when a layout widens the panel.
pub const SIDEBAR_MAX_WIDTH: u16 = 72;

/// Left/right padding of the sidebar box (`paddingLeft={2} paddingRight={2}`).
const PAD_X: i32 = 2;
/// Top padding of the sidebar box (`paddingTop={1}`). The matching
/// `paddingBottom={1}` is inherent in the pinned footer slot: the footer keeps
/// one blank spacer row above it and the box bottom edge is the last row.
const PAD_TOP: i32 = 1;
/// Title block reserves two extra columns on the right (`paddingRight={2}`).
const TITLE_PAD_RIGHT: usize = 2;
/// `FilePath maxWidth={38}` in the sidebar footer.
pub const FOOTER_PATH_MAX: usize = 38;

/// One entry of the `todowrite` tool input (opencode `util/todo.ts`).
#[derive(Clone, Debug)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl TodoStatus {
    /// `parseTodos` keeps the four known statuses and falls back to `pending`.
    pub fn parse(s: &str) -> TodoStatus {
        match s {
            "in_progress" => TodoStatus::InProgress,
            "completed" => TodoStatus::Completed,
            "cancelled" => TodoStatus::Cancelled,
            _ => TodoStatus::Pending,
        }
    }

    /// `todoMarker` — unicode variant (Feather always renders unicode).
    pub fn marker(&self) -> &'static str {
        match self {
            TodoStatus::Pending => "[ ]",
            TodoStatus::InProgress => "[•]",
            TodoStatus::Completed => "[✓]",
            TodoStatus::Cancelled => "[-]",
        }
    }
}

/// Everything the sidebar renders for one session.
#[derive(Clone, Debug, Default)]
pub struct SidebarData {
    pub title: String,
    pub context_tokens: u64,
    pub context_limit: u64,
    pub context_percent: Option<f32>,
    pub cost_usd: f64,
    pub cache_hit_percent: Option<f32>,
    pub todos: Vec<TodoItem>,
    pub cwd: Option<String>,
    pub home: Option<String>,
    pub version: Option<String>,
}

/// Paint the sidebar into `area`: raised background first, then the body top
/// down (clipped to whatever fits) and the footer pinned to the bottom row.
pub fn draw_sidebar(buf: &mut Buffer, area: Rect, data: &SidebarData, theme: &Theme) {
    fill(buf, area, theme.bg_raised);
    if area.width == 0 || area.height == 0 {
        return;
    }

    let content_w = sidebar_content_width(area.width);
    let body = sidebar_lines(data, content_w, theme);
    let bottom = area.bottom() as i32;

    let (footer_y, body_limit) = if area.height <= 2 {
        // Not enough room for the footer slot (blank row + path row).
        (None, bottom)
    } else {
        // Footer slot with `gap={1}` / `paddingTop={1}`: one blank row above.
        (Some(bottom - 1), bottom - 2)
    };
    let mut y = area.top() as i32 + PAD_TOP;
    if footer_y.is_some() && y >= body_limit {
        // No body rows at all — do not draw under the footer spacer.
        y = body_limit;
    }
    for line in &body {
        if y >= body_limit {
            break;
        }
        draw_line(
            buf,
            area,
            area.left() as i32 + PAD_X,
            y,
            line,
            theme.text_base,
            theme.bg_raised,
        );
        y += 1;
    }

    if let Some(fy) = footer_y {
        if fy >= area.top() as i32 {
            let footer = footer_line(data, content_w, theme);
            draw_line(
                buf,
                area,
                area.left() as i32 + PAD_X,
                fy,
                &footer,
                theme.text_base,
                theme.bg_raised,
            );
        }
    }
}

/// Body lines (title + context + todos), padded as opencode pads the box.
/// The footer is *not* included — `draw_sidebar` pins it separately.
pub fn sidebar_lines(data: &SidebarData, width: usize, theme: &Theme) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();

    // Title block: bold `text.base`, `paddingRight 2`, then `paddingBottom 1`.
    let title_w = width.saturating_sub(TITLE_PAD_RIGHT).max(1);
    if !data.title.is_empty() {
        for part in wrap_text(&data.title, title_w) {
            out.push(vec![Span::new(part).with_fg(theme.text_base).bold()]);
        }
    }
    out.push(line(""));

    // `sidebar.content` box uses `gap={1}` between slots.
    let context = context_lines(data, width, theme);
    if !context.is_empty() {
        out.extend(context);
        out.push(line(""));
    }

    let todos = todo_lines(data, width, theme);
    if !todos.is_empty() {
        out.extend(todos);
    }

    if !out.is_empty() {
        out.push(line("")); // box `paddingBottom 1`
    }
    out
}

/// Footer: working directory through `FilePath { maxWidth: 38 }` in
/// `text.muted`, with the version right-aligned when it fits.
pub fn footer_line(data: &SidebarData, width: usize, theme: &Theme) -> Line {
    let path_max = width.min(FOOTER_PATH_MAX);
    let path = data.cwd.as_deref().map(|cwd| {
        let formatted = format_path(cwd, Some(cwd), data.home.as_deref());
        if formatted.is_empty() {
            // `format_path` returns "" when the path *is* the cwd; show the raw
            // directory instead of an empty footer.
            format_path(cwd, None, data.home.as_deref())
        } else {
            formatted
        }
    });
    let path_text = match path {
        Some(text) => truncate_file_path(&text, path_max),
        None => String::new(),
    };

    // The footer is one muted `<text>` row: build the string (path, optional
    // right-aligned version) and keep it inside `width` columns.
    let mut text = path_text.clone();
    if let Some(version) = data.version.as_deref().filter(|v| !v.is_empty()) {
        let used = width_of(&path_text);
        let avail = width.saturating_sub(used);
        let vw = width_of(version);
        if vw <= avail && used > 0 {
            // `justifyContent: space-between` inside the padded box.
            text.push_str(&" ".repeat(avail - vw));
            text.push_str(version);
        } else if path_text.is_empty() && avail > 1 {
            // No working directory: the version takes the row on its own.
            text = truncate_width(version, avail);
        }
    }

    if text.is_empty() {
        return Vec::new();
    }
    vec![Span::new(text).with_fg(theme.text_muted)]
}

/// `sidebar_context.tsx`: bold `Context` heading, token usage / percent /
/// cache-hit rows, then the session cost. Empty when there is nothing to show.
pub fn context_lines(data: &SidebarData, width: usize, theme: &Theme) -> Vec<Line> {
    let has_usage = data.context_tokens > 0 || data.context_percent.is_some();
    let has_cost = data.cost_usd > 0.0;
    if !has_usage && !has_cost {
        return Vec::new();
    }

    let mut out: Vec<Line> = Vec::new();
    // `<text fg={theme.text.base}><b>Context</b></text>`
    out.push(vec![Span::new("Context").with_fg(theme.text_base).bold()]);

    if has_usage {
        let mut usage: Vec<Span> = Vec::new();
        usage.push(
            Span::new(format!("{} tokens", compact_number(data.context_tokens)))
                .with_fg(theme.text_muted),
        );
        let percent = data
            .context_percent
            .or_else(|| ratio_percent(data.context_tokens, data.context_limit));
        if let Some(pct) = percent {
            usage.push(Span::new(format!(" · {pct:.0}% used")).with_fg(theme.text_muted));
        }
        if let Some(pct) = data.cache_hit_percent {
            usage.push(Span::new(format!(" · {pct:.0}% cached")).with_fg(theme.text_muted));
        }
        out.push(clamp_line(usage, width));
    }

    if has_cost {
        let mut cost: Vec<Span> =
            vec![Span::new(format!("{} spent", money(data.cost_usd))).with_fg(theme.text_muted)];
        if let Some(pct) = data.cache_hit_percent {
            cost.push(Span::new(format!(" · {pct:.0}% cached")).with_fg(theme.text_muted));
        }
        out.push(clamp_line(cost, width));
    }

    out
}

fn todo_lines(data: &SidebarData, width: usize, theme: &Theme) -> Vec<Line> {
    if data.todos.is_empty() {
        return Vec::new();
    }

    let mut out: Vec<Line> = Vec::new();
    // `<text fg={theme.text.base}><b>Todo</b></text>`
    out.push(vec![Span::new("Todo").with_fg(theme.text_base).bold()]);

    let indent = width_of(TodoStatus::Pending.marker()) + 1;
    for item in &data.todos {
        let (fg, strike) = todo_style(item.status, theme);
        let mut span = Span::new(item.status.marker()).with_fg(fg);
        if strike {
            span = span.struck();
        }
        out.push(vec![span]);

        let content_w = width.saturating_sub(indent).max(1);
        for (i, part) in wrap_text(&item.content, content_w).into_iter().enumerate() {
            let mut row: Vec<Span> = Vec::new();
            if i == 0 {
                row.push(Span::new(" ").with_fg(fg));
            } else {
                row.push(Span::new(" ".repeat(indent)).with_fg(fg));
            }
            let mut text = Span::new(part).with_fg(fg);
            if strike {
                text = text.struck();
            }
            row.push(text);
            out.push(row);
        }
    }

    out
}

/// `todo-item.tsx`: in-progress items use `text.feedback.warning.base`,
/// cancelled items `text.faint` and are struck through, everything else uses
/// `text.muted`.
fn todo_style(status: TodoStatus, theme: &Theme) -> (Rgba, bool) {
    match status {
        TodoStatus::InProgress => (theme.warning, false),
        TodoStatus::Cancelled => (theme.text_faint, true),
        TodoStatus::Pending | TodoStatus::Completed => (theme.text_muted, false),
    }
}

fn sidebar_content_width(area_width: u16) -> usize {
    (area_width as i32 - PAD_X * 2).max(0) as usize
}

fn width_of(text: &str) -> usize {
    width(text)
}

fn ratio_percent(tokens: u64, limit: u64) -> Option<f32> {
    if limit == 0 {
        return None;
    }
    Some((tokens as f64 / limit as f64 * 100.0) as f32)
}

/// Keep a composed row inside `width` columns (opencode clips per `<text>`).
fn clamp_line(spans: Vec<Span>, width: usize) -> Line {
    if width == 0 {
        return Vec::new();
    }
    if spans.iter().map(|s| width_of(&s.text)).sum::<usize>() <= width {
        return spans;
    }
    let mut out: Vec<Span> = Vec::new();
    let mut remaining = width;
    for (i, span) in spans.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        let w = width_of(&span.text);
        let last = i + 1 == spans.len();
        if w <= remaining {
            out.push(span.clone());
            remaining -= w;
        } else if last {
            let mut clipped = span.clone();
            clipped.text = truncate_width(&span.text, remaining);
            out.push(clipped);
            remaining = 0;
        } else {
            let mut clipped = span.clone();
            clipped.text = crate::ui::take_width(&span.text, remaining.max(1));
            out.push(clipped);
            remaining = 0;
        }
    }
    out
}

/// Rust port of `truncateFilePath` (`ui/file-path.tsx`): keep the basename,
/// then walk parents as long as they fit, prefixing with `root…separator`
/// once a segment has to be dropped.
pub fn truncate_file_path(value: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if width(value) <= max_width {
        return value.to_string();
    }

    let drive = drive_match(value);
    let unc = unc_match(value);
    let windows =
        drive.is_some() || unc.is_some() || (!value.contains('/') && value.contains('\\'));
    let separator: String = match (&drive, &unc, windows) {
        (Some((_, drive_sep)), _, _) => drive_sep.to_string(),
        (_, Some((unc_prefix, _)), _) => {
            if unc_prefix == "//" {
                "/".to_string()
            } else {
                "\\".to_string()
            }
        }
        _ => {
            if windows {
                "\\".to_string()
            } else {
                "/".to_string()
            }
        }
    };
    let root: String = if let Some((drive_root, _)) = &drive {
        drive_root.clone()
    } else if let Some((unc_prefix, unc_root)) = &unc {
        format!(
            "{}{}{}",
            unc_prefix,
            unc_root,
            if unc_prefix == "//" { "/" } else { "\\" }
        )
    } else if value.starts_with('/') {
        "/".to_string()
    } else {
        String::new()
    };
    let consumed = drive
        .as_ref()
        .map(|(d, _)| d.len())
        .or_else(|| unc.as_ref().map(|(_, r)| r.len()))
        .unwrap_or(root.len());
    let source = match value.get(consumed..) {
        Some(s) => s,
        None => "",
    };
    let segments: Vec<&str> = source
        .split(|c: char| {
            if windows {
                c == '\\' || c == '/'
            } else {
                c.to_string() == separator
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    let basename = segments.last().copied().unwrap_or(value);

    if segments.len() < 2 {
        let root_width = width(&root);
        if root_width >= max_width {
            return take_start(&root, max_width);
        }
        return format!(
            "{root}{}",
            truncate_basename(basename, max_width - root_width)
        );
    }

    let prefix = format!("{root}…{separator}");
    let prefix_w = width(&prefix);
    let basename_width = max_width as i32 - prefix_w as i32;

    // The reference yields `prefix + basename` even when that overflows
    // `maxWidth` (it lets `takeStart(prefix, maxWidth)` only handle a negative
    // basename budget). The sidebar footer is a single `truncate` row, so keep
    // the hard guarantee: never wider than `max_width`.
    if basename_width <= 0 {
        return take_start(&prefix, max_width);
    }

    let compact = truncate_basename(basename, basename_width as usize);
    if compact != basename {
        return take_start(&format!("{prefix}{compact}"), max_width);
    }

    let sep_w = width(&separator);
    let mut selected: Vec<String> = vec![basename.to_string()];
    let mut total = prefix_w + width(basename);
    for segment in segments[..segments.len() - 1].iter().rev() {
        let next = width(segment) + sep_w;
        if total + next > max_width {
            let available = max_width as i64 - total as i64 - sep_w as i64;
            if available > 1 {
                let mut partial = take_start(segment, (available - 1) as usize);
                partial.push('…');
                selected.insert(0, partial);
            }
            break;
        }
        selected.insert(0, segment.to_string());
        total += next;
    }
    let joined = format!("{prefix}{}", selected.join(&separator));
    if width(&joined) > max_width {
        // Should be unreachable, but never hand back an over-wide path.
        return take_start(&joined, max_width);
    }
    joined
}

fn drive_match(value: &str) -> Option<(String, char)> {
    let bytes = value.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let sep = bytes[2];
        if sep == b'\\' || sep == b'/' {
            return Some((value[..3].to_string(), sep as char));
        }
    }
    None
}

fn unc_match(value: &str) -> Option<(String, String)> {
    let prefix = if value.starts_with("\\\\") {
        "\\\\"
    } else if value.starts_with("//") {
        "//"
    } else {
        return None;
    };
    let rest = &value[prefix.len()..];
    let mut parts = rest.splitn(3, ['\\', '/']);
    let host = parts.next().unwrap_or("");
    let share = parts.next().unwrap_or("");
    if host.is_empty() || share.is_empty() {
        return None;
    }
    Some((prefix.to_string(), format!("{host}/{share}")))
}

fn truncate_basename(value: &str, max_width: usize) -> String {
    if width(value) <= max_width {
        return value.to_string();
    }
    if max_width <= 1 {
        return take_start("…", max_width);
    }
    let dot = value.rfind('.');
    let extension = match dot {
        Some(i) if i > 0 => &value[i..],
        _ => "",
    };
    let ext_w = width(extension);
    if ext_w >= max_width {
        return format!("…{}", take_end(extension, max_width - 1));
    }
    let stem = if extension.is_empty() {
        value
    } else {
        &value[..dot.unwrap_or(0)]
    };
    format!("{}…{}", take_start(stem, max_width - ext_w - 1), extension)
}

fn take_start(value: &str, max_width: usize) -> String {
    take(value, max_width, false)
}

fn take_end(value: &str, max_width: usize) -> String {
    take(value, max_width, true)
}

fn take(value: &str, max_width: usize, reverse: bool) -> String {
    let chars: Vec<char> = value.chars().collect();
    let iter: Box<dyn Iterator<Item = &char>> = if reverse {
        Box::new(chars.iter().rev())
    } else {
        Box::new(chars.iter())
    };
    let mut selected: Vec<char> = Vec::new();
    let mut w = 0usize;
    for ch in iter {
        let cw = width(&ch.to_string());
        if w + cw > max_width {
            break;
        }
        selected.push(*ch);
        w += cw;
    }
    if reverse {
        selected.reverse();
    }
    selected.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|l| l.iter().map(|s| s.text.clone()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn sidebar_width_constants() {
        assert_eq!(SIDEBAR_WIDTH, 42);
        assert_eq!(SIDEBAR_MAX_WIDTH, 72);
    }

    #[test]
    fn title_and_context_render() {
        let theme = Theme::dark();
        let data = SidebarData {
            title: "Fix the bug".into(),
            context_tokens: 120_000,
            context_limit: 200_000,
            context_percent: Some(60.0),
            ..Default::default()
        };
        let text = joined(&sidebar_lines(&data, 38, &theme));
        assert!(text.contains("Fix the bug"), "{text}");
        assert!(text.contains("Context"), "{text}");
        assert!(text.contains("60"), "{text}");
        assert!(text.contains("120"), "{text}");
    }

    #[test]
    fn context_matches_sidebar_context_labels() {
        let theme = Theme::dark();
        let data = SidebarData {
            context_tokens: 120_000,
            context_limit: 200_000,
            cache_hit_percent: Some(80.0),
            ..Default::default()
        };
        let lines = context_lines(&data, 38, &theme);
        let text = joined(&lines);
        assert!(text.contains("120k tokens"), "{text}");
        assert!(text.contains("60% used"), "{text}");
        assert!(text.contains("80% cached"), "{text}");
        // heading is bold text.base
        let head = &lines[0];
        assert_eq!(head[0].text, "Context");
        assert!(head[0].bold);
        assert_eq!(head[0].fg, Some(theme.text_base));
    }

    #[test]
    fn todo_markers_colored() {
        let theme = Theme::dark();
        let data = SidebarData {
            todos: vec![
                TodoItem {
                    content: "Write tests".into(),
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    content: "Fix build".into(),
                    status: TodoStatus::InProgress,
                },
                TodoItem {
                    content: "Read code".into(),
                    status: TodoStatus::Completed,
                },
            ],
            ..Default::default()
        };
        let lines = sidebar_lines(&data, 38, &theme);
        let text = joined(&lines);
        assert!(text.contains("[ ]"), "{text}");
        assert!(text.contains("[•]"), "{text}");
        assert!(text.contains("[✓]"), "{text}");

        // completed row: muted, not struck (per todo-item.tsx)
        let completed = lines
            .iter()
            .find(|l| l[0].text == "[✓]")
            .expect("completed row");
        assert!(completed.iter().all(|s| s.fg == Some(theme.text_muted)));
        // in_progress row: warning colour
        let progress = lines
            .iter()
            .find(|l| l[0].text == "[•]")
            .expect("in progress row");
        assert!(progress.iter().all(|s| s.fg == Some(theme.warning)));
    }

    #[test]
    fn cancelled_todo_is_struck() {
        let theme = Theme::dark();
        let data = SidebarData {
            todos: vec![TodoItem {
                content: "Gone".into(),
                status: TodoStatus::Cancelled,
            }],
            ..Default::default()
        };
        let lines = sidebar_lines(&data, 38, &theme);
        let row = lines
            .iter()
            .find(|l| l[0].text == "[-]")
            .expect("cancelled row");
        assert!(row.iter().all(|s| s.strike), "{row:?}");
        assert!(row.iter().all(|s| s.fg == Some(theme.text_faint)));
    }

    #[test]
    fn cost_only_when_positive() {
        let theme = Theme::dark();
        let zero = SidebarData {
            context_tokens: 1000,
            context_limit: 1000,
            cost_usd: 0.0,
            ..Default::default()
        };
        let text = joined(&context_lines(&zero, 38, &theme));
        assert!(!text.contains("$0.00"), "{text}");

        let paid = SidebarData {
            cost_usd: 1.5,
            ..zero.clone()
        };
        let text = joined(&context_lines(&paid, 38, &theme));
        assert!(text.contains("$1.50"), "{text}");
        assert!(text.contains("spent"), "{text}");
    }

    #[test]
    fn footer_truncates_path_to_38() {
        let theme = Theme::dark();
        let cwd = "C:/Users/Page/Desktop/feather/crates/feather-tui/src/sidebar.rs";
        let data = SidebarData {
            cwd: Some(cwd.into()),
            ..Default::default()
        };
        let footer = footer_line(&data, 100, &theme);
        let text: String = footer.iter().map(|s| s.text.clone()).collect();
        assert!(width(&text) <= 38, "width {} for {text}", width(&text));
        assert!(text.contains("sidebar.rs"), "{text}");

        // With a version sharing the row the path still stays within 38 but
        // the composed footer never exceeds the available width.
        let with_version = SidebarData {
            version: Some("0.1.0".into()),
            ..data
        };
        let footer = footer_line(&with_version, 38, &theme);
        let text: String = footer.iter().map(|s| s.text.clone()).collect();
        assert!(width(&text) <= 38, "width {} for {text}", width(&text));
    }

    #[test]
    fn footer_uses_home_relative_path() {
        let theme = Theme::dark();
        let data = SidebarData {
            cwd: Some("/home/p/work/api".into()),
            home: Some("/home/p".into()),
            ..Default::default()
        };
        let footer = footer_line(&data, 38, &theme);
        let text: String = footer.iter().map(|s| s.text.clone()).collect();
        assert_eq!(text, "~/work/api");
    }

    #[test]
    fn footer_version_right_aligned() {
        let theme = Theme::dark();
        let data = SidebarData {
            cwd: Some("feather".into()),
            version: Some("0.4.2".into()),
            ..Default::default()
        };
        let footer = footer_line(&data, 38, &theme);
        let text: String = footer.iter().map(|s| s.text.clone()).collect();
        assert_eq!(width(&text), 38);
        assert!(text.starts_with("feather "), "{text}");
        assert!(text.ends_with("0.4.2"), "{text}");
    }

    #[test]
    fn draw_sidebar_fills_raised_bg_and_clips() {
        let theme = Theme::dark();
        let data = SidebarData {
            title: "A very long session title that will need to wrap across rows".into(),
            context_tokens: 120_000,
            context_limit: 200_000,
            context_percent: Some(60.0),
            cost_usd: 1.5,
            todos: vec![
                TodoItem {
                    content: "Write tests".into(),
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    content: "Fix build".into(),
                    status: TodoStatus::InProgress,
                },
            ],
            cwd: Some("C:/Users/Page/Desktop/feather/crates/feather-tui".into()),
            ..Default::default()
        };

        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 20));
        let area = Rect::new(0, 0, SIDEBAR_WIDTH, 20);
        draw_sidebar(&mut buf, area, &data, &theme);
        assert_eq!(buf.cell((0, 0)).unwrap().bg, theme.bg_raised.color());
        // padding x 2: first two columns of the title row stay blank
        assert_eq!(buf.cell((0, 1)).unwrap().symbol(), " ");
        assert_ne!(buf.cell((2, 1)).unwrap().symbol(), " ");
        // footer pinned at the bottom row
        let bottom: String = (2..40)
            .map(|x| buf.cell((x, 19)).unwrap().symbol().to_string())
            .collect();
        assert!(bottom.contains("feather-tui"), "{bottom}");

        // tiny area must not panic
        let mut tiny = Buffer::empty(Rect::new(0, 0, SIDEBAR_WIDTH, 3));
        draw_sidebar(&mut tiny, Rect::new(0, 0, SIDEBAR_WIDTH, 3), &data, &theme);
        let mut one = Buffer::empty(Rect::new(0, 0, SIDEBAR_WIDTH, 1));
        draw_sidebar(&mut one, Rect::new(0, 0, SIDEBAR_WIDTH, 1), &data, &theme);
    }

    #[test]
    fn long_todo_wraps_with_hanging_indent() {
        let theme = Theme::dark();
        let data = SidebarData {
            todos: vec![TodoItem {
                content: "Refactor the sidebar renderer so rows wrap with a hanging indent".into(),
                status: TodoStatus::Pending,
            }],
            ..Default::default()
        };
        let lines = sidebar_lines(&data, 30, &theme);
        let rows: Vec<&Line> = lines.iter().filter(|l| l[0].text == "[ ]").collect();
        assert_eq!(rows.len(), 1);
        let body: Vec<String> = lines
            .iter()
            .filter(|l| l.len() > 1)
            .map(|l| l.iter().map(|s| s.text.clone()).collect())
            .collect();
        assert!(body.len() > 1, "{body:?}");
        assert!(body[1].starts_with("    "), "{body:?}");
    }

    #[test]
    fn truncate_file_path_keeps_basename_and_extension() {
        assert_eq!(truncate_file_path("/a/b/c.rs", 40), "/a/b/c.rs");
        let out = truncate_file_path("/very/long/path/that/keeps/going/forever/file.rs", 24);
        assert!(width(&out) <= 24, "{out}");
        assert!(out.ends_with(".rs"), "{out}");
        assert!(out.contains('…'), "{out}");
    }
}
