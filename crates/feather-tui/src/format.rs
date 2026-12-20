//! Formatting helpers mirroring opencode's util formatters.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// opencode `Locale.duration` / transcript duration formatting.
pub fn duration(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    if ms < 60_000 {
        return format!("{:.1}s", ms as f64 / 1000.0);
    }
    let secs = ms / 1000;
    if secs < 3600 {
        return format!("{}m {}s", secs / 60, secs % 60);
    }
    if secs < 86_400 {
        return format!("{}h {}m", secs / 3600, (secs % 3600) / 60);
    }
    format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3600)
}

/// Compact integer with k/M suffixes (token counts, step counts).
pub fn compact_number(n: u64) -> String {
    if n < 1000 {
        format!("{n}")
    } else if n < 1_000_000 {
        let v = n as f64 / 1000.0;
        if v < 10.0 && (v - v.round()).abs() > 1e-9 {
            format!("{v:.1}k")
        } else {
            format!("{}k", (n as f64 / 1000.0).round() as u64)
        }
    } else {
        let v = n as f64 / 1_000_000.0;
        if v < 10.0 && (v - v.round()).abs() > 1e-9 {
            format!("{v:.1}M")
        } else {
            format!("{}M", v.round() as u64)
        }
    }
}

/// `$1.23` style USD formatting.
pub fn money(usd: f64) -> String {
    if !usd.is_finite() {
        return "$0.00".into();
    }
    if usd > 0.0 && usd < 0.005 {
        return format!("${usd:.4}");
    }
    format!("${usd:.2}")
}

pub fn truncate_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut width = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + w + 1 > max_width {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push('…');
    out
}

pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn pad_to(text: &str, target: usize) -> String {
    let w = width(text);
    if w >= target {
        return text.to_string();
    }
    format!("{text}{}", " ".repeat(target - w))
}

/// Left pad by display width.
pub fn pad_left(text: &str, target: usize) -> String {
    let w = width(text);
    if w >= target {
        return text.to_string();
    }
    format!("{}{text}", " ".repeat(target - w))
}

pub fn relative_time(now_ms: u64, then_ms: u64) -> String {
    let delta = now_ms.saturating_sub(then_ms) / 1000;
    match delta {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", delta / 60),
        3600..=86_399 => format!("{}h ago", delta / 3600),
        86_400..=604_799 => format!("{}d ago", delta / 86_400),
        _ => format!("{}mo ago", delta / 2_592_000),
    }
}

/// opencode `formatPath`: collapse home to `~`, keep relative-to-base paths short.
pub fn format_path(path: &str, cwd: Option<&str>, home: Option<&str>) -> String {
    let normalized = path.replace('\\', "/");
    if let Some(cwd) = cwd {
        let c = cwd.replace('\\', "/");
        let c = c.trim_end_matches('/');
        if let Some(rest) = normalized.strip_prefix(c) {
            if let Some(rest) = rest.strip_prefix('/') {
                if !rest.is_empty() {
                    return rest.to_string();
                }
            }
        }
    }
    if let Some(home) = home {
        let h = home.replace('\\', "/");
        let h = h.trim_end_matches('/');
        if let Some(rest) = normalized.strip_prefix(h) {
            return format!("~{rest}");
        }
    }
    normalized
}

/// Collapse a long output to at most `max_lines` lines, keeping the tail, with
/// an opencode style `(N earlier lines)` marker. Also collapses huge lines.
pub fn collapse_tail(output: &str, max_lines: usize, max_chars: usize) -> (String, bool) {
    let cleaned = strip_ansi(output);
    let trimmed = cleaned.trim_end_matches('\n');
    if trimmed.is_empty() {
        return (String::new(), false);
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let mut truncated = false;
    let (head, body) = if lines.len() > max_lines {
        truncated = true;
        (
            Some(format!("({} earlier lines)", lines.len() - max_lines)),
            lines[lines.len() - max_lines..].to_vec(),
        )
    } else {
        (None, lines)
    };
    let mut out: Vec<String> = Vec::new();
    if let Some(marker) = head {
        out.push(marker);
    }
    for line in body {
        let line = line.trim_end_matches('\r');
        if line.chars().count() > max_chars && max_chars > 1 {
            let mut end = max_chars - 1;
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            out.push(format!("{}…", &line[..end]));
            truncated = true;
        } else {
            out.push(line.to_string());
        }
    }
    (out.join("\n"), truncated)
}

/// Strip ANSI escape sequences (CSI / OSC) from terminal output.
pub fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'\r' {
            i += 1;
            continue;
        }
        // Decode one UTF-8 scalar (or raw byte).
        let start = i;
        i += 1;
        while i < bytes.len() && (bytes[i] & 0xc0) == 0x80 {
            i += 1;
        }
        out.push_str(&input[start..i]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_match_opencode() {
        assert_eq!(duration(250), "250ms");
        assert_eq!(duration(1500), "1.5s");
        assert_eq!(duration(65_000), "1m 5s");
        assert_eq!(duration(3_700_000), "1h 1m");
    }

    #[test]
    fn numbers_and_money() {
        assert_eq!(compact_number(999), "999");
        assert_eq!(compact_number(1500), "1.5k");
        assert_eq!(compact_number(12_400), "12k");
        assert_eq!(compact_number(1_200_000), "1.2M");
        assert_eq!(money(12.345), "$12.35");
        assert_eq!(money(0.0), "$0.00");
    }

    #[test]
    fn strip_ansi_removes_color_codes() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m plain"), "red plain");
        assert_eq!(strip_ansi("\x1b]0;title\x07x"), "x");
    }

    #[test]
    fn collapse_keeps_the_tail() {
        let input = (1..=12)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (out, truncated) = collapse_tail(&input, 10, 200);
        assert!(truncated);
        assert!(out.starts_with("(2 earlier lines)\n"));
        assert!(out.ends_with("line 12"));
    }

    #[test]
    fn paths_collapse_under_cwd_or_home() {
        assert_eq!(
            format_path(
                "C:/Users/p/Desktop/feather/src/a.rs",
                Some("C:/Users/p/Desktop/feather"),
                None
            ),
            "src/a.rs"
        );
        assert_eq!(
            format_path("/home/p/x.txt", None, Some("/home/p")),
            "~/x.txt"
        );
    }
}
