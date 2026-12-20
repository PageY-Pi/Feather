//! Buffer drawing helpers shared by every renderer.
//!
//! Lines are built as `Vec<Span>` (already coloured against the opencode v2
//! theme) and then painted into a ratatui `Buffer` clipped to a `Rect`.
//! Wrapping happens at build time so transcripts can be measured, scrolled and
//! tested without a terminal.

use crate::theme::{Rgba, Theme};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub fg: Option<Rgba>,
    pub bg: Option<Rgba>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub strike: bool,
}

impl Span {
    pub fn new(text: impl Into<String>) -> Self {
        Span {
            text: text.into(),
            ..Default::default()
        }
    }

    pub fn fg(text: impl Into<String>, fg: Rgba) -> Self {
        Span::new(text).with_fg(fg)
    }

    pub fn with_fg(mut self, fg: Rgba) -> Self {
        self.fg = Some(fg);
        self
    }

    pub fn with_bg(mut self, bg: Rgba) -> Self {
        self.bg = Some(bg);
        self
    }

    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    pub fn dimmed(mut self) -> Self {
        self.dim = true;
        self
    }

    pub fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    pub fn struck(mut self) -> Self {
        self.strike = true;
        self
    }
}

pub type Line = Vec<Span>;

pub fn line(text: impl Into<String>) -> Line {
    vec![Span::new(text)]
}

pub fn line_width(line: &[Span]) -> usize {
    line.iter()
        .map(|s| UnicodeWidthStr::width(s.text.as_str()))
        .sum()
}

fn rgba_to_color(c: Rgba) -> Color {
    Color::Rgb(c.r, c.g, c.b)
}

fn style_for(span: &Span, default_fg: Rgba, default_bg: Rgba) -> Style {
    let mut style = Style::default()
        .fg(rgba_to_color(span.fg.unwrap_or(default_fg)))
        .bg(rgba_to_color(span.bg.unwrap_or(default_bg)));
    if span.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if span.dim {
        style = style.add_modifier(Modifier::DIM);
    }
    if span.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if span.strike {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    style
}

/// Fill a rect with a solid background colour.
pub fn fill(buf: &mut Buffer, area: Rect, bg: Rgba) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let style = Style::default().bg(rgba_to_color(bg));
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char(' ');
                cell.set_style(style);
            }
        }
    }
}

/// Fill a rect with a style (fg and bg), spaces only.
pub fn fill_style(buf: &mut Buffer, area: Rect, fg: Option<Rgba>, bg: Option<Rgba>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut style = Style::default();
    if let Some(f) = fg {
        style = style.fg(rgba_to_color(f));
    }
    if let Some(b) = bg {
        style = style.bg(rgba_to_color(b));
    }
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char(' ');
                cell.set_style(style);
            }
        }
    }
}

/// Dim existing RGB cells toward black (used for the dialog backdrop).
pub fn dim_area(buf: &mut Buffer, area: Rect, factor: f32) {
    let scale = |c: Color| -> Color {
        match c {
            Color::Rgb(r, g, b) => Color::Rgb(
                (r as f32 * factor).round() as u8,
                (g as f32 * factor).round() as u8,
                (b as f32 * factor).round() as u8,
            ),
            other => other,
        }
    };
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                let fg = scale(cell.fg);
                let bg = scale(cell.bg);
                cell.set_fg(fg);
                cell.set_bg(bg);
                cell.modifier.remove(Modifier::BOLD);
            }
        }
    }
}

/// Draw one line clipped to `area` at buffer coordinates `(x, y)`.
/// Returns the number of columns consumed (which may exceed `area.width`).
pub fn draw_line(
    buf: &mut Buffer,
    area: Rect,
    x: i32,
    y: i32,
    line: &[Span],
    default_fg: Rgba,
    default_bg: Rgba,
) -> i32 {
    if y < area.top() as i32 || y >= area.bottom() as i32 || area.width == 0 {
        return 0;
    }
    let left = area.left() as i32;
    let right = area.right() as i32;
    let mut cx = x;
    let start = cx;
    for span in line {
        if span.text.is_empty() {
            continue;
        }
        let style = style_for(span, default_fg, default_bg);
        for ch in span.text.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0) as i32;
            if w == 0 {
                // Combining marks: attach to previous cell if possible.
                if cx > left {
                    if let Some(cell) = buf.cell_mut(((cx - 1) as u16, y as u16)) {
                        let mut sym = cell.symbol().to_string();
                        sym.push(ch);
                        cell.set_symbol(&sym);
                    }
                }
                continue;
            }
            if cx >= right {
                return cx - start;
            }
            if cx + w > left {
                let draw_x = cx.max(left);
                let max_w = (right - draw_x) as usize;
                if max_w > 0 {
                    let mut tmp = [0u8; 4];
                    let s = ch.encode_utf8(&mut tmp);
                    buf.set_stringn(draw_x as u16, y as u16, s, max_w, style);
                }
            }
            cx += w;
        }
    }
    cx - start
}

/// Draw a string in a single style at `(x, y)` clipped to `area`.
pub fn put(
    buf: &mut Buffer,
    area: Rect,
    x: i32,
    y: i32,
    text: &str,
    fg: Option<Rgba>,
    bg: Option<Rgba>,
    bold: bool,
    default_fg: Rgba,
    default_bg: Rgba,
) -> i32 {
    let mut span = Span::new(text);
    span.fg = fg;
    span.bg = bg;
    span.bold = bold;
    draw_line(buf, area, x, y, &[span], default_fg, default_bg)
}

/// Draw a run of spaces/cells with a background (and optional fg) across `[x, x+width)`.
pub fn fill_row(buf: &mut Buffer, area: Rect, x: i32, y: i32, width: i32, bg: Rgba) {
    if y < area.top() as i32 || y >= area.bottom() as i32 {
        return;
    }
    let left = area.left() as i32;
    let right = area.right() as i32;
    let start = x.max(left);
    let end = (x + width).min(right);
    if end <= start {
        return;
    }
    let style = Style::default().bg(rgba_to_color(bg));
    for cx in start..end {
        if let Some(cell) = buf.cell_mut((cx as u16, y as u16)) {
            cell.set_char(' ');
            cell.set_style(style);
        }
    }
}

/// Word-wrap `text` to `width` display columns, preserving explicit newlines and
/// hard-breaking long words. Tabs expand to four spaces. Returns at least one line.
pub fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        let expanded = raw_line.replace('\t', "    ");
        let expanded = expanded.trim_end_matches('\r');
        if expanded.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_w = 0usize;
        for word in expanded.split(' ') {
            let word_w = UnicodeWidthStr::width(word);
            if current.is_empty() {
                if word_w <= width {
                    current.push_str(word);
                    current_w = word_w;
                } else {
                    // Hard-break long word.
                    let mut chunk = String::new();
                    let mut chunk_w = 0usize;
                    for ch in word.chars() {
                        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                        if chunk_w + w > width && !chunk.is_empty() {
                            out.push(std::mem::take(&mut chunk));
                            chunk_w = 0;
                        }
                        chunk.push(ch);
                        chunk_w += w;
                    }
                    current = chunk;
                    current_w = chunk_w;
                }
            } else if current_w + 1 + word_w <= width {
                current.push(' ');
                current.push_str(word);
                current_w += 1 + word_w;
            } else if word_w > width {
                out.push(std::mem::take(&mut current));
                let mut chunk = String::new();
                let mut chunk_w = 0usize;
                for ch in word.chars() {
                    let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                    if chunk_w + w > width && !chunk.is_empty() {
                        out.push(std::mem::take(&mut chunk));
                        chunk_w = 0;
                    }
                    chunk.push(ch);
                    chunk_w += w;
                }
                current = chunk;
                current_w = chunk_w;
            } else {
                out.push(std::mem::take(&mut current));
                current.push_str(word);
                current_w = word_w;
            }
        }
        out.push(current);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Take at most `width` display columns of `text` (no ellipsis).
pub fn take_width(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw > width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out
}

/// Truncate to `width` display columns, appending `…` when clipped.
pub fn truncate(text: &str, width: usize) -> String {
    if UnicodeWidthStr::width(text) <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Truncate from the left keeping the tail, prefixed with `…`.
pub fn truncate_left(text: &str, width: usize) -> String {
    if UnicodeWidthStr::width(text) <= width {
        return text.to_string();
    }
    if width <= 1 {
        return "…".to_string();
    }
    let mut rev: Vec<char> = Vec::new();
    let mut w = 0usize;
    for ch in text.chars().rev() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        rev.push(ch);
        w += cw;
    }
    let mut out = String::from("…");
    for ch in rev.into_iter().rev() {
        out.push(ch);
    }
    out
}

/// Pad `text` on the right with spaces to `width` display columns.
pub fn pad_right(text: &str, width: usize) -> String {
    let w = UnicodeWidthStr::width(text);
    if w >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - w))
    }
}

/// A blank line.
pub fn empty_line() -> Line {
    vec![Span::new("")]
}

/// Convenience: fetch the default base background of the dark theme.
pub fn base(theme: &Theme) -> (Rgba, Rgba) {
    (theme.text_base, theme.bg_base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_handles_newlines_and_long_words() {
        let wrapped = wrap_text("hello world\n\nabcdefghij", 6);
        assert_eq!(wrapped, vec!["hello", "world", "", "abcdef", "ghij"]);
    }

    #[test]
    fn truncate_respects_width() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("中文中文", 5), "中文…");
        assert_eq!(truncate_left("abcdef", 4), "…def");
    }

    #[test]
    fn draw_line_clips_to_area() {
        use ratatui::layout::Rect;
        let mut buf = Buffer::empty(Rect::new(0, 0, 5, 1));
        let area = Rect::new(0, 0, 5, 1);
        let theme = Theme::dark();
        let line = vec![Span::new("abcdefgh")];
        let used = draw_line(&mut buf, area, 0, 0, &line, theme.text_base, theme.bg_base);
        assert_eq!(used, 5);
        let row: String = (0..5)
            .map(|x| buf.cell((x, 0)).unwrap().symbol().to_string())
            .collect();
        assert_eq!(row, "abcde");
    }
}
