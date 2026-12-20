//! Prompt box, autocomplete suggestions and footer status.
//!
//! Ported from opencode v2.6.3 `component/prompt/index.tsx` (box, border
//! highlight, placeholder, interrupt status), `component/prompt/metadata.tsx`
//! (the metadata row layout algorithm) and
//! `feature-plugins/prompt/footer.tsx` (footer shortcut hints).
//!
//! The prompt block is drawn top to bottom as:
//!
//! ```text
//!   suggestions          one row each, above the box
//!  ┌──────────────────────────────┐   (the box has one column, the left `│`;
//!  │                              │    there is no top or right border)
//!  │ image: shot.png              │   paddingTop (blank), then attachments
//!  │ the prompt text              │   editor rows; the cursor cell is reversed
//!  │                              │   gap
//!  ╹ build · model · high ▀▀▀▀▀▀▀   metadata row, overdrawn by the `╹▀▀▀` bar
//!   ⠋ esc interrupt      ctrl+p commands   footer
//! ```
//!
//! Total height is `suggestions + text_rows + attachments + 5`.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use crate::editor::{visual_rows, Editor};
use crate::theme::{Rgba, Theme};
use crate::ui::{draw_line, fill, line_width, take_width, truncate, truncate_left, Span};

/// Prompt input mode. `Shell` swaps the placeholder and footer hints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Shell,
}

pub const NORMAL_PLACEHOLDERS: [&str; 3] = [
    "Fix a TODO in the codebase",
    "What is the tech stack of this project?",
    "Fix broken tests",
];

pub const SHELL_PLACEHOLDERS: [&str; 3] = ["ls -la", "git status", "pwd"];

/// Everything the prompt view needs that lives outside the text buffer.
#[derive(Clone, Debug)]
pub struct PromptState {
    pub editor: Editor,
    pub mode: Mode,
    pub placeholder_index: usize,
    /// `Some` while a second `esc` would hard-interrupt the running turn.
    pub interrupt_armed_until: Option<Instant>,
    /// `Some` while `esc` would leave shell mode.
    pub esc_armed_until: Option<Instant>,
    pub running: bool,
    /// `(label, hint)` suggestion rows drawn above the box.
    pub suggestions: Vec<(String, String)>,
    pub selected_suggestion: Option<usize>,
    /// Footer location label (directory, optionally `:branch`).
    pub location: Option<String>,
    /// Attachment labels drawn inside the box above the text.
    pub attachments: Vec<String>,
}

impl Default for PromptState {
    fn default() -> Self {
        PromptState {
            editor: Editor::new(),
            mode: Mode::Normal,
            placeholder_index: 0,
            interrupt_armed_until: None,
            esc_armed_until: None,
            running: false,
            suggestions: Vec::new(),
            selected_suggestion: None,
            location: None,
            attachments: Vec::new(),
        }
    }
}

/// Metadata row inputs (agent, model, provider, variant, limit).
#[derive(Clone, Debug, Default)]
pub struct PromptMeta {
    pub agent: String,
    pub auto: bool,
    pub model: String,
    pub provider: String,
    pub variant: Option<String>,
    /// `(text, danger)`: e.g. `("8% left", true)`.
    pub limit: Option<(String, bool)>,
}

/// Height/width of the prompt block, returned by both layout and drawing.
#[derive(Clone, Debug, Default)]
pub struct PromptLayout {
    pub height: u16,
    /// Layout diagnostics asserted by tests; kept for debugging layout math.
    #[allow(dead_code)]
    pub inner_width: u16,
    #[allow(dead_code)]
    pub text_rows: usize,
}

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_FRAME_MS: u128 = 80;

/// Current spinner glyph. Driven by wall-clock time so redraws animate.
pub fn spinner_frame() -> &'static str {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    SPINNER_FRAMES[((millis / SPINNER_FRAME_MS) as usize) % SPINNER_FRAMES.len()]
}

/// Left/right padding inside the box: 1 below 44 terminal columns, else 2.
fn pad_for(width: u16) -> u16 {
    if width < 44 {
        1
    } else {
        2
    }
}

/// opencode `maxHeight = Math.max(6, Math.floor(terminalHeight / 3))`.
fn max_text_rows(terminal_height: u16) -> usize {
    ((terminal_height as usize) / 3).max(6)
}

fn armed_at(deadline: &Option<Instant>, now: Instant) -> bool {
    deadline.map(|until| until > now).unwrap_or(false)
}

fn inner_width_for(width: u16) -> usize {
    width.saturating_sub(pad_for(width) * 2).max(1) as usize
}

/// Rows the prompt block occupies *below* the suggestions: the box
/// (1 paddingTop + text_rows + attachments + 1 gap + 1 metadata =
/// text_rows + attachments + 3) plus 1 corner/bottom-bar row plus 1 footer row.
///
/// The reference puts the metadata in the row that also closes the box (the
/// `╹▀▀▀` bar is drawn over it), so the total is
/// `suggestions + text_rows + attachments + 5`.
fn box_height(text_rows: usize, attachments: usize) -> usize {
    // paddingTop(1) + text + attachments + gap(1) + metadata(1) + corner(1) + footer(1)
    text_rows + attachments + 5
}

/// Layout of the prompt block.
///
/// The returned `height` is what the block wants. When `draw_prompt` is handed
/// an `area` whose height is the layout height at *full* text rows, it treats
/// `area.height * 3` as the terminal height (so the text area is capped at
/// `max(6, terminal_height / 3)` rows) and scrolls longer editors to the
/// cursor. An `area` taller than the block draws the block top-aligned; an
/// `area` shorter than the block clips it.
pub fn layout_height(
    state: &PromptState,
    meta: &PromptMeta,
    width: u16,
    terminal_height: u16,
) -> PromptLayout {
    let _ = meta;
    let inner_width = inner_width_for(width);
    let rows = visual_rows(&state.editor, inner_width).0.len();
    let text_rows = rows.min(max_text_rows(terminal_height));
    let height = state.suggestions.len() + box_height(text_rows, state.attachments.len());
    PromptLayout {
        height: height as u16,
        inner_width: inner_width as u16,
        text_rows,
    }
}

/// Draw one row into `area` at `(x, y)`: the whole row is filled with
/// `default_bg`, then each span is painted left to right. Later spans overwrite
/// earlier ones where a row is too narrow to hold everything, and an oversized
/// span is clipped from the left so its tail (the newest state) stays visible.
fn draw_row(
    buf: &mut Buffer,
    area: Rect,
    y: i32,
    x: i32,
    spans: &[Span],
    default_fg: Rgba,
    default_bg: Rgba,
    clip: Option<usize>,
) {
    if y < area.top() as i32 || y >= area.bottom() as i32 || area.width == 0 {
        return;
    }
    let left = area.left() as i32;
    let row_w = clip
        .map(|w| w.min(area.width as usize))
        .unwrap_or(area.width as usize);
    if row_w == 0 {
        return;
    }
    let right = (left + row_w as i32).min(area.right() as i32);
    if right <= left {
        return;
    }
    let start = x.max(left).min(right);
    if start < right {
        fill(
            buf,
            Rect::new(start as u16, y as u16, (right - start) as u16, 1),
            default_bg,
        );
    }
    let mut cx = start;
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        if cx >= right {
            break;
        }
        let sw = UnicodeWidthStr::width(span.text.as_str());
        let sx = cx;
        let avail = (right - cx) as usize;
        if sw <= avail {
            let one = [span.clone()];
            draw_line(buf, area, cx, y, &one, default_fg, default_bg);
        } else {
            let tail = truncate_left(&span.text, avail);
            let mut cut = span.clone();
            cut.text = tail;
            let one = [cut];
            draw_line(buf, area, cx, y, &one, default_fg, default_bg);
        }
        cx = sx + sw as i32;
    }
}

/// One piece of the metadata row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetaPiece {
    pub text: String,
    pub color: Option<Rgba>,
    pub bold: bool,
}

fn piece(text: impl Into<String>, color: Option<Rgba>, bold: bool) -> MetaPiece {
    MetaPiece {
        text: text.into(),
        color,
        bold,
    }
}

const GRAY_100: Rgba = Rgba::hex(0xffffff);
const GRAY_300: Rgba = Rgba::hex(0x808080);

/// The three candidate rows of opencode `promptMetadataLayout`
/// (`component/prompt/metadata.tsx`), widest first:
/// 1. agent, auto, model, provider, variant, limit
/// 2. agent, model, provider, variant, limit
/// 3. agent, model, variant, limit
///
/// `agent` and `provider` are dropped outright on terminals narrower than 44
/// columns. A limit is prefixed with one space because the reference gives it
/// `marginLeft={1}` and *then* joins with `" "` (hence two spaces before it).
fn metadata_candidates(terminal_width: u16, meta: &PromptMeta) -> [Vec<MetaPiece>; 3] {
    let agent: Option<&str> = if terminal_width < 44 || meta.agent.is_empty() {
        None
    } else {
        Some(meta.agent.as_str())
    };
    let provider: Option<&str> = if terminal_width < 44 || meta.provider.is_empty() {
        None
    } else {
        Some(meta.provider.as_str())
    };
    let variant = meta.variant.as_deref().filter(|v| !v.is_empty());
    let limit = meta
        .limit
        .as_ref()
        .map(|(t, _)| t.as_str())
        .filter(|t| !t.is_empty());

    // Built by an explicit helper rather than a closure: rustc 1.98 miscompiles
    // a closure called several times inside an array literal (const-prop
    // merges the arguments), which silently dropped/enabled `auto`.
    let mut full = Vec::new();
    if let Some(a) = agent {
        full.push(piece(a, Some(GRAY_100), false));
    }
    if meta.auto {
        full.push(piece("auto", Some(GRAY_300), false));
    }
    if !meta.model.is_empty() {
        if agent.is_some() {
            full.push(piece("·", Some(GRAY_300), false));
        }
        full.push(piece(meta.model.clone(), Some(GRAY_100), false));
    }
    if let Some(p) = provider {
        full.push(piece(p, Some(GRAY_300), false));
    }
    if let Some(var) = variant {
        full.push(piece("·", Some(GRAY_300), false));
        full.push(piece(var, Some(GRAY_100), true));
    }
    if let Some(l) = limit {
        full.push(piece(format!(" {l}"), Some(GRAY_300), false));
    }

    let mut no_auto = full.clone();
    if meta.auto {
        no_auto.retain(|p| p.text != "auto");
    }

    let mut minimal = no_auto.clone();
    if let Some(p) = provider {
        minimal.retain(|m| m.text != p);
    }

    [full, no_auto, minimal]
}

fn joined_width(pieces: &[MetaPiece]) -> usize {
    pieces
        .iter()
        .map(|p| UnicodeWidthStr::width(p.text.as_str()))
        .sum::<usize>()
        + pieces.len().saturating_sub(1)
}

/// Locale.truncateWidth + `replace(/\s+…$/, "…")`.
fn truncate_width_ellipsis(text: &str, width: usize) -> String {
    let mut out = truncate(text, width);
    if out.ends_with('…') {
        let trimmed = out.trim_end_matches('…').trim_end().to_string();
        out = format!("{trimmed}…");
    }
    out
}

/// Layout of the metadata row for the given inner width.
pub fn metadata_layout(width: usize, terminal_width: u16, meta: &PromptMeta) -> Vec<MetaPiece> {
    let candidates = metadata_candidates(terminal_width, meta);
    if let Some(fit) = candidates.into_iter().find(|c| joined_width(c) <= width) {
        return fit;
    }

    let agent: Option<&str> = if terminal_width < 44 || meta.agent.is_empty() {
        None
    } else {
        Some(meta.agent.as_str())
    };
    let variant = meta.variant.as_deref().filter(|v| !v.is_empty());
    let limit = meta
        .limit
        .as_ref()
        .map(|(t, _)| t.as_str())
        .filter(|t| !t.is_empty());

    let prefix_w = agent.map(|a| UnicodeWidthStr::width(a) + 3).unwrap_or(0);
    let mut suffix = String::new();
    if let Some(v) = variant {
        suffix.push_str(" · ");
        suffix.push_str(v);
    }
    if let Some(l) = limit {
        suffix.push_str("  ");
        suffix.push_str(l);
    }
    let available = width.saturating_sub(prefix_w + UnicodeWidthStr::width(suffix.as_str()));
    let model = truncate_width_ellipsis(&meta.model, available.max(9));

    let mut minimal = metadata_candidates(terminal_width, meta)[2].clone();
    for p in minimal.iter_mut() {
        if p.text == meta.model {
            p.text = model.clone();
        }
    }
    minimal
}

/// Colour a metadata piece for the current theme.
fn meta_span(p: &MetaPiece, meta: &PromptMeta, theme: &Theme) -> Span {
    let muted = theme.text_muted;
    if p.text == "auto" || p.text == "·" {
        return Span::new(&p.text).with_fg(muted);
    }
    if !meta.agent.is_empty() && p.text == meta.agent {
        let color = theme.agent_color(&meta.agent);
        return Span::new(&p.text).with_fg(color);
    }
    if !meta.model.is_empty() && p.text == meta.model {
        return Span::new(&p.text).with_fg(theme.text_base);
    }
    if !meta.provider.is_empty() && p.text == meta.provider {
        return Span::new(&p.text).with_fg(muted);
    }
    if let Some(v) = meta.variant.as_deref() {
        if p.text == v {
            let mut s = Span::new(&p.text).with_fg(theme.warning);
            s.bold = true;
            return s;
        }
    }
    if let Some((l, danger)) = meta.limit.as_ref() {
        if p.text.trim() == l.trim() {
            let fg = if *danger { theme.error } else { muted };
            return Span::new(&p.text).with_fg(fg);
        }
    }
    match p.color {
        Some(c) => Span::new(&p.text).with_fg(c),
        None => Span::new(&p.text).with_fg(theme.text_base),
    }
}

fn meta_spans(pieces: &[MetaPiece], meta: &PromptMeta, theme: &Theme) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for (i, p) in pieces.iter().enumerate() {
        if i > 0 {
            spans.push(Span::new(" ").with_fg(theme.text_muted));
        }
        spans.push(meta_span(p, meta, theme));
    }
    spans
}

/// Left-hand footer content.
///
/// While a turn is running this is a one-space indent, the spinner glyph and
/// the interrupt hint (`esc` + `interrupt`, or the whole
/// `esc again to interrupt` in the warning colour once armed). When idle with
/// `location`, the location text is returned in `theme.text_muted` (the
/// `location.is_some()` shape is what distinguishes it from the interrupt
/// hint).
pub fn footer_hints(
    width: usize,
    mode: &Mode,
    running: bool,
    armed_interrupt: bool,
    location: Option<&str>,
    theme: &Theme,
) -> Vec<Span> {
    let _ = (width, mode);
    let mut spans: Vec<Span> = Vec::new();
    if running {
        spans.push(Span::new(" ").with_fg(theme.text_muted));
        spans.push(Span::new(spinner_frame()).with_fg(theme.text_muted));
        spans.push(Span::new(" ").with_fg(theme.text_muted));
        if armed_interrupt {
            spans.push(
                Span::new("esc again to interrupt")
                    .with_fg(theme.warning)
                    .bold(),
            );
        } else {
            spans.push(Span::new("esc").with_fg(theme.text_base));
            spans.push(Span::new(" interrupt").with_fg(theme.text_muted).dimmed());
        }
    } else if let Some(loc) = location {
        let text = if loc.is_empty() { " " } else { loc };
        spans.push(Span::new(text).with_fg(theme.text_muted));
    }
    spans
}

/// Right-aligned footer shortcut hints.
pub fn footer_right_hints(width: usize, mode: &Mode, theme: &Theme) -> Vec<Span> {
    match mode {
        Mode::Shell => vec![
            Span::new("esc ").with_fg(theme.text_base),
            Span::new(if width < 44 {
                "shell"
            } else {
                "exit shell mode"
            })
            .with_fg(theme.text_muted)
            .dimmed(),
        ],
        Mode::Normal => {
            if width < 44 {
                Vec::new()
            } else {
                vec![
                    Span::new("ctrl+p").with_fg(theme.text_base),
                    Span::new(" commands").with_fg(theme.text_muted).dimmed(),
                ]
            }
        }
    }
}

/// Placeholder for the current mode, e.g. `Ask anything… "Fix broken tests"`.
fn placeholder_text(state: &PromptState) -> Option<String> {
    let (set, prefix) = match state.mode {
        Mode::Normal => (&NORMAL_PLACEHOLDERS[..], "Ask anything…"),
        Mode::Shell => (&SHELL_PLACEHOLDERS[..], "Run a command…"),
    };
    if set.is_empty() {
        return None;
    }
    let pick = set[state.placeholder_index % set.len()];
    Some(format!("{prefix} \"{pick}\""))
}

/// Draw the prompt block (suggestions, box, metadata, footer) into `area`.
///
/// `area.height` is expected to be the layout height at full text rows (or
/// larger); when it is smaller than the editor needs the text area scrolls to
/// keep the cursor row visible.
pub fn draw_prompt(
    buf: &mut Buffer,
    area: Rect,
    state: &PromptState,
    meta: &PromptMeta,
    theme: &Theme,
) -> PromptLayout {
    let now = Instant::now();
    let width = area.width;
    let pad = pad_for(width);
    let inner_width = inner_width_for(width);

    let (rows, cursor_row) = visual_rows(&state.editor, inner_width);
    let total_rows = rows.len();
    let suggestions = state.suggestions.len();
    let attachments = state.attachments.len();

    // The caller hands us the area at full text rows, so the terminal height it
    // was laid out for is `area.height * 3`; that yields the opencode
    // `max(6, terminal_height / 3)` cap without a separate parameter. An area
    // already shorter than the cap allows is capped by the rows it has.
    let available = (area.height as usize).saturating_sub(suggestions + 5 + attachments);
    let terminal_height_est = (area.height as usize)
        .saturating_mul(3)
        .min(u16::MAX as usize) as u16;
    let cap = max_text_rows(terminal_height_est).min(available.max(1));
    let text_rows = total_rows.min(cap);
    let scroll = if total_rows > text_rows {
        (cursor_row + 1)
            .saturating_sub(text_rows)
            .min(total_rows - text_rows)
    } else {
        0
    };

    let height = suggestions + box_height(text_rows, attachments);
    fill(buf, area, theme.bg_base);

    let mut y = area.top() as i32;

    // --- Suggestions, drawn above the box ---
    for (i, (label, hint)) in state.suggestions.iter().enumerate() {
        if y >= area.bottom() as i32 {
            break;
        }
        let selected = state.selected_suggestion == Some(i);
        let row_bg = if selected {
            theme.bg_raised_high
        } else {
            theme.bg_raised
        };
        let fg = if selected {
            theme.text_base
        } else {
            theme.text_muted
        };
        fill(buf, Rect::new(area.left(), y as u16, width, 1), row_bg);
        let label = take_width(label.as_str(), inner_width).replace('\t', " ");
        let spans = vec![Span::new(label).with_fg(fg).with_bg(row_bg)];
        draw_row(
            buf,
            area,
            y,
            area.left() as i32 + pad as i32,
            &spans,
            fg,
            row_bg,
            None,
        );
        let hint_w = UnicodeWidthStr::width(hint.as_str());
        if hint_w > 0 && hint_w < inner_width {
            let hx = area.right() as i32 - pad as i32 - hint_w as i32;
            let hspans = vec![Span::new(hint.as_str())
                .with_fg(theme.text_muted)
                .with_bg(row_bg)];
            draw_row(buf, area, y, hx, &hspans, theme.text_muted, row_bg, None);
        }
        y += 1;
    }

    // Row bookkeeping: the box runs from `box_top` through the gap row, then
    // one row holds the metadata and closes the box (`╹▀▀▀`), then the footer.
    let box_top = y;
    let content_bottom = box_top + 1 + text_rows as i32 + attachments as i32;
    let meta_y = content_bottom + 1;
    let corner_y = content_bottom + 2;
    let footer_y = corner_y + 1;

    // --- Border highlight: the border tinted toward the category colour ---
    let armed_interrupt = armed_at(&state.interrupt_armed_until, now);
    let armed_esc = armed_at(&state.esc_armed_until, now);
    let highlight = if armed_interrupt {
        theme.warning
    } else if armed_esc {
        theme.prompt_border().tint(theme.warning, 0.5)
    } else if state.mode == Mode::Shell {
        theme.prompt_border().tint(theme.categorical[1], 0.5)
    } else {
        theme.prompt_border()
    };
    let prompt_bg = theme.prompt_bg();
    let base_x = area.left() as i32;

    // --- Content rows: paddingTop, attachments, text, gap, metadata ---
    // The box interior is the prompt background from `box_top` through the
    // metadata row; the `╹▀▀▀` bar then overdraws the metadata row's cells.
    let box_rows = (meta_y - box_top + 1).clamp(0, u16::MAX as i32) as u16;
    fill(
        buf,
        Rect::new(area.left(), box_top as u16, width, box_rows),
        prompt_bg,
    );

    // The left border `│` on every row down to and including the gap row.
    for row in box_top..=meta_y {
        if row < area.top() as i32 || row >= area.bottom() as i32 {
            continue;
        }
        if let Some(cell) = buf.cell_mut((area.left(), row as u16)) {
            cell.set_style(Style::default().fg(highlight.color()).bg(prompt_bg.color()));
            cell.set_char('│');
        }
    }

    // Attachments.
    let mut row_y = box_top + 1;
    for name in &state.attachments {
        if row_y >= area.bottom() as i32 || row_y > content_bottom {
            break;
        }
        let text = take_width(format!("image: {name}").as_str(), inner_width);
        let spans = vec![Span::new(text).with_fg(theme.text_muted)];
        draw_row(
            buf,
            area,
            row_y,
            base_x + pad as i32,
            &spans,
            theme.text_muted,
            prompt_bg,
            Some(width as usize),
        );
        row_y += 1;
    }

    // Editor rows (windowed around the cursor).
    let inner_x = base_x + pad as i32;
    let placeholder = placeholder_text(state);
    let empty = state.editor.is_empty();
    for vi in 0..text_rows {
        if row_y >= area.bottom() as i32 || row_y > content_bottom {
            break;
        }
        let row = &rows[scroll + vi];
        let spans = if empty {
            match &placeholder {
                Some(p) => vec![Span::new(p.as_str()).with_fg(theme.text_muted)],
                None => Vec::new(),
            }
        } else {
            let text = take_width(row.text.as_str(), inner_width).replace('\t', " ");
            vec![Span::new(text).with_fg(theme.text_base)]
        };
        draw_row(
            buf,
            area,
            row_y,
            inner_x,
            &spans,
            theme.text_base,
            prompt_bg,
            Some((base_x + width as i32) as usize),
        );
        // Cursor cell (reverse video: base background, prompt background as ink).
        if let Some(col) = row.cursor_col {
            let cx = inner_x + col as i32;
            let limit = base_x + width as i32 - pad as i32;
            if cx >= area.left() as i32 && cx < area.right() as i32 && cx < limit {
                if let Some(cell) = buf.cell_mut((cx as u16, row_y as u16)) {
                    cell.set_bg(theme.text_base.color());
                    cell.set_fg(prompt_bg.color());
                    cell.modifier.insert(Modifier::BOLD);
                }
            }
        }
        row_y += 1;
    }

    // --- Metadata row (closes the box; the `╹▀▀▀` bar overdraws this row) ---
    if meta_y < area.bottom() as i32 {
        let pieces = metadata_layout(inner_width, width, meta);
        if !pieces.is_empty() {
            let spans = meta_spans(&pieces, meta, theme);
            draw_row(
                buf,
                area,
                meta_y,
                inner_x,
                &spans,
                theme.text_base,
                prompt_bg,
                Some((base_x + width as i32 - pad as i32) as usize),
            );
        }
    }

    // --- Corner row: `╹` then `▀` on the base background ---
    if corner_y < area.bottom() as i32 {
        fill(
            buf,
            Rect::new(area.left(), corner_y as u16, width, 1),
            theme.bg_base,
        );
        if let Some(cell) = buf.cell_mut((area.left(), corner_y as u16)) {
            cell.set_style(
                Style::default()
                    .fg(highlight.color())
                    .bg(theme.bg_base.color()),
            );
            cell.set_char('╹');
        }
        for x in (area.left() + 1)..area.right() {
            if let Some(cell) = buf.cell_mut((x, corner_y as u16)) {
                cell.set_style(
                    Style::default()
                        .fg(prompt_bg.color())
                        .bg(theme.bg_base.color()),
                );
                cell.set_char('▀');
            }
        }
    }

    // --- Footer row ---
    if footer_y < area.bottom() as i32 {
        fill(
            buf,
            Rect::new(area.left(), footer_y as u16, width, 1),
            theme.bg_base,
        );
        let right_spans = footer_right_hints(width as usize, &state.mode, theme);
        let right_w = line_width(&right_spans);
        let gap = 2usize;
        let right_start = if right_w > 0 && width as usize > right_w + gap + 1 {
            width as usize - right_w
        } else {
            width as usize
        };
        let left_budget = right_start.saturating_sub(gap).min(width as usize);
        let left_spans = footer_hints(
            width as usize,
            &state.mode,
            state.running,
            armed_interrupt,
            state.location.as_deref(),
            theme,
        );
        if left_budget > 0 && !left_spans.is_empty() {
            let left_area = Rect::new(area.left(), footer_y as u16, left_budget as u16, 1);
            draw_row(
                buf,
                left_area,
                footer_y,
                base_x,
                &left_spans,
                theme.text_base,
                theme.bg_base,
                Some(left_budget),
            );
        }
        if right_w > 0 && right_start < width as usize {
            let rx = base_x + right_start as i32;
            let right_area = Rect::new(rx as u16, footer_y as u16, right_w as u16, 1);
            draw_row(
                buf,
                right_area,
                footer_y,
                rx,
                &right_spans,
                theme.text_base,
                theme.bg_base,
                Some(right_w),
            );
        }
    }

    PromptLayout {
        height: height.min(area.height as usize) as u16,
        inner_width: inner_width as u16,
        text_rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Dir;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    fn full_meta() -> PromptMeta {
        PromptMeta {
            agent: "build".into(),
            auto: false,
            model: "claude-sonnet-4".into(),
            provider: "Anthropic".into(),
            variant: Some("high".into()),
            limit: None,
        }
    }

    fn joined(pieces: &[MetaPiece]) -> String {
        pieces
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn row_text(buf: &Buffer, area: Rect, y: u16) -> String {
        (area.left()..area.right())
            .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
            .collect()
    }

    fn style_of(spans: &[Span], needle: &str) -> Option<Span> {
        spans.iter().find(|s| s.text.contains(needle)).cloned()
    }

    fn draw(
        state: &PromptState,
        meta: &PromptMeta,
        width: u16,
        height: u16,
    ) -> (Buffer, Rect, PromptLayout) {
        let theme = Theme::dark();
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        let layout = draw_prompt(&mut buf, area, state, meta, &theme);
        (buf, area, layout)
    }

    #[test]
    fn metadata_fits_full_form() {
        let meta = full_meta();
        let pieces = metadata_layout(80, 120, &meta);
        let text = joined(&pieces);
        assert!(
            text.contains("build · claude-sonnet-4 Anthropic · high"),
            "got {text:?}"
        );
    }

    #[test]
    fn metadata_drops_provider_when_narrow() {
        let meta = full_meta();
        // The full row is 40 columns; without the provider the row is
        // `build · claude-sonnet-4 · high` (30 columns).
        assert!(joined(&metadata_layout(40, 120, &meta)).contains("Anthropic"));
        let text = joined(&metadata_layout(30, 120, &meta));
        assert!(!text.contains("Anthropic"), "got {text:?}");
        assert!(
            text.contains("build · claude-sonnet-4 · high"),
            "got {text:?}"
        );
    }

    #[test]
    fn metadata_narrow_terminal_hides_agent_and_provider() {
        let meta = full_meta();
        let text = joined(&metadata_layout(80, 30, &meta));
        assert!(!text.contains("build"), "got {text:?}");
        assert!(!text.contains("Anthropic"), "got {text:?}");
        assert!(text.contains("claude-sonnet-4"), "got {text:?}");
    }

    #[test]
    fn metadata_truncates_model_with_ellipsis() {
        let meta = full_meta();
        let pieces = metadata_layout(8, 120, &meta);
        let model = pieces
            .iter()
            .find(|p| p.text.starts_with("claude"))
            .expect("model piece");
        assert!(model.text.ends_with('…'), "got {model:?}");
        // The reference clamps the model to at least 9 columns.
        assert_eq!(
            UnicodeWidthStr::width(model.text.as_str()),
            9,
            "got {model:?}"
        );
    }

    #[test]
    fn limit_keeps_the_reference_double_space() {
        let mut meta = full_meta();
        meta.limit = Some(("42% left".into(), false));
        let text = joined(&metadata_layout(80, 120, &meta));
        assert!(text.ends_with("· high  42% left"), "got {text:?}");
    }

    #[test]
    fn shell_placeholder_used_in_shell_mode() {
        let meta = PromptMeta::default();
        let mut state = PromptState::default();
        state.mode = Mode::Shell;
        assert!(state.editor.is_empty());
        let (buf, area, layout) = draw(&state, &meta, 60, 20);
        let box_area = Rect::new(0, 0, area.width, layout.height);
        let mut found = false;
        for y in box_area.top()..box_area.bottom() {
            if row_text(&buf, box_area, y).contains("Run a command… \"") {
                found = true;
            }
        }
        assert!(found, "shell placeholder not drawn");
    }

    #[test]
    fn height_grows_with_lines_and_caps() {
        let meta = PromptMeta::default();
        let mut state = PromptState::default();
        state.editor.set("one line");
        let one = layout_height(&state, &meta, 60, 24);
        assert_eq!(one.text_rows, 1);
        assert_eq!(one.height, 1 + 5);

        state.editor.set(
            (0..10)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let many = layout_height(&state, &meta, 60, 24);
        assert_eq!(many.text_rows, 8, "max(6, 24/3)");
        // suggestions + paddingTop + 8 text rows + gap + metadata/corner + footer
        assert_eq!(many.height, 8 + 5);
        // A taller terminal fits all ten rows.
        let tall = layout_height(&state, &meta, 60, 60);
        assert_eq!(tall.text_rows, 10);
        assert_eq!(tall.height, 10 + 5);
    }

    #[test]
    fn interrupt_armed_warning_color() {
        let theme = Theme::dark();
        let hints = footer_hints(80, &Mode::Normal, true, true, None, &theme);
        let armed = style_of(&hints, "esc again to interrupt").expect("armed hint");
        assert_eq!(armed.fg, Some(theme.warning));

        let idle = footer_hints(80, &Mode::Normal, true, false, None, &theme);
        assert_eq!(
            style_of(&idle, "esc").expect("esc hint").fg,
            Some(theme.text_base)
        );
        assert_eq!(
            style_of(&idle, "interrupt").expect("interrupt hint").fg,
            Some(theme.text_muted)
        );
    }

    #[test]
    fn cursor_cell_is_rendered() {
        let theme = Theme::dark();
        let meta = PromptMeta::default();
        let mut state = PromptState::default();
        state.editor.set("abc");
        state.editor.move_cursor(Dir::Left);
        state.editor.move_cursor(Dir::Left);
        assert_eq!(state.editor.cursor, 1);
        let (buf, _area, layout) = draw(&state, &meta, 60, 20);
        let inner_x = 2u16;
        assert_eq!(layout.inner_width, 60 - 4);
        // paddingTop is row 0, so the text is on row 1.
        let cell = buf.cell((inner_x + 1, 1)).expect("cursor cell");
        assert_eq!(cell.bg, theme.text_base.color());
        // The cursor is at column 1; the cells around it keep the prompt bg.
        assert_eq!(
            buf.cell((inner_x, 1)).unwrap().bg,
            theme.prompt_bg().color()
        );
        assert_eq!(
            buf.cell((inner_x + 2, 1)).unwrap().bg,
            theme.prompt_bg().color()
        );
    }

    #[test]
    fn prompt_bg_inside_and_base_outside() {
        let theme = Theme::dark();
        let meta = PromptMeta::default();
        let state = PromptState::default();
        let (buf, _area, layout) = draw(&state, &meta, 60, 20);
        let interior = buf.cell((10, 1)).expect("interior cell");
        assert_eq!(interior.bg, theme.prompt_bg().color());
        // Footer is the last row of the layout and sits on the base background.
        let footer_y = layout.height - 1;
        assert_eq!(buf.cell((2, footer_y)).unwrap().bg, theme.bg_base.color());
        // Left border keeps the prompt bg as its cell background.
        let border = buf.cell((0, 1)).expect("border cell");
        assert_eq!(border.symbol(), "│");
        assert_eq!(border.bg, theme.prompt_bg().color());
        // The gap row and the corner row are the last two rows of the box.
        let corner_y = footer_y - 1;
        assert_eq!(buf.cell((0, corner_y)).unwrap().symbol(), "╹");
        assert_eq!(buf.cell((1, corner_y)).unwrap().symbol(), "▀");
        assert_eq!(buf.cell((1, corner_y)).unwrap().bg, theme.bg_base.color());
        assert_eq!(
            buf.cell((1, corner_y - 1)).unwrap().bg,
            theme.prompt_bg().color()
        );
        assert_eq!(buf.cell((0, corner_y - 1)).unwrap().symbol(), "│");
    }

    #[test]
    fn suggestions_render_above_the_box() {
        let theme = Theme::dark();
        let meta = PromptMeta::default();
        let mut state = PromptState::default();
        state.suggestions = vec![
            ("build".into(), "agent".into()),
            ("plan".into(), "agent".into()),
        ];
        state.selected_suggestion = Some(1);
        let (buf, _area, layout) = draw(&state, &meta, 60, 20);
        // 2 suggestion rows + paddingTop, text, gap, metadata, corner, footer.
        assert_eq!(layout.height, 2 + 6);
        assert_eq!(buf.cell((0, 0)).unwrap().bg, theme.bg_raised.color());
        assert_eq!(buf.cell((0, 1)).unwrap().bg, theme.bg_raised_high.color());
        // The box starts after the suggestions.
        assert_eq!(buf.cell((0, 2)).unwrap().symbol(), "│");
        assert!(row_text(&buf, Rect::new(0, 0, 60, 2), 0).contains("build"));
        assert!(row_text(&buf, Rect::new(0, 0, 60, 2), 0).contains("agent"));
    }

    #[test]
    fn footer_shows_interrupt_and_commands() {
        let theme = Theme::dark();
        let meta = PromptMeta::default();
        let mut state = PromptState::default();
        state.running = true;
        state.interrupt_armed_until = Some(Instant::now() + std::time::Duration::from_secs(5));
        let (buf, _area, layout) = draw(&state, &meta, 60, 20);
        let footer_y = layout.height - 1;
        let row = row_text(&buf, Rect::new(0, 0, 60, 20), footer_y);
        assert!(row.contains("esc again to interrupt"), "got {row:?}");
        assert!(row.contains("ctrl+p commands"), "got {row:?}");
        // The warning colour lands on the armed hint.
        let start = row.find("esc again").unwrap() as u16;
        assert_eq!(
            buf.cell((start, footer_y)).unwrap().fg,
            theme.warning.color()
        );
    }

    #[test]
    fn metadata_row_sits_above_the_closing_bar() {
        let theme = Theme::dark();
        let meta = full_meta();
        let state = PromptState::default();
        let (buf, _area, layout) = draw(&state, &meta, 60, 20);
        // Layout: paddingTop, text, gap, metadata, corner, footer.
        let meta_y = layout.height - 3;
        let row = row_text(&buf, Rect::new(0, 0, 60, 20), meta_y);
        assert!(
            row.contains("build · claude-sonnet-4 Anthropic · high"),
            "got {row:?}"
        );
        assert_eq!(
            buf.cell((2, meta_y)).unwrap().fg,
            theme.agent_color("build").color()
        );
        // The metadata row stays on the prompt background.
        assert_eq!(
            buf.cell((59, meta_y)).unwrap().bg,
            theme.prompt_bg().color()
        );
        // The closing row is the `╹▀▀▀` bar on the base background.
        let corner_y = layout.height - 2;
        assert_eq!(buf.cell((0, corner_y)).unwrap().symbol(), "╹");
        assert_eq!(buf.cell((0, corner_y)).unwrap().bg, theme.bg_base.color());
    }

    #[test]
    fn long_editor_scrolls_to_cursor() {
        let meta = PromptMeta::default();
        let mut state = PromptState::default();
        state.editor.set(
            (0..20)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        // A 13-row area is the layout height for 8 text rows (8 + 5), so the
        // cap is min(max(6, 39/3) = 13, 13 - 5 = 8) = 8 and the window scrolls
        // to keep the last line in view.
        let (buf, area, layout) = draw(&state, &meta, 60, 13);
        assert_eq!(layout.text_rows, 8);
        let rows: Vec<String> = (0..13).map(|y| row_text(&buf, area, y)).collect();
        assert!(rows.iter().any(|r| r.contains("line 19")), "rows: {rows:?}");
        assert!(!rows.iter().any(|r| r.contains("line 0")), "rows: {rows:?}");
        // The cursor (end of line 19) is visible on the last text row.
        let cursor_y = 1 + 7;
        let x = (2..58)
            .find(|&x| buf.cell((x, cursor_y)).unwrap().bg == Theme::dark().text_base.color())
            .expect("cursor cell");
        assert!(x > 2);
    }
}
