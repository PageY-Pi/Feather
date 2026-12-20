//! Modal dialogs: select picker, prompt, info list and confirm.
//!
//! Mirrors opencode v2.6.3's `DialogSelect` / `DialogPrompt` / `DialogLayout`
//! (`packages/tui/src/ui/dialog*.tsx`): a centred rounded-border panel over a
//! dimmed backdrop, a bold title, an optional muted description, a search or
//! input row with a trailing cursor, a scrollable list whose selected row is
//! highlighted edge to edge with `background.action.primary.focused`, optional
//! category headings (hidden while searching) and a muted `key label` footer.
//!
//! Drawing returns the `(box_rect, inner_rect)` pair so `app.rs` can map clicks
//! and wheel events back into dialog coordinates.

use crate::fuzzy;
use crate::theme::{Rgba, Theme};
use crate::ui::{dim_area, draw_line, fill, fill_row, truncate, wrap_text, Line, Span};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

/// `dialogWidth("medium")` in the reference (the default dialog size).
pub const DIALOG_WIDTH_SMALL: u16 = 60;
/// `dialogWidth("large")`.
pub const DIALOG_WIDTH_MEDIUM: u16 = 88;
/// `dialogWidth("xlarge")`, used by the model / provider pickers.
pub const DIALOG_WIDTH_LARGE: u16 = 116;

/// Smallest panel width we ever draw, even on tiny terminals.
const MIN_DIALOG_WIDTH: u16 = 20;
/// Smallest (and fallback) panel height.
const MIN_DIALOG_HEIGHT: u16 = 6;
/// List rows shown before the list clips and scroll indicators appear.
const MAX_LIST_ROWS: usize = 10;
/// Description lines rendered under the title.
const MAX_DESCRIPTION_LINES: usize = 2;
/// Blink-less cursor glyph at the end of the search / input row.
const CURSOR: &str = "▏";
/// Marker that follows the row matching `DialogState::current_id`.
const CURRENT_MARK: &str = "✓";

/// One row of a dialog.
#[derive(Clone, Debug, Default)]
pub struct DialogItem {
    pub id: String,
    pub title: String,
    pub description: String,
    /// Group heading the row sorts under; an empty category means flat.
    pub category: String,
    /// Extra text `filtered()` matches against besides `title`.
    pub search: String,
    /// Right-aligned trailing value, e.g. the current model on the parent.
    pub footer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogKind {
    Select,
    Prompt,
    Info,
    Confirm,
}

#[derive(Clone, Debug)]
pub struct DialogState {
    pub title: String,
    pub kind: DialogKind,
    pub items: Vec<DialogItem>,
    pub query: String,
    /// Index into `items` (not into `filtered()`).
    pub selected: usize,
    /// Display-row index of the first list row drawn in the viewport
    /// (counts heading rows and item rows alike).
    pub scroll: usize,
    pub placeholder: String,
    /// Muted line under the title (at most two lines); for `Confirm` this is
    /// the confirmation message.
    pub description: String,
    /// Id of the item that is "current" (gets a trailing ` ✓`).
    pub current_id: Option<String>,
    /// `(key, label)` footer hints; empty means "use the per-kind default".
    pub footer: Vec<(String, String)>,
    /// Confirm dialogs: draw the confirm footer hint in `theme.error`.
    pub danger: bool,
    /// Preferred dialog width in columns (see `DIALOG_WIDTH_*`).
    pub width: u16,
}

impl DialogState {
    fn base(title: String, kind: DialogKind) -> Self {
        DialogState {
            title,
            kind,
            items: Vec::new(),
            query: String::new(),
            selected: 0,
            scroll: 0,
            placeholder: String::new(),
            description: String::new(),
            current_id: None,
            footer: Vec::new(),
            danger: false,
            width: DIALOG_WIDTH_SMALL,
        }
    }

    pub fn select(title: impl Into<String>, items: Vec<DialogItem>) -> Self {
        let mut state = Self::base(title.into(), DialogKind::Select);
        state.items = items;
        state
    }

    pub fn prompt(title: impl Into<String>, placeholder: impl Into<String>) -> Self {
        let mut state = Self::base(title.into(), DialogKind::Prompt);
        state.placeholder = placeholder.into();
        state
    }

    /// A read-only list: no search row, no selection highlight.
    pub fn info(title: impl Into<String>, items: Vec<DialogItem>) -> Self {
        let mut state = Self::base(title.into(), DialogKind::Info);
        state.items = items;
        state
    }

    /// A confirmation whose `message` is the body and `confirm_label` the
    /// enter hint. Destructive by default (`danger = true`).
    pub fn confirm(
        title: impl Into<String>,
        message: impl Into<String>,
        confirm_label: impl Into<String>,
    ) -> Self {
        let mut state = Self::base(title.into(), DialogKind::Confirm);
        state.description = message.into();
        state.footer = vec![
            ("enter".to_string(), confirm_label.into()),
            ("esc".to_string(), "cancel".to_string()),
        ];
        state.danger = true;
        state
    }

    /// Whether the dialog has a selectable list.
    fn is_list(&self) -> bool {
        self.kind == DialogKind::Select || self.kind == DialogKind::Info
    }

    /// Indices into `items` surviving the current query, best first.
    ///
    /// An empty query yields every index in the given order. Otherwise a row
    /// matches when the fuzzy scorer accepts its title or search text, or when
    /// the lowercased title contains the query; survivors are ordered by score,
    /// descending (ties keep their original order).
    pub fn filtered(&self) -> Vec<usize> {
        let needle = self.query.trim().to_lowercase();
        if needle.is_empty() {
            return (0..self.items.len()).collect();
        }
        let mut scored: Vec<(i32, usize)> = Vec::new();
        for (idx, item) in self.items.iter().enumerate() {
            let mut best: Option<i32> = None;
            for hay in [&item.title, &item.search] {
                if hay.is_empty() {
                    continue;
                }
                if let Some(m) = fuzzy::score(&needle, hay) {
                    best = Some(best.map_or(m.score, |b: i32| b.max(m.score)));
                }
            }
            if best.is_none() && item.title.to_lowercase().contains(&needle) {
                best = Some(0);
            }
            if let Some(score) = best {
                scored.push((score, idx));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        scored.into_iter().map(|(_, idx)| idx).collect()
    }

    /// Move the selection by `delta` over the filtered list, wrapping at both
    /// ends. No-op for non-list dialogs or an empty result set.
    pub fn move_selection(&mut self, delta: i32) {
        if !self.is_list() {
            return;
        }
        let filtered = self.filtered();
        if filtered.is_empty() {
            return;
        }
        let len = filtered.len() as i64;
        let current = filtered
            .iter()
            .position(|&idx| idx == self.selected)
            .unwrap_or(0) as i64;
        let next = (current + delta as i64).rem_euclid(len) as usize;
        self.selected = filtered[next];
    }

    pub fn selected_item(&self) -> Option<&DialogItem> {
        self.items.get(self.selected)
    }

    /// Show category headings: only for list dialogs with an empty query when
    /// at least one item carries a category.
    pub fn headered(&self) -> bool {
        self.is_list()
            && self.query.trim().is_empty()
            && self.items.iter().any(|i| !i.category.is_empty())
    }

    /// Footer hints to render, falling back to the per-kind defaults.
    fn footer_hints(&self) -> Vec<(String, String)> {
        if !self.footer.is_empty() {
            return self.footer.clone();
        }
        match self.kind {
            DialogKind::Select => vec![
                ("enter".to_string(), "select".to_string()),
                ("esc".to_string(), "close".to_string()),
            ],
            DialogKind::Prompt => vec![
                ("enter".to_string(), "confirm".to_string()),
                ("esc".to_string(), "cancel".to_string()),
            ],
            DialogKind::Info => vec![("esc".to_string(), "close".to_string())],
            DialogKind::Confirm => vec![
                ("enter".to_string(), "confirm".to_string()),
                ("esc".to_string(), "cancel".to_string()),
            ],
        }
    }

    /// Flatten the filtered items into display rows: a heading row per
    /// distinct category when `headered()`, plus one row per item.
    fn display_rows(&self) -> Vec<DisplayRow> {
        let filtered = self.filtered();
        let mut rows = Vec::with_capacity(filtered.len());
        let mut last_cat: Option<&str> = None;
        for idx in filtered {
            let cat = self.items[idx].category.as_str();
            if self.headered() && !cat.is_empty() && last_cat != Some(cat) {
                rows.push(DisplayRow::Heading(idx));
                last_cat = Some(cat);
            }
            rows.push(DisplayRow::Item(idx));
        }
        rows
    }
}

/// A row of the flattened list: a category heading or an item.
#[derive(Clone, Copy)]
enum DisplayRow {
    Heading(usize),
    Item(usize),
}

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

/// Outer rows of a dialog box outside the interior text area: two border rows,
/// the top padding row and the bottom padding row.
const FRAME_ROWS: u16 = 2 + 1 + 1;
/// Interior rows every dialog has (before kind-specific ones and the list):
/// the title, the spacer row above the footer and the footer hints row.
const FIXED_INTERIOR_ROWS: u16 = 1 + 1 + 1;

/// Inner text column width of a box `width` wide (rounded border on both sides
/// plus one column of padding each side).
fn inner_width_of(width: u16) -> usize {
    width.saturating_sub(4) as usize
}

/// Clamp a desired height to `[MIN_DIALOG_HEIGHT, terminal - 4]`, filling the
/// terminal when that leaves less than the minimum.
fn dialog_outer_height(terminal_height: u16, desired: u16) -> u16 {
    if terminal_height == 0 {
        return 0;
    }
    let cap = terminal_height
        .saturating_sub(4)
        .max(MIN_DIALOG_HEIGHT)
        .min(terminal_height);
    desired.clamp(MIN_DIALOG_HEIGHT, cap)
}

/// Centred box of the given width/height inside `terminal`. `top_ratio`
/// positions the box vertically in the slack (0.5 = dead centre).
fn centered_rect(terminal: Rect, preferred_width: u16, height: u16, top_ratio: f32) -> Rect {
    if terminal.width == 0 || terminal.height == 0 {
        return Rect::new(terminal.x, terminal.y, 0, 0);
    }
    let width = preferred_width
        .min(terminal.width.saturating_sub(4))
        .max(MIN_DIALOG_WIDTH)
        .min(terminal.width);
    let height = height.min(terminal.height).max(1);
    let x = terminal.x + (terminal.width - width) / 2;
    let slack = terminal.height - height;
    let ratio = top_ratio.clamp(0.0, 0.5);
    let y = terminal.y + ((slack as f32) * ratio).round() as u16;
    Rect::new(x, y, width, height)
}

/// Dialog box inside `terminal`: width `min(preferred, terminal - 4)` floored
/// at 20, centred horizontally; height from the common dialog shape (title,
/// two description lines, search + blank row, up to [`MAX_LIST_ROWS`] list
/// rows, spacer and footer) centred vertically.
pub fn dialog_rect(terminal: Rect, preferred_width: u16) -> Rect {
    if terminal.width == 0 || terminal.height == 0 {
        return Rect::new(terminal.x, terminal.y, 0, 0);
    }
    let desired =
        FRAME_ROWS + FIXED_INTERIOR_ROWS + MAX_DESCRIPTION_LINES as u16 + 2 + MAX_LIST_ROWS as u16;
    let outer = dialog_outer_height(terminal.height, desired);
    centered_rect(terminal, preferred_width, outer, 0.5)
}

/// Height of the dialog box for `state` on a `terminal_height`-row screen,
/// clamped like [`dialog_rect`].
pub fn dialog_layout_height(state: &DialogState, width: u16, terminal_height: u16) -> u16 {
    let inner = inner_width_of(width).max(1);
    let mut rows: u16 = FRAME_ROWS + FIXED_INTERIOR_ROWS;

    // Description under the title: Select and Prompt wrap it to at most two
    // lines. Confirm keeps its message in the body and Info has none.
    if matches!(state.kind, DialogKind::Select | DialogKind::Prompt)
        && !state.description.is_empty()
    {
        rows += wrap_text(&state.description, inner)
            .len()
            .min(MAX_DESCRIPTION_LINES) as u16;
    }

    match state.kind {
        DialogKind::Select => {
            rows += 2; // search row + blank row between search and list
            rows += list_rows_needed(state);
        }
        DialogKind::Info => {
            rows += 1; // blank row between title and list
            rows += list_rows_needed(state);
        }
        DialogKind::Prompt => {
            rows += 1; // input row
        }
        DialogKind::Confirm => {
            let lines = confirm_lines(state, inner).len() as u16;
            rows += 1 + lines.min(MAX_LIST_ROWS as u16);
        }
    }
    dialog_outer_height(terminal_height, rows)
}

/// List rows (headings included) the initial layout plans for, capped at
/// [`MAX_LIST_ROWS`]; at least one for the empty-state line. Scroll indicator
/// rows are drawn in addition and do not grow the box.
fn list_rows_needed(state: &DialogState) -> u16 {
    state.display_rows().len().clamp(1, MAX_LIST_ROWS) as u16
}

/// Lines of the confirmation message (wrapped to the inner width minus the
/// danger bar prefix).
fn confirm_lines(state: &DialogState, inner: usize) -> Vec<String> {
    let message = if state.description.is_empty() {
        &state.title
    } else {
        &state.description
    };
    wrap_text(message, inner.saturating_sub(2).max(1))
}

// ---------------------------------------------------------------------------
// Input editing
// ---------------------------------------------------------------------------

/// Append a typed character to the dialog query / prompt value.
pub fn dialog_push_char(state: &mut DialogState, ch: char) {
    if matches!(state.kind, DialogKind::Select | DialogKind::Prompt) {
        state.query.push(ch);
        state.selected = 0;
        state.scroll = 0;
    }
}

/// Delete the last character of the dialog query / prompt value.
pub fn dialog_backspace(state: &mut DialogState) {
    if matches!(state.kind, DialogKind::Select | DialogKind::Prompt) {
        state.query.pop();
        state.selected = 0;
        state.scroll = 0;
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Draw `state` over `area`: dims the backdrop, then paints the box.
/// Returns `(box_rect, inner_rect)`, the inner rect being the text column
/// (inside the border and the one-column side padding).
pub fn draw_dialog(
    buf: &mut Buffer,
    area: Rect,
    state: &mut DialogState,
    theme: &Theme,
) -> (Rect, Rect) {
    if area.width == 0 || area.height == 0 {
        return (area, area);
    }
    dim_area(buf, area, 0.55);

    let outer = dialog_layout_height(state, state.width, area.height);
    let rect = centered_rect(area, state.width, outer, 0.4);
    draw_box(buf, rect, theme);

    let inner = Rect::new(
        rect.x.saturating_add(2),
        rect.y.saturating_add(2),
        rect.width.saturating_sub(4),
        rect.height.saturating_sub(4),
    );
    if inner.width == 0 || inner.height == 0 {
        return (rect, inner);
    }
    let width = inner.width as usize;
    let x0 = inner.x as i32;
    let x1 = x0 + inner.width as i32;
    // First interior row below the content (the footer lives on the last row).
    let bottom_limit = inner.y as i32 + inner.height as i32;

    // Row 0 of the interior: bold title.
    let title_line: Line = vec![Span::new(truncate(&state.title, width)).bold()];
    draw_line(
        buf,
        inner,
        x0,
        inner.y as i32,
        &title_line,
        theme.text_base,
        theme.dialog_bg,
    );

    let mut y = inner.y as i32 + 1;

    // Optional muted description under the title (Select / Prompt).
    if matches!(state.kind, DialogKind::Select | DialogKind::Prompt)
        && !state.description.is_empty()
    {
        for text in wrap_text(&state.description, width)
            .into_iter()
            .take(MAX_DESCRIPTION_LINES)
        {
            if y >= bottom_limit - 1 {
                break;
            }
            draw_plain(buf, inner, x0, y, &text, theme.text_muted, theme);
            y += 1;
        }
    }

    match state.kind {
        DialogKind::Select => {
            draw_input_row(buf, inner, x0, x1, y, state, theme, "");
            y += 2; // search row + blank row
            draw_list(buf, inner, x0, x1, state, theme, y, bottom_limit);
        }
        DialogKind::Info => {
            y += 1; // blank row between title and list
            draw_list(buf, inner, x0, x1, state, theme, y, bottom_limit);
        }
        DialogKind::Prompt => {
            draw_input_row(buf, inner, x0, x1, y, state, theme, "> ");
            if state.query.is_empty() && !state.placeholder.is_empty() {
                // Muted placeholder after the cursor when the value is empty.
                let prefix_w = UnicodeWidthStr::width("> ");
                let room = width.saturating_sub(prefix_w + 2);
                if room > 0 {
                    let ph = truncate(&state.placeholder, room);
                    draw_plain(
                        buf,
                        inner,
                        x0 + prefix_w as i32 + 2,
                        y,
                        &ph,
                        theme.text_muted,
                        theme,
                    );
                }
            }
        }
        DialogKind::Confirm => {
            draw_confirm_body(buf, inner, x0, y, bottom_limit - 1, state, theme);
        }
    }

    draw_footer(buf, inner, state, theme);
    (rect, inner)
}

fn draw_plain(buf: &mut Buffer, inner: Rect, x: i32, y: i32, text: &str, fg: Rgba, theme: &Theme) {
    if y < inner.y as i32 || y >= inner.y as i32 + inner.height as i32 {
        return;
    }
    let spans: Line = vec![Span::new(text.to_string())];
    draw_line(buf, inner, x, y, &spans, fg, theme.dialog_bg);
}

/// The search (`Select`) or prompt (`Prompt`, with `> ` prefix) input row:
/// the query (or the placeholder when empty) followed by the cursor glyph.
#[allow(clippy::too_many_arguments)]
fn draw_input_row(
    buf: &mut Buffer,
    inner: Rect,
    x0: i32,
    x1: i32,
    y: i32,
    state: &DialogState,
    theme: &Theme,
    prefix: &str,
) {
    if y < inner.y as i32 || y >= inner.y as i32 + inner.height as i32 {
        return;
    }
    let width = inner.width as usize;
    let row = Rect::new(inner.x, y as u16, inner.width, 1);
    let prefix_w = UnicodeWidthStr::width(prefix);
    let text_w = width.saturating_sub(prefix_w);
    let (body, fg) = if state.query.is_empty() {
        if prefix.is_empty() {
            (truncate(&state.placeholder, text_w), theme.text_faint)
        } else {
            (String::new(), theme.text_muted)
        }
    } else {
        (truncate(&state.query, text_w), theme.text_base)
    };
    if !prefix.is_empty() {
        draw_plain(buf, row, x0, y, prefix, theme.text_muted, theme);
    }
    if !body.is_empty() {
        draw_plain(buf, row, x0 + prefix_w as i32, y, &body, fg, theme);
    }
    let cx = x0 + (prefix_w + UnicodeWidthStr::width(body.as_str())).min(width) as i32;
    if cx < x1 {
        let spans: Line = vec![Span::new(CURSOR)];
        draw_line(buf, row, cx, y, &spans, theme.text_muted, theme.dialog_bg);
    }
}

/// Confirmation message, wrapped and vertically centred between `y` and
/// `body_end` (exclusive), each line led by a danger bar.
fn draw_confirm_body(
    buf: &mut Buffer,
    inner: Rect,
    x0: i32,
    y: i32,
    body_end: i32,
    state: &DialogState,
    theme: &Theme,
) {
    if y >= body_end {
        return;
    }
    let width = inner.width as usize;
    let lines = confirm_lines(state, width);
    let available = (body_end - y) as usize;
    let top = y + (available.saturating_sub(lines.len()) / 2) as i32;
    let mut cy = top;
    for text in &lines {
        if cy >= body_end {
            break;
        }
        let row = Rect::new(inner.x, cy as u16, inner.width, 1);
        let bar: Line = vec![Span::new("┃ ").with_fg(theme.error)];
        draw_line(buf, row, x0, cy, &bar, theme.error, theme.dialog_bg);
        let spans: Line = vec![Span::new(text.clone())];
        draw_line(
            buf,
            row,
            x0 + 2,
            cy,
            &spans,
            theme.text_base,
            theme.dialog_bg,
        );
        cy += 1;
    }
}

/// Rounded border with a `dialog_bg` fill.
fn draw_box(buf: &mut Buffer, rect: Rect, theme: &Theme) {
    fill(buf, rect, theme.dialog_bg);
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let left = rect.x;
    let right = rect.x + rect.width - 1;
    let top = rect.y;
    let bottom = rect.y + rect.height - 1;
    let glyph = |buf: &mut Buffer, x: u16, y: u16, text: &str| {
        let spans: Line = vec![Span::new(text.to_string()).with_fg(theme.border)];
        draw_line(
            buf,
            rect,
            x as i32,
            y as i32,
            &spans,
            theme.border,
            theme.dialog_bg,
        );
    };
    glyph(buf, left, top, "╭");
    glyph(buf, right, top, "╮");
    glyph(buf, left, bottom, "╰");
    glyph(buf, right, bottom, "╯");
    let h = "─".repeat(rect.width.saturating_sub(2) as usize);
    if !h.is_empty() {
        let spans: Line = vec![Span::new(h).with_fg(theme.border)];
        draw_line(
            buf,
            rect,
            left as i32 + 1,
            top as i32,
            &spans,
            theme.border,
            theme.dialog_bg,
        );
        draw_line(
            buf,
            rect,
            left as i32 + 1,
            bottom as i32,
            &spans,
            theme.border,
            theme.dialog_bg,
        );
    }
    for y in (top + 1)..bottom {
        glyph(buf, left, y, "│");
        glyph(buf, right, y, "│");
    }
}

/// Draw the list inside `[y, body_end)`, with category headings and scroll
/// indicators when rows are clipped. `body_end` is the interior row just
/// below the list: the spacer row sits at `body_end` and the footer hints at
/// `body_end + 1`.
#[allow(clippy::too_many_arguments)]
fn draw_list(
    buf: &mut Buffer,
    inner: Rect,
    x0: i32,
    _x1: i32,
    state: &mut DialogState,
    theme: &Theme,
    y: i32,
    limit: i32,
) {
    let list_end = limit - 2; // spacer (limit-2) + footer (limit-1) stay free
    let width = inner.width as usize;
    if y >= list_end {
        return;
    }
    let rows = state.display_rows();
    if rows.is_empty() {
        let msg = if state.query.trim().is_empty() {
            "No items available"
        } else {
            "No results found"
        };
        draw_plain(
            buf,
            inner,
            x0,
            y,
            &truncate(msg, width),
            theme.text_muted,
            theme,
        );
        return;
    }

    let selected_row = rows
        .iter()
        .position(|r| matches!(r, DisplayRow::Item(i) if *i == state.selected));

    // Display rows available for the list, capped at MAX_LIST_ROWS.
    let capacity = ((list_end - y) as usize).min(MAX_LIST_ROWS).max(1);
    let clamp_scroll = |state: &mut DialogState, viewport: usize| -> usize {
        let max_scroll = rows.len().saturating_sub(viewport);
        let mut scroll = state.scroll.min(max_scroll);
        if viewport > 0 {
            if let Some(pos) = selected_row {
                if pos < scroll {
                    scroll = pos;
                } else if pos >= scroll + viewport {
                    scroll = pos + 1 - viewport;
                }
            }
        }
        scroll = scroll.min(max_scroll);
        state.scroll = scroll;
        scroll
    };

    let mut scroll = clamp_scroll(state, capacity);
    let show_top = scroll > 0;
    let show_bottom = scroll + capacity < rows.len();
    let viewport = capacity
        .saturating_sub(show_top as usize)
        .saturating_sub(show_bottom as usize)
        .max(1);
    scroll = clamp_scroll(state, viewport);
    let above = scroll;
    let below = rows.len().saturating_sub(scroll + viewport);

    let mut y = y;
    if above > 0 {
        let text = format!("↑ {above} more");
        draw_plain(buf, inner, x0, y, &text, theme.text_muted, theme);
        y += 1;
    }

    for row in rows.iter().skip(scroll).take(viewport) {
        if y >= list_end {
            break;
        }
        match *row {
            DisplayRow::Heading(idx) => {
                let cat = truncate(state.items[idx].category.as_str(), width.saturating_sub(1));
                draw_plain(
                    buf,
                    inner,
                    x0,
                    y,
                    &format!(" {cat}"),
                    theme.text_muted,
                    theme,
                );
            }
            DisplayRow::Item(idx) => {
                let selected = state.kind == DialogKind::Select && idx == state.selected;
                let item = &state.items[idx];
                draw_item_row(buf, inner, x0, y, item, state, theme, selected);
            }
        }
        y += 1;
    }

    if below > 0 && y < list_end {
        let text = format!("↓ {below} more");
        draw_plain(buf, inner, x0, y, &text, theme.text_muted, theme);
    }
}

/// One item row: title (bold, base), inline muted description, optional
/// right-aligned footer (and ` ✓` for the current item). Selected rows are
/// filled with `bg_raised_high` across the full inner width.
#[allow(clippy::too_many_arguments)]
fn draw_item_row(
    buf: &mut Buffer,
    inner: Rect,
    x0: i32,
    y: i32,
    item: &DialogItem,
    state: &DialogState,
    theme: &Theme,
    selected: bool,
) {
    let width = inner.width as usize;
    if selected {
        fill_row(buf, inner, x0, y, width as i32, theme.bg_raised_high);
    }

    let indent = if state.headered() { 2 } else { 0 };
    let is_current = !item.id.is_empty() && state.current_id.as_deref() == Some(item.id.as_str());

    let mut trailing = String::new();
    if is_current {
        trailing.push_str(CURRENT_MARK);
    }
    if !item.footer.is_empty() {
        if !trailing.is_empty() {
            trailing.push(' ');
        }
        trailing.push_str(&item.footer);
    }
    let trailing_used = if trailing.is_empty() {
        0
    } else {
        (UnicodeWidthStr::width(trailing.as_str()).min(width.saturating_sub(indent + 1)) + 1)
            .min(width)
    };
    let text_w = width
        .saturating_sub(indent)
        .saturating_sub(trailing_used)
        .max(1);

    let title_fg = theme.text_base;
    let secondary_fg = if selected {
        theme.text_base
    } else {
        theme.text_muted
    };

    // Selected rows paint the highlight across every cell they write, so the
    // spans carry the highlight background too (draw_line's default).
    let row_bg = if selected {
        theme.bg_raised_high
    } else {
        theme.dialog_bg
    };

    let mut spans: Line = Vec::new();
    if indent > 0 {
        spans.push(Span::new("  ").with_bg(row_bg));
    }
    let title = truncate(&item.title, text_w);
    let title_w = UnicodeWidthStr::width(title.as_str());
    spans.push(Span::new(title).with_fg(title_fg).with_bg(row_bg).bold());
    if !item.description.is_empty() && title_w + 2 < text_w {
        let desc = truncate(&item.description, text_w - title_w - 2);
        spans.push(
            Span::new(format!("  {desc}"))
                .with_fg(secondary_fg)
                .with_bg(row_bg),
        );
    }
    draw_line(buf, inner, x0, y, &spans, title_fg, row_bg);

    if !trailing.is_empty() {
        let shown = truncate(&trailing, width.saturating_sub(indent).max(1));
        let shown_w = UnicodeWidthStr::width(shown.as_str());
        let tx = x0 + width as i32 - shown_w as i32;
        let fg = if is_current {
            theme.success
        } else {
            secondary_fg
        };
        let spans: Line = vec![Span::new(shown).with_fg(fg).with_bg(row_bg)];
        draw_line(buf, inner, tx, y, &spans, fg, row_bg);
    }
}

/// Footer hints row at the bottom interior row of the box.
fn draw_footer(buf: &mut Buffer, inner: Rect, state: &DialogState, theme: &Theme) {
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let y = inner.y as i32 + inner.height as i32 - 1;
    fill_row(
        buf,
        inner,
        inner.x as i32,
        y,
        inner.width as i32,
        theme.dialog_bg,
    );

    let hints = state.footer_hints();
    if hints.is_empty() {
        return;
    }
    let danger = state.danger;

    let mut x = inner.x as i32;
    let right = inner.x as i32 + inner.width as i32;
    for (i, (key, label)) in hints.iter().enumerate() {
        if i > 0 {
            x += 2;
        }
        let room = (right - x).max(0) as usize;
        if room == 0 {
            break;
        }
        let is_danger = danger && key == "enter";
        let key_fg = if is_danger {
            theme.error
        } else {
            theme.text_muted
        };
        let label_fg = if is_danger {
            theme.error
        } else {
            theme.dialog_footer_muted
        };
        let key_w = UnicodeWidthStr::width(key.as_str());
        let pair_w = key_w + 1 + UnicodeWidthStr::width(label.as_str());
        if pair_w > room {
            // Clip the last pair to the remaining columns.
            let key_part = truncate(key, room);
            let kw = UnicodeWidthStr::width(key_part.as_str());
            let mut spans: Line = vec![Span::new(key_part).with_fg(key_fg)];
            if kw + 1 < room {
                let rest = room.saturating_sub(kw + 1);
                spans.push(Span::new(format!(" {}", truncate(label, rest))).with_fg(label_fg));
            }
            draw_line(buf, inner, x, y, &spans, label_fg, theme.dialog_bg);
            break;
        }
        let spans: Line = vec![
            Span::new(key.clone()).with_fg(key_fg),
            Span::new(format!(" {label}")).with_fg(label_fg),
        ];
        let used = draw_line(buf, inner, x, y, &spans, label_fg, theme.dialog_bg);
        x += used;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn item(id: &str, title: &str) -> DialogItem {
        DialogItem {
            id: id.to_string(),
            title: title.to_string(),
            description: String::new(),
            category: String::new(),
            search: String::new(),
            footer: String::new(),
        }
    }

    /// Collect every cell symbol inside `rect` row by row.
    fn rect_text(buf: &Buffer, rect: Rect) -> Vec<String> {
        let mut rows = Vec::new();
        for y in rect.top()..rect.bottom() {
            let mut s = String::new();
            for x in rect.left()..rect.right() {
                if let Some(cell) = buf.cell((x, y)) {
                    s.push_str(cell.symbol());
                }
            }
            rows.push(s);
        }
        rows
    }

    fn all_text(buf: &Buffer, rect: Rect) -> String {
        rect_text(buf, rect).join("\n")
    }

    #[test]
    fn dialog_filter_scores_and_orders() {
        let items = vec![
            item("a", "claude-sonnet-4"),
            item("b", "gpt-4o"),
            item("c", "gemini"),
        ];
        let mut state = DialogState::select("Models", items);
        state.query = "son".to_string();
        let filtered = state.filtered();
        assert_eq!(filtered, vec![0], "only claude-sonnet-4 matches 'son'");
        assert_eq!(filtered[0], 0);
    }

    #[test]
    fn selection_wraps_and_skips_filtered() {
        let items = vec![
            item("a", "claude-sonnet-4"),
            item("b", "gpt-4o"),
            item("c", "gemini"),
        ];
        let mut state = DialogState::select("Models", items);
        state.selected = 0;
        state.move_selection(-1);
        assert_eq!(state.selected, 2, "wraps to the last item");
        assert_eq!(state.selected, *state.filtered().last().unwrap());

        // Only "gemini" survives the filter, so selection stays on it.
        state.query = "gem".to_string();
        state.selected = 2;
        state.move_selection(1);
        assert_eq!(state.selected, 2);
        state.move_selection(-1);
        assert_eq!(state.selected, 2);
    }

    #[test]
    fn grouped_headers_hidden_while_searching() {
        let mut a = item("a", "Claude Sonnet");
        a.category = "Anthropic".to_string();
        let mut b = item("b", "GPT-4o");
        b.category = "OpenAI".to_string();
        let mut state = DialogState::select("Models", vec![a, b]);
        assert!(state.headered(), "categories group without a query");
        state.query = "x".to_string();
        assert!(!state.headered(), "headings hide while searching");
    }

    #[test]
    fn dialog_rect_centered_and_clamped() {
        let terminal = Rect::new(0, 0, 100, 30);
        let rect = dialog_rect(terminal, DIALOG_WIDTH_SMALL);
        assert_eq!(rect.width, 60);
        assert_eq!(rect.x, 20);
        assert!(rect.height >= MIN_DIALOG_HEIGHT && rect.height <= 30);
        assert_eq!(rect.y + rect.height / 2, 15, "vertically centred");

        let narrow = Rect::new(0, 0, 40, 20);
        let rect = dialog_rect(narrow, DIALOG_WIDTH_SMALL);
        assert_eq!(rect.width, 36);
        assert_eq!(rect.x, 2);
    }

    #[test]
    fn confirm_draws_message_and_danger_footer() {
        let theme = Theme::dark();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let mut state = DialogState::confirm(
            "Delete session",
            "This permanently removes the session transcript.",
            "delete",
        );
        let (rect, _inner) = draw_dialog(&mut buf, area, &mut state, &theme);
        let text = all_text(&buf, rect);
        assert!(text.contains("permanently"), "message drawn: {text}");
        assert!(text.contains("delete"), "confirm label drawn: {text}");
        assert!(text.contains("esc"), "cancel hint drawn: {text}");
        assert!(text.contains("Delete session"), "title drawn: {text}");

        // The danger confirm label uses `theme.error`.
        let error_rgb = ratatui::style::Color::Rgb(theme.error.r, theme.error.g, theme.error.b);
        let mut saw_error = false;
        for y in rect.top()..rect.bottom() {
            for x in rect.left()..rect.right() {
                if let Some(cell) = buf.cell((x, y)) {
                    if cell.fg == error_rgb && cell.symbol() != " " {
                        saw_error = true;
                    }
                }
            }
        }
        assert!(saw_error, "danger footer rendered in theme.error");
    }

    #[test]
    fn select_draws_title_and_selected_highlight() {
        let theme = Theme::dark();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let items = vec![
            item("a", "Claude Sonnet"),
            item("b", "GPT-4o"),
            item("c", "Gemini"),
        ];
        let mut state = DialogState::select("Models", items);
        state.selected = 1;
        let (rect, inner) = draw_dialog(&mut buf, area, &mut state, &theme);
        let text = all_text(&buf, rect);
        assert!(text.contains("Models"), "title drawn: {text}");
        assert!(text.contains("GPT-4o"), "items drawn: {text}");

        let high = ratatui::style::Color::Rgb(
            theme.bg_raised_high.r,
            theme.bg_raised_high.g,
            theme.bg_raised_high.b,
        );
        let row_of = |needle: &str| -> Option<u16> {
            (inner.top()..inner.bottom()).find(|&y| {
                rect_text(&buf, Rect::new(inner.x, y, inner.width, 1))
                    .first()
                    .map(|row| row.contains(needle))
                    .unwrap_or(false)
            })
        };
        let y = row_of("GPT-4o").expect("selected row drawn");
        assert_eq!(
            buf.cell((inner.x, y)).unwrap().bg,
            high,
            "selected row background is bg_raised_high"
        );
        // The highlight spans the full inner width.
        let right = inner.x + inner.width - 1;
        assert_eq!(
            buf.cell((right, y)).unwrap().bg,
            high,
            "highlight reaches the edge"
        );
        let other_y = row_of("Gemini").expect("unselected row drawn");
        assert_ne!(
            buf.cell((inner.x, other_y)).unwrap().bg,
            high,
            "unselected row is not highlighted"
        );
    }

    #[test]
    fn scroll_keeps_selection_visible() {
        let theme = Theme::dark();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let items: Vec<DialogItem> = (0..30)
            .map(|i| item(&format!("i{i}"), &format!("Item {i:02}")))
            .collect();
        let mut state = DialogState::select("Pick", items);
        state.selected = 20;
        let (rect, _inner) = draw_dialog(&mut buf, area, &mut state, &theme);
        assert!(state.scroll > 0, "scroll adjusted, got {}", state.scroll);
        let text = all_text(&buf, rect);
        assert!(text.contains("Item 20"), "selected item drawn: {text}");
        assert!(text.contains("more"), "scroll indicators present: {text}");
        assert!(text.contains('↑'), "top indicator present: {text}");
        assert!(text.contains('↓'), "bottom indicator present: {text}");
    }

    #[test]
    fn prompt_draws_cursor() {
        let theme = Theme::dark();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let mut state = DialogState::prompt("Rename session", "New title");
        dialog_push_char(&mut state, 'a');
        dialog_push_char(&mut state, 'b');
        dialog_push_char(&mut state, 'c');
        let (rect, _inner) = draw_dialog(&mut buf, area, &mut state, &theme);
        let text = all_text(&buf, rect);
        assert!(text.contains("> abc"), "prompt row drawn: {text}");
        assert!(text.contains("▏"), "cursor drawn: {text}");
        dialog_backspace(&mut state);
        assert_eq!(state.query, "ab");
    }

    #[test]
    fn info_lists_without_search_row() {
        let theme = Theme::dark();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let mut a = item("a", "Server one");
        a.category = "Local".to_string();
        a.description = "connected".to_string();
        let mut state = DialogState::info("Status", vec![a]);
        let (rect, _inner) = draw_dialog(&mut buf, area, &mut state, &theme);
        let text = all_text(&buf, rect);
        assert!(text.contains("Status"), "title: {text}");
        assert!(text.contains("Local"), "category heading: {text}");
        assert!(text.contains("Server one"), "item: {text}");
        assert!(text.contains("connected"), "description: {text}");
        assert!(text.contains("esc close"), "default footer: {text}");
        assert!(!text.contains("▏"), "info dialogs have no search cursor");
    }

    #[test]
    fn filter_matches_search_text_and_keeps_order() {
        let mut a = item("a", "Alpha");
        a.search = "sonnet".to_string();
        let b = item("b", "Beta");
        let mut state = DialogState::select("T", vec![a, b]);
        state.query = "sonnet".to_string();
        assert_eq!(state.filtered(), vec![0]);
        state.query.clear();
        assert_eq!(state.filtered(), vec![0, 1]);
    }

    #[test]
    fn current_item_and_footer_hints_render() {
        let theme = Theme::dark();
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let mut a = item("a", "Claude Sonnet");
        a.footer = "current".to_string();
        let b = item("b", "GPT-4o");
        let mut state = DialogState::select("Models", vec![a, b]);
        state.current_id = Some("a".to_string());
        state.footer = vec![
            ("enter".to_string(), "choose".to_string()),
            ("esc".to_string(), "back".to_string()),
        ];
        let (rect, _inner) = draw_dialog(&mut buf, area, &mut state, &theme);
        let text = all_text(&buf, rect);
        assert!(text.contains('✓'), "current mark: {text}");
        assert!(text.contains("current"), "row footer: {text}");
        assert!(text.contains("enter choose"), "custom footer: {text}");
        assert!(text.contains("esc back"), "custom footer: {text}");
    }
}
