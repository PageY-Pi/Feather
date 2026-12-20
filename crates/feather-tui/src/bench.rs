//! Render / timing benchmark for the feather-tui transcript.
//!
//! Self-contained: builds deterministic synthetic [`ChatRow`]s resembling a
//! long opencode-style agent session, then times `transcript::build_transcript`
//! and `transcript::draw_transcript` into a 140x40 ratatui buffer.
//!
//! Entry points:
//! - [`run`] — full rebuild + N draws of a 600-row session.
//! - [`streaming`] — 300-row session with one assistant row growing by 8 chars
//!   per frame (simulates streamed deltas).
//!
//! No external crates (no `rand`); a tiny LCG keeps every run reproducible.

use std::fmt::Write as _;
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::theme::Theme;
use crate::transcript::{self, Verbosity, ViewOptions};
use crate::types::{ChatRow, RowKind};

const BENCH_WIDTH: u16 = 140;
const BENCH_HEIGHT: u16 = 40;
const BENCH_MODEL: &str = "opencode-go/deepseek-v4.1-flash";
const BENCH_TOOLS: [&str; 6] = ["bash", "read", "replace", "grep", "write", "webfetch"];

/// Results of one benchmark run. All timings are milliseconds.
#[derive(Clone, Debug)]
pub struct BenchReport {
    /// Time to build the transcript once from the synthetic rows.
    pub transcript_build_ms: f64,
    /// Average time per draw frame (`draw_transcript` into the buffer).
    pub draw_ms: f64,
    /// Number of draw frames timed.
    pub frames: usize,
    /// Number of synthetic [`ChatRow`]s in the session.
    pub rows: usize,
    /// Number of visual lines in the built transcript.
    pub lines: usize,
}

// NOTE: no `Display` impl on purpose — `BenchReport::to_string` is the
// required inherent API and would otherwise shadow/ambiguate `ToString`.

impl BenchReport {
    /// Human-readable summary table lines (no trailing newline).
    pub fn to_string(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "feather-tui transcript benchmark");
        let _ = writeln!(
            out,
            "  surface   {:>8} rows  {:>8} lines",
            self.rows, self.lines
        );
        let _ = writeln!(out, "  build     {:>8.3} ms", self.transcript_build_ms);
        let _ = writeln!(
            out,
            "  draw      {:>8.3} ms/frame  ({} frames)",
            self.draw_ms, self.frames
        );
        // `to_string` should not end with a trailing newline.
        while out.ends_with('\n') {
            out.pop();
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Deterministic LCG (no rand crate)
// ---------------------------------------------------------------------------

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Lcg(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    /// Uniform-ish value in `[lo, hi]`.
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        if hi <= lo {
            return lo;
        }
        lo + (self.next_u32() as usize) % (hi - lo + 1)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range(0, items.len() - 1)]
    }
}

// ---------------------------------------------------------------------------
// Synthetic row generation
// ---------------------------------------------------------------------------

const PROMPT_WORDS: [&str; 24] = [
    "refactor",
    "the",
    "transcript",
    "renderer",
    "to",
    "cache",
    "wrapped",
    "lines",
    "and",
    "avoid",
    "allocating",
    "on",
    "every",
    "frame",
    "when",
    "streaming",
    "deltas",
    "arrive",
    "please",
    "inspect",
    "crates",
    "feather",
    "tui",
    "layout",
];

const THINKING_SENTENCES: [&str; 8] = [
    "The user wants the transcript to stay responsive while output streams in.",
    "I should check how build_transcript walks the row list and wraps each block.",
    "Tool cards collapse their output to the tail so the gutter stays bounded.",
    "Grouping exploration tools keeps read and grep runs from flooding the view.",
    "Thinking paragraphs are shown only when thinking_visible is enabled.",
    "The assistant footer folds model, duration and token counts into one line.",
    "Incremental updates should reuse the prefix instead of rebuilding everything.",
    "I need to verify grouping flags survive a rebuild with unchanged rows.",
];

const TEXT_SENTENCES: [&str; 10] = [
    "The transcript is a flat list of styled visual rows built from projected chat rows.",
    "Each assistant turn emits thinking, body text, tool cards and a footer.",
    "Wrapping is width-aware so long paths and commands never overflow the pane.",
    "Tool output is collapsed to its tail; expanded rows reveal more of the gutter.",
    "A streaming assistant row grows one delta at a time, appending to its last line.",
    "Grouping turns consecutive read/grep/webfetch calls into one summary line.",
    "Footers fold model, duration and output tokens into a single muted line.",
    "User prompts render inside a raised card with a border and padded body.",
    "Notices and errors use distinct glyphs so they stand out in a long session.",
    "A cached transcript can reuse the unchanged prefix and only rebuild the tail.",
];

/// Build a paragraph-ish string of `chars` characters from `words`.
fn para(lcg: &mut Lcg, words: &[&str], min_chars: usize, max_chars: usize) -> String {
    let target = lcg.range(min_chars, max_chars);
    let mut out = String::new();
    while out.len() < target {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(lcg.pick(words));
    }
    // Trim to roughly `target` on a char boundary, then make it a sentence.
    if out.len() > target {
        let mut end = target;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        if let Some(space) = out[..end].rfind(' ') {
            out.truncate(space);
        } else {
            out.truncate(end);
        }
    }
    out.push('.');
    out
}

fn thinking_text(lcg: &mut Lcg) -> String {
    let count = lcg.range(1, 3);
    let mut out = String::new();
    for i in 0..count {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(lcg.pick(&THINKING_SENTENCES));
    }
    out
}

fn text_body(lcg: &mut Lcg) -> String {
    let count = lcg.range(1, 4);
    let mut out = String::new();
    for i in 0..count {
        if i > 0 {
            out.push_str("\n\n");
        }
        let target = lcg.range(70, 260);
        let mut para_text = String::new();
        while para_text.len() < target {
            if !para_text.is_empty() {
                para_text.push(' ');
            }
            para_text.push_str(lcg.pick(&TEXT_SENTENCES));
        }
        out.push_str(&para_text);
    }
    out
}

/// 20-80 lines of fake tool output, tailored loosely to the tool name.
fn tool_output(lcg: &mut Lcg, tool: &str) -> String {
    let lines = lcg.range(20, 80);
    let mut out = String::new();
    for i in 0..lines {
        let _ = writeln!(out, "{}", fake_output_line(lcg, tool, i));
    }
    out
}

fn fake_output_line(lcg: &mut Lcg, tool: &str, i: usize) -> String {
    match tool {
        "bash" => format!(
            "{:>4}│ {}",
            i + 1,
            lcg.pick(&[
                "Compiling feather-tui v1.4.0",
                "warning: unused variable `ctx`",
                "Finished `dev` profile in 0.91s",
                "running 12 tests",
                "test transcript::tests::build ... ok",
                "test result: ok. 12 passed; 0 failed",
            ])
        ),
        "read" => format!(
            "{:>4}│ {}",
            i + 1,
            lcg.pick(&[
                "pub fn build_transcript(rows: &[ChatRow], opts: &ViewOptions) -> Transcript {",
                "    let theme = detect_theme();",
                "    let mut out: Vec<RowLine> = Vec::new();",
                "    while index < rows.len() {",
                "        let row = &rows[index];",
                "    }",
            ])
        ),
        "replace" | "write" => format!(
            "{:>4}│ {}",
            i + 1,
            lcg.pick(&[
                "+    pub fn incremental(&mut self, delta: &str) {",
                "-    let at = Instant::now();",
                "+    let mut cache = TranscriptCache::new();",
                "  context   ui_key: u64,",
                "+    self.rows.push(RowLine { spans, ui_key, .. });",
            ])
        ),
        "grep" => format!(
            "crates/feather-tui/src/transcript.rs:{}: {}",
            i * 37 + 11,
            lcg.pick(&[
                "pub fn build_transcript(",
                "pub fn draw_transcript(",
                "fn is_exploration_tool(",
                "fn render_tool(",
                "fn row_expanded(",
            ])
        ),
        _ => format!(
            "{:>4}│ {}",
            i + 1,
            lcg.pick(&[
                "<!doctype html>",
                "<meta name=\"viewport\" content=\"width=device-width\">",
                "<title>ratatui — Buffer::empty</title>",
                "<script>window.__NEXT_DATA__ = {}</script>",
                "</html>",
            ])
        ),
    }
}

fn tool_fields(lcg: &mut Lcg, tool: &str) -> (String, String, String, Option<String>) {
    // (tool_args, tool_detail, tool_input-ish detail, tool_output)
    match tool {
        "bash" => {
            let command = lcg.pick(&[
                "cargo test -p feather-tui --offline",
                "git status --short",
                "rg --files crates/feather-tui/src | wc -l",
                "cargo check -p feather-tui 2>&1 | tail -5",
            ]);
            let intent = lcg.pick(&[
                "Run tui tests",
                "Show working tree",
                "Count tui sources",
                "Type-check tui crate",
            ]);
            (
                intent.to_string(),
                command.to_string(),
                String::new(),
                Some(tool_output(lcg, tool)),
            )
        }
        "read" => {
            let path = lcg.pick(&[
                "crates/feather-tui/src/transcript.rs",
                "crates/feather-tui/src/ui.rs",
                "crates/feather-tui/src/theme.rs",
                "crates/feather-tui/src/types.rs",
            ]);
            let offset = lcg.range(1, 1500);
            (
                path.to_string(),
                format!("{path} {offset}-{}", offset + 80),
                String::new(),
                Some(tool_output(lcg, tool)),
            )
        }
        "replace" => {
            let path = lcg.pick(&[
                "crates/feather-tui/src/transcript.rs",
                "crates/feather-tui/src/ui.rs",
            ]);
            (
                path.to_string(),
                format!("{path} (1 hunk, +12 -4)"),
                String::new(),
                Some(tool_output(lcg, tool)),
            )
        }
        "grep" => {
            let pattern = lcg.pick(&[
                "build_transcript",
                "draw_transcript",
                "ViewOptions",
                "RowLine",
            ]);
            (
                pattern.to_string(),
                format!("pattern: {pattern} · glob: *.rs"),
                String::new(),
                Some(tool_output(lcg, tool)),
            )
        }
        "write" => {
            let path = lcg.pick(&[
                "crates/feather-tui/src/bench.rs",
                "crates/feather-tui/src/cache.rs",
            ]);
            (
                path.to_string(),
                format!("{path} (new file, {} lines)", lcg.range(40, 400)),
                String::new(),
                Some(tool_output(lcg, tool)),
            )
        }
        _ => {
            // webfetch
            let url = lcg.pick(&[
                "https://docs.rs/ratatui/0.29.0/ratatui/buffer/struct.Buffer.html",
                "https://doc.rust-lang.org/std/time/struct.Instant.html",
                "https://github.com/ratatui/ratatui/releases",
            ]);
            (
                url.to_string(),
                format!("url: {url}"),
                String::new(),
                Some(tool_output(lcg, tool)),
            )
        }
    }
}

fn make_user(lcg: &mut Lcg) -> ChatRow {
    let text = para(lcg, &PROMPT_WORDS, 60, 200);
    let mut row = ChatRow::new(RowKind::User, text);
    row.timestamp_ms = Some(1_700_000_000_000 + lcg.next_u32() as u64);
    row
}

fn make_assistant(lcg: &mut Lcg) -> ChatRow {
    let text = text_body(lcg);
    let thinking = thinking_text(lcg);
    let mut row = ChatRow::new(RowKind::Assistant, text);
    row.model = Some(BENCH_MODEL.to_string());
    row.thinking = thinking;
    row.streaming = false;
    row.timestamp_ms = Some(1_700_000_000_000 + lcg.next_u32() as u64);
    row.output_tokens = Some(lcg.range(80, 1200) as u64);
    row.elapsed = Some(lcg.range(350, 9000) as f64 / 1000.0);
    row
}

fn make_tool(lcg: &mut Lcg) -> ChatRow {
    let tool = *lcg.pick(&BENCH_TOOLS);
    let (args, detail, _input, output) = tool_fields(lcg, tool);
    let mut row = ChatRow::new(RowKind::Tool, "");
    row.tool_name = tool.to_string();
    row.tool_args = args;
    row.tool_detail = detail;
    row.tool_output = output;
    row.tool_error = lcg.range(0, 15) == 0;
    row.streaming = false;
    row.tool_id = Some(format!("call_{:08x}", lcg.next_u32()));
    row
}

fn make_notice(lcg: &mut Lcg) -> ChatRow {
    let text = lcg.pick(&[
        "Instructions from AGENTS.md loaded (3 files).",
        "Loaded 2 skills for the session.",
        "Context compacted: 14 earlier turns summarized.",
        "Session resumed from disk.",
    ]);
    let mut row = ChatRow::new(RowKind::Notice, *text);
    row.timestamp_ms = Some(1_700_000_000_000 + lcg.next_u32() as u64);
    row
}

fn make_error(lcg: &mut Lcg) -> ChatRow {
    let text = lcg.pick(&[
        "request timed out after 180s",
        "tool call rejected: path escapes workspace",
        "upstream returned 502 Bad Gateway",
    ]);
    let mut row = ChatRow::new(RowKind::Error, *text);
    row.timestamp_ms = Some(1_700_000_000_000 + lcg.next_u32() as u64);
    row
}

/// Generate `count` synthetic rows mixing user/assistant/tool/notice/error.
fn synth_rows(seed: u64, count: usize) -> Vec<ChatRow> {
    let mut lcg = Lcg::new(seed);
    let mut rows: Vec<ChatRow> = Vec::with_capacity(count);
    // Open with a user prompt, then alternate turns of assistant + tool calls.
    while rows.len() < count {
        rows.push(make_user(&mut lcg));
        if rows.len() >= count {
            break;
        }
        rows.push(make_assistant(&mut lcg));
        // A few tool calls per assistant turn.
        let tool_count = lcg.range(1, 4);
        for _ in 0..tool_count {
            if rows.len() >= count {
                break;
            }
            rows.push(make_tool(&mut lcg));
        }
        // Occasional notice/error.
        let roll = lcg.range(0, 100);
        if roll < 8 && rows.len() < count {
            rows.push(make_notice(&mut lcg));
        } else if roll < 12 && rows.len() < count {
            rows.push(make_error(&mut lcg));
        }
    }
    rows.truncate(count);
    rows
}

fn view_options() -> ViewOptions {
    ViewOptions {
        thinking_visible: true,
        group_exploration: true,
        verbosity: Verbosity::Low,
        show_timestamps: false,
        animations: true,
        width: BENCH_WIDTH as usize,
    }
}

fn bench_area() -> Rect {
    Rect::new(0, 0, BENCH_WIDTH, BENCH_HEIGHT)
}

fn no_expand(_: u64) -> Option<bool> {
    None
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Build synthetic ChatRows resembling a long agent session and time
/// `transcript::build_transcript` plus `transcript::draw_transcript` into a
/// 140x40 ratatui Buffer.
///
/// The transcript is built once; `frames` draws are then timed and their
/// average reported in `draw_ms`. `frames` is clamped to at least 1 so the
/// average is always defined.
pub fn run(frames: usize) -> BenchReport {
    let frames = frames.max(1);
    let rows = synth_rows(0xFEA7_0001, 600);
    let opts = view_options();
    let theme = Theme::dark();
    let expanded = no_expand;

    let build_start = Instant::now();
    let transcript = transcript::build_transcript(&rows, &opts, &expanded);
    let transcript_build_ms = build_start.elapsed().as_secs_f64() * 1000.0;

    let area = bench_area();
    let mut buf = Buffer::empty(area);
    let line_count = transcript.rows.len();

    // Warm one draw so the buffer is fully materialized before timing.
    let _ = transcript::draw_transcript(&mut buf, area, &transcript, 0, &theme);

    let draw_start = Instant::now();
    for _ in 0..frames {
        buf.reset();
        let _ = transcript::draw_transcript(&mut buf, area, &transcript, 0, &theme);
    }
    let draw_total = draw_start.elapsed().as_secs_f64() * 1000.0;

    BenchReport {
        transcript_build_ms,
        draw_ms: draw_total / frames as f64,
        frames,
        rows: rows.len(),
        lines: line_count,
    }
}

/// Measure incremental-update cost while an assistant row streams.
///
/// Starts from a 300-row session (whose last row is an assistant message) and
/// runs `frame_count` frames where each frame appends 8 characters to that
/// last assistant row's text, then rebuilds the transcript and draws it.
///
/// Returns `(full_ms_per_frame, incremental_ms_per_frame)`.
///
/// NOTE: until a `TranscriptCache` is wired into `build_transcript`, the
/// second value is measured the same way as the first (a full rebuild + draw
/// per frame); it exists so the baseline and the cached path share a
/// signature. The parent will later swap the incremental column for the cache.
pub fn streaming(frame_count: usize) -> (f64, f64) {
    let frame_count = frame_count.max(1);
    let opts = view_options();
    let theme = Theme::dark();

    let mut rows = synth_rows(0xFEA7_0002, 300);
    // Ensure the last row is an assistant message that can stream.
    if rows.last().map(|r| r.kind) != Some(RowKind::Assistant) {
        let mut tail = make_assistant(&mut Lcg::new(0xFEA7_0003));
        tail.streaming = true;
        rows.push(tail);
    } else if let Some(last) = rows.last_mut() {
        last.streaming = true;
    }

    let delta_chunk = "streamed"; // 8 characters
    let area = bench_area();

    // Fresh buffer + fresh transcript per phase so the two phases are
    // measured under identical conditions.
    let full_ms_per_frame =
        stream_phase_full(&mut rows, delta_chunk, frame_count, &opts, &theme, &area);
    // Cached phase: the same streaming workload through `TranscriptCache`.
    let incremental_ms_per_frame =
        stream_phase_cached(&mut rows, delta_chunk, frame_count, &opts, &theme, &area);

    (full_ms_per_frame, incremental_ms_per_frame)
}

/// Run `frame_count` streaming frames with a full transcript rebuild each
/// frame and return average ms per frame (the pre-cache baseline).
fn stream_phase_full(
    rows: &mut Vec<ChatRow>,
    delta: &str,
    frame_count: usize,
    opts: &ViewOptions,
    theme: &Theme,
    area: &Rect,
) -> f64 {
    let expanded = no_expand;
    let mut buf = Buffer::empty(*area);
    let started = Instant::now();
    for _ in 0..frame_count {
        if let Some(last) = rows.last_mut() {
            last.text.push_str(delta);
        }
        let transcript = transcript::build_transcript(rows, opts, &expanded);
        buf.reset();
        let _ = transcript::draw_transcript(&mut buf, *area, &transcript, 0, theme);
    }
    started.elapsed().as_secs_f64() * 1000.0 / frame_count as f64
}

/// Same streaming workload as `stream_phase_full` but through the incremental
/// `TranscriptCache` (only the changed tail is re-laid out each frame).
fn stream_phase_cached(
    rows: &mut Vec<ChatRow>,
    delta: &str,
    frame_count: usize,
    opts: &ViewOptions,
    theme: &Theme,
    area: &Rect,
) -> f64 {
    let expanded = no_expand;
    let mut buf = Buffer::empty(*area);
    let mut cache = transcript::TranscriptCache::new();
    let started = Instant::now();
    for _ in 0..frame_count {
        if let Some(last) = rows.last_mut() {
            last.text.push_str(delta);
        }
        let transcript = cache.update(rows, opts, &expanded);
        buf.reset();
        let _ = transcript::draw_transcript(&mut buf, *area, transcript, 0, theme);
    }
    started.elapsed().as_secs_f64() * 1000.0 / frame_count as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke_run_completes_with_lines() {
        let report = run(3);
        assert_eq!(report.rows, 600, "main benchmark builds 600 rows");
        assert_eq!(report.frames, 3);
        assert!(report.lines > 0, "transcript should produce visual lines");
        assert!(report.transcript_build_ms.is_finite());
        assert!(report.draw_ms.is_finite());
        let table = report.to_string();
        assert!(table.contains("feather-tui transcript benchmark"));
        assert!(table.contains("draw"));
    }

    #[test]
    fn streaming_smoke_is_finite() {
        let (full, inc) = streaming(4);
        assert!(full.is_finite() && full >= 0.0);
        assert!(inc.is_finite() && inc >= 0.0);
    }
}
