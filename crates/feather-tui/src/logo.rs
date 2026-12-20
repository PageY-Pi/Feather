//! Feather block-art logo rendered with half-block chars + tinted shadow.
//!
//! The wordmark reads "feather": the muted left half is "fea" (+ the ascender
//! stem of the "t") and the bold right half is "ther". Built with the same
//! glyph alphabet as the original opencode logo: `_` is a space with the
//! shadow background, `^` is `▀` in the fg over the shadow, `~` is `▀` in the
//! shadow, `,` is `▄` in the shadow.

use crate::theme::{Rgba, Theme};
use crate::ui::{self, Span};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

pub const LOGO_LEFT: [&str; 4] = [
    "                 ",
    "█▀▀█ █▀▀ █▀▀█ ▀█▀",
    "█__█ █▀▀ █^^█  █ ",
    "▀▀▀▀ █▄▄ █▄▄▀  ▀ ",
];
pub const LOGO_RIGHT: [&str; 4] = [
    "        ▄          ",
    "█▀▀█ █▀▀▀ █▀▀█ █▀▀█",
    "█^^█ █___ █__█ █▀▀█",
    "▀~~▀ ▀▀▀▀ ▀▀▀▀ ▀  ▀",
];
// Compact "F" mark for narrow terminals: GO_RIGHT[0] is a blank lead row that
// `draw_logo` skips (index 0 stays blank for `logo_columns` in app.rs).
/// Left half of the compact "F" mark, kept for the width-parity test below.
#[cfg(test)]
pub const GO_LEFT: [&str; 4] = ["    ", "█▀▀▀", "█_^█", "▀▀▀▀"];
pub const GO_RIGHT: [&str; 4] = ["    ", "█▀▀█", "█▀▀ ", "█   "];

/// Convert one logo line into styled spans (fg = text color, bg = shadow).
pub fn render_logo_spans(line: &str, fg: Rgba, bold: bool, theme: &Theme) -> Vec<Span> {
    let shadow = theme.bg_base.tint(fg, 0.25);
    let mut spans: Vec<Span> = Vec::new();
    for ch in line.chars() {
        let span = match ch {
            '_' => Span::new(" ").with_bg(shadow),
            '^' => Span::new("▀").with_fg(fg).with_bg(shadow),
            '~' => Span::new("▀").with_fg(shadow),
            ',' => Span::new("▄").with_fg(shadow),
            c => Span::new(c.to_string()).with_fg(fg),
        };
        let span = if bold { span.bold() } else { span };
        spans.push(span);
    }
    spans
}

/// Which logo variant is selected at a terminal size (opencode `Logo`).
pub fn variant(width: u16, height: u16) -> LogoKind {
    if height < 12 {
        LogoKind::None
    } else if width < 22 {
        LogoKind::Go
    } else if width < 44 {
        LogoKind::Stacked
    } else {
        LogoKind::Full
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogoKind {
    None,
    Go,
    Stacked,
    Full,
}

pub fn logo_height(kind: LogoKind) -> u16 {
    match kind {
        LogoKind::None => 0,
        LogoKind::Go => 3,
        LogoKind::Stacked => 7,
        LogoKind::Full => 4,
    }
}

/// Paint the logo anchored at `(x, y)`; returns the number of rows used.
pub fn draw_logo(buf: &mut Buffer, area: Rect, x: i32, y: i32, theme: &Theme) -> i32 {
    let kind = variant(area.width, area.height);
    let mut row = 0i32;
    let put_line = |buf: &mut Buffer, line: &str, fg: Rgba, bold: bool, row: i32| {
        let spans = render_logo_spans(line, fg, bold, theme);
        ui::draw_line(
            buf,
            area,
            x,
            y + row,
            &spans,
            theme.text_base,
            theme.bg_base,
        );
    };
    match kind {
        LogoKind::None => {}
        LogoKind::Go => {
            for i in 0..3 {
                put_line(buf, GO_RIGHT[i + 1], theme.text_base, true, row);
                row += 1;
            }
        }
        LogoKind::Stacked => {
            for line in LOGO_LEFT.iter().skip(1) {
                put_line(buf, line, theme.text_muted, false, row);
                row += 1;
            }
            for line in LOGO_RIGHT.iter() {
                put_line(buf, line, theme.text_base, true, row);
                row += 1;
            }
        }
        LogoKind::Full => {
            for i in 0..4 {
                put_line(buf, LOGO_LEFT[i], theme.text_muted, false, row);
                let gap = 1;
                let spans = render_logo_spans(LOGO_RIGHT[i], theme.text_base, true, theme);
                ui::draw_line(
                    buf,
                    area,
                    x + LOGO_LEFT[i].chars().count() as i32 + gap,
                    y + row,
                    &spans,
                    theme.text_base,
                    theme.bg_base,
                );
                row += 1;
            }
        }
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_variants_by_size() {
        assert_eq!(variant(80, 24), LogoKind::Full);
        assert_eq!(variant(30, 24), LogoKind::Stacked);
        assert_eq!(variant(20, 24), LogoKind::Go);
        assert_eq!(variant(80, 10), LogoKind::None);
    }

    #[test]
    fn shadow_is_lightened_quarter_tint() {
        let theme = Theme::dark();
        let shadow = theme.bg_base.tint(theme.text_base, 0.25);
        // 0x08 + (0xff - 0x08) * 0.25 ≈ 0x46
        assert_eq!(shadow, Rgba::rgb(70, 70, 70));
    }

    fn assert_rect(rows: &[&str], w: usize, label: &str) {
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(
                crate::format::width(r),
                w,
                "{label} row {i} width: {r:?} (all rows in a const must match)"
            );
        }
    }

    #[test]
    fn wordmark_is_feather_not_opencode() {
        let expected_left = [
            "                 ",
            "█▀▀█ █▀▀ █▀▀█ ▀█▀",
            "█__█ █▀▀ █^^█  █ ",
            "▀▀▀▀ █▄▄ █▄▄▀  ▀ ",
        ];
        let expected_right = [
            "        ▄          ",
            "█▀▀█ █▀▀▀ █▀▀█ █▀▀█",
            "█^^█ █___ █__█ █▀▀█",
            "▀~~▀ ▀▀▀▀ ▀▀▀▀ ▀  ▀",
        ];
        assert_eq!(LOGO_LEFT, expected_left);
        assert_eq!(LOGO_RIGHT, expected_right);
        let all: Vec<&str> = LOGO_LEFT.iter().chain(LOGO_RIGHT.iter()).copied().collect();
        // Neither the old "open" x-height row nor the old "code" row survives.
        assert!(!all.contains(&"█▀▀█ █▀▀█ █▀▀█ █▀▀▄"));
        // The right half, read alone, is "ther": t (ascender), h (ascender), e, r.
        assert!(expected_right[0].contains('▄'), "t ascender");
        assert!(expected_right[1].starts_with("█▀▀█ █▀▀▀"), "t + h stems");
    }

    #[test]
    fn logo_rows_are_equal_width_and_fit_prompt_column() {
        for (name, rows) in [
            ("LOGO_LEFT", &LOGO_LEFT),
            ("LOGO_RIGHT", &LOGO_RIGHT),
            ("GO_LEFT", &GO_LEFT),
            ("GO_RIGHT", &GO_RIGHT),
        ] {
            let w = crate::format::width(rows[0]);
            assert_rect(&rows[..], w, name);
        }
        let left = crate::format::width(LOGO_LEFT[0]);
        let right = crate::format::width(LOGO_RIGHT[0]);
        let full = left + 1 + right;
        assert!(full <= 44, "full logo width {full} exceeds 44");
        assert!(right <= 30, "stacked row width {right} exceeds 30");
        // Ascender row 0 holds one glyph on the right half.
        assert_eq!(crate::format::width(LOGO_RIGHT[0].trim()), 1);
        assert_eq!(crate::format::width(LOGO_LEFT[0].trim()), 0);
    }

    #[test]
    fn go_mark_is_compact_f_stencil() {
        // GO_RIGHT[0] stays blank: draw_logo skips it and app.rs's logo_columns
        // measures `.iter().skip(1)`.
        assert_eq!(GO_RIGHT[0].trim(), "");
        assert_eq!(GO_RIGHT[1..], ["█▀▀█", "█▀▀ ", "█   "]);
        assert_eq!(GO_LEFT.len(), 4);
        assert_eq!(logo_height(LogoKind::Go), 3);
        assert_eq!(logo_height(LogoKind::Stacked), 7);
        assert_eq!(logo_height(LogoKind::Full), 4);
    }
}
