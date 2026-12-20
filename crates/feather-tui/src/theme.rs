//! Opencode v2 dark theme palette, resolved from the v2 `opencode` asset.
//!
//! Values ported from `packages/theme/src/tui/color.ts` + the v2 asset
//! (`packages/tui/src/theme/assets/v2/opencode.json`): `tint` linear blend,
//! `increase/decrease` clamped hue steps, `surface("dialog")`.

use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn hex(v: u32) -> Self {
        Self {
            r: ((v >> 16) & 0xff) as u8,
            g: ((v >> 8) & 0xff) as u8,
            b: (v & 0xff) as u8,
        }
    }

    pub fn color(self) -> Color {
        Color::Rgb(self.r, self.g, self.b)
    }

    /// Linear RGB blend: `base + (overlay - base) * alpha` (opencode `tint`).
    pub fn tint(self, overlay: Rgba, alpha: f32) -> Rgba {
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * alpha).round() as u8;
        Rgba::rgb(
            mix(self.r, overlay.r),
            mix(self.g, overlay.g),
            mix(self.b, overlay.b),
        )
    }

    /// Opencode `theme.decrease(color)`: one step darker on the hue ramp.
    pub fn decrease(self) -> Rgba {
        if let Some((base, step)) = self.hue_step() {
            return Self::shift_step(base, step, -1).unwrap_or(self);
        }
        self.tint(Rgba::rgb(0, 0, 0), 0.18)
    }

    fn hue_step(self) -> Option<(Hue, u16)> {
        for (base, ramp) in ALL_HUES {
            for (i, c) in ramp.iter().enumerate() {
                if *c == self {
                    return Some((base, (i as u16 + 1) * 100));
                }
            }
        }
        None
    }

    fn shift_step(base: Hue, step: u16, delta: i16) -> Option<Rgba> {
        let idx = (step / 100) as i16 - 1 + delta;
        if !(0..9).contains(&idx) {
            return None;
        }
        Some(hue_ramp(base)[idx as usize])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Gray,
    Blue,
    Orange,
    Purple,
    Red,
    Green,
}

/// Dark-mode hue ramps from the v2 asset (`dark.hue`).
pub const GRAY: [Rgba; 9] = [
    Rgba::hex(0xffffff),
    Rgba::hex(0xb0b0b0),
    Rgba::hex(0x808080),
    Rgba::hex(0x444444),
    Rgba::hex(0x303030),
    Rgba::hex(0x202020),
    Rgba::hex(0x141414),
    Rgba::hex(0x101010),
    Rgba::hex(0x080808),
];
pub const BLUE: [Rgba; 9] = [
    Rgba::hex(0xf1f4ff),
    Rgba::hex(0x93a2b7),
    Rgba::hex(0x6d7a8d),
    Rgba::hex(0x7699fe),
    Rgba::hex(0x426097),
    Rgba::hex(0x23344b),
    Rgba::hex(0x162333),
    Rgba::hex(0x0d1621),
    Rgba::hex(0x050a12),
];
pub const ORANGE: [Rgba; 9] = [
    Rgba::hex(0xf6f0eb),
    Rgba::hex(0xb09c8d),
    Rgba::hex(0x807770),
    Rgba::hex(0xecb081),
    Rgba::hex(0x896b50),
    Rgba::hex(0x42372c),
    Rgba::hex(0x2c241d),
    Rgba::hex(0x1b1612),
    Rgba::hex(0x0d0907),
];
pub const PURPLE: [Rgba; 9] = [
    Rgba::hex(0xf7f2ff),
    Rgba::hex(0xaf9eba),
    Rgba::hex(0x7d7492),
    Rgba::hex(0xa383e2),
    Rgba::hex(0x685588),
    Rgba::hex(0x3b3347),
    Rgba::hex(0x241e2c),
    Rgba::hex(0x130f18),
    Rgba::hex(0x0c080e),
];
pub const RED: [Rgba; 9] = [
    Rgba::hex(0xfff2f2),
    Rgba::hex(0xb09492),
    Rgba::hex(0x90706f),
    Rgba::hex(0xef6c6c),
    Rgba::hex(0x90494a),
    Rgba::hex(0x4a2e2e),
    Rgba::hex(0x2e1f1f),
    Rgba::hex(0x1a1313),
    Rgba::hex(0x0d0909),
];
pub const GREEN: [Rgba; 9] = [
    Rgba::hex(0xf1f1f1),
    Rgba::hex(0xc5cfc5),
    Rgba::hex(0x8f9c8f),
    Rgba::hex(0x9ee77a),
    Rgba::hex(0x499049),
    Rgba::hex(0x2c422c),
    Rgba::hex(0x1f2e1f),
    Rgba::hex(0x131a13),
    Rgba::hex(0x090d09),
];

const ALL_HUES: [(Hue, &[Rgba; 9]); 6] = [
    (Hue::Gray, &GRAY),
    (Hue::Blue, &BLUE),
    (Hue::Orange, &ORANGE),
    (Hue::Purple, &PURPLE),
    (Hue::Red, &RED),
    (Hue::Green, &GREEN),
];

fn hue_ramp(hue: Hue) -> &'static [Rgba; 9] {
    match hue {
        Hue::Gray => &GRAY,
        Hue::Blue => &BLUE,
        Hue::Orange => &ORANGE,
        Hue::Purple => &PURPLE,
        Hue::Red => &RED,
        Hue::Green => &GREEN,
    }
}

/// 1-based hue step lookup: `step(GRAY, 100) == white`.
#[cfg(test)]
pub fn step(ramp: &[Rgba; 9], step: u16) -> Rgba {
    let idx = ((step / 100).saturating_sub(1) as usize).min(8);
    ramp[idx]
}

pub const GRAY_100: Rgba = Rgba::hex(0xffffff);
pub const GRAY_200: Rgba = Rgba::hex(0xb0b0b0);
pub const GRAY_300: Rgba = Rgba::hex(0x808080);
pub const GRAY_500: Rgba = Rgba::hex(0x303030);
pub const GRAY_600: Rgba = Rgba::hex(0x202020);
pub const GRAY_700: Rgba = Rgba::hex(0x141414);
#[cfg(test)]
pub const GRAY_800: Rgba = Rgba::hex(0x101010);
pub const GRAY_900: Rgba = Rgba::hex(0x080808);

pub const BLUE_200: Rgba = Rgba::hex(0x93a2b7);
pub const BLUE_400: Rgba = Rgba::hex(0x7699fe);
pub const BLUE_600: Rgba = Rgba::hex(0x23344b);

pub const PURPLE_400: Rgba = Rgba::hex(0xa383e2);
pub const GREEN_400: Rgba = Rgba::hex(0x9ee77a);
pub const ORANGE_400: Rgba = Rgba::hex(0xecb081);
pub const RED_400: Rgba = Rgba::hex(0xef6c6c);
pub const YELLOW_400: Rgba = Rgba::hex(0xf5a742);

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub text_base: Rgba,
    pub text_muted: Rgba,
    pub text_faint: Rgba,
    /// `text.action.primary.focused` — dialog selected row text.
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub text_action_primary_focused: Rgba,
    /// `text.action.secondary.focused` — dialog selected row secondary text.
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub text_action_secondary_focused: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub text_formfield_selected: Rgba,
    pub error: Rgba,
    pub warning: Rgba,
    pub success: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub info: Rgba,
    pub bg_base: Rgba,
    pub bg_raised: Rgba,
    pub bg_raised_high: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_raised_max: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_action_primary_focused: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_action_primary_hovered: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_action_destructive_base: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_action_destructive_focused: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_hovered: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_selected: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub bg_prompt: Rgba,
    pub border: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub scrollbar: Rgba,
    pub accent: Rgba,
    pub diff_added: Rgba,
    pub diff_removed: Rgba,
    pub diff_context: Rgba,
    pub diff_bg_added: Rgba,
    pub diff_bg_removed: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub diff_bg_context: Rgba,
    #[allow(dead_code)] // Palette parity with the opencode v2 theme tokens.
    pub diff_line_number: Rgba,
    pub categorical: [Rgba; 5],
    /// Dialog surface: `@dialog.background.base` = raised.base (dark).
    pub dialog_bg: Rgba,
    /// Dialog footer surface text: `@dialog.@footer.text.muted` = neutral 200.
    pub dialog_footer_muted: Rgba,
}

impl Theme {
    pub const fn dark() -> Self {
        Theme {
            text_base: GRAY_100,
            text_muted: GRAY_300,
            text_faint: GRAY_300,
            text_action_primary_focused: GRAY_100,
            text_action_secondary_focused: BLUE_200,
            text_formfield_selected: BLUE_400,
            error: RED_400,
            warning: YELLOW_400,
            success: GREEN_400,
            info: BLUE_400,
            bg_base: GRAY_900,
            bg_raised: GRAY_700,
            bg_raised_high: GRAY_600,
            bg_raised_max: GRAY_500,
            bg_action_primary_focused: BLUE_600,
            bg_action_primary_hovered: GRAY_700,
            bg_action_destructive_base: RED_400,
            bg_action_destructive_focused: Rgba::hex(0x90494a),
            bg_hovered: GRAY_500,
            bg_selected: BLUE_600,
            bg_prompt: GRAY_600,
            border: Rgba::hex(0x484848),
            scrollbar: Rgba::hex(0x606060),
            accent: BLUE_400,
            diff_added: Rgba::hex(0x4fd6be),
            diff_removed: Rgba::hex(0xc53b53),
            diff_context: Rgba::hex(0x828bb8),
            diff_bg_added: Rgba::hex(0x20303b),
            diff_bg_removed: Rgba::hex(0x37222c),
            diff_bg_context: GRAY_700,
            diff_line_number: Rgba::hex(0x8f8f8f),
            categorical: [BLUE_400, PURPLE_400, GREEN_400, ORANGE_400, RED_400],
            dialog_bg: GRAY_700,
            dialog_footer_muted: GRAY_200,
        }
    }

    /// Agent color (opencode build=first categorical blue, plan=purple).
    pub fn agent_color(&self, agent: &str) -> Rgba {
        if agent == "plan" {
            self.categorical[1]
        } else {
            self.categorical[0]
        }
    }

    /// `theme.decrease(background.raised.base)` — prompt body background.
    pub fn prompt_bg(&self) -> Rgba {
        self.bg_raised.decrease()
    }

    /// Prompt left border: `tint(border.base, highlight, alpha)`, highlight is
    /// `hue.interactive.400` (blue 400) under new designs.
    pub fn prompt_border(&self) -> Rgba {
        self.border.tint(self.categorical[0], 1.0)
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_matches_linear_rgb() {
        let base = Rgba::rgb(0, 0, 0);
        let overlay = Rgba::rgb(255, 255, 255);
        assert_eq!(base.tint(overlay, 0.25), Rgba::rgb(64, 64, 64));
        assert_eq!(base.tint(overlay, 1.0), overlay);
    }

    #[test]
    fn decrease_steps_gray_ramp() {
        assert_eq!(GRAY_700.decrease(), GRAY_600);
        assert_eq!(GRAY_900.decrease(), GRAY_800);
        assert_eq!(GRAY_100.decrease(), GRAY_100); // clamped at the top of the ramp
        assert_eq!(hue_ramp(Hue::Blue)[3].decrease(), BLUE[2]);
    }

    #[test]
    fn hue_step_lookup_finds_ramps() {
        assert_eq!(BLUE_400.hue_step(), Some((Hue::Blue, 400)));
        assert_eq!(RED_400.hue_step(), Some((Hue::Red, 400)));
        assert_eq!(step(&GRAY, 300), GRAY_300);
    }
}
