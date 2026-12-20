//! Streaming speed metrics (mirrors feather-gui `metrics.rs`).

use std::time::Instant;

const CHARS_PER_TOKEN: f64 = 4.0;
const WINDOW: f64 = 2.0;

#[derive(Default)]
pub struct Metrics {
    run_start: Option<Instant>,
    turn_start: Option<Instant>,
    first_delta: Option<Instant>,
    last_delta: Option<Instant>,
    chars_at_delta: Vec<(f64, usize)>,
    turn_chars: usize,
    output_tokens: Option<u64>,
    final_rate: Option<f64>,
    streamed: bool,
    running: bool,
}

impl Metrics {
    pub fn begin_run(&mut self, now: Instant) {
        self.run_start = Some(now);
        self.turn_start = None;
        self.first_delta = None;
        self.last_delta = None;
        self.chars_at_delta.clear();
        self.turn_chars = 0;
        self.output_tokens = None;
        self.final_rate = None;
        self.streamed = false;
        self.running = true;
    }

    pub fn begin_turn(&mut self, now: Instant) {
        self.turn_start = Some(now);
        self.first_delta = None;
        self.last_delta = None;
        self.chars_at_delta.clear();
        self.turn_chars = 0;
        self.output_tokens = None;
    }

    pub fn record_delta(&mut self, chars: usize, now: Instant) {
        if self.first_delta.is_none() {
            self.first_delta = Some(now);
        }
        self.last_delta = Some(now);
        self.turn_chars += chars;
        self.streamed = true;
        let t = now
            .duration_since(self.run_start.unwrap_or(now))
            .as_secs_f64();
        self.chars_at_delta.push((t, self.turn_chars));
        let cutoff = t - WINDOW;
        while self
            .chars_at_delta
            .first()
            .map_or(false, |(ts, _)| *ts < cutoff)
        {
            if self.chars_at_delta.len() > 1 {
                self.chars_at_delta.remove(0);
            } else {
                break;
            }
        }
    }

    pub fn finish_turn(&mut self, output_tokens: Option<u64>, now: Instant) {
        self.output_tokens = output_tokens;
        self.finish_turn_inner(now);
    }

    fn finish_turn_inner(&mut self, now: Instant) {
        if let (Some(tokens), Some(first)) = (self.output_tokens, self.first_delta) {
            if tokens > 0 {
                let secs = now.duration_since(first).as_secs_f64().max(0.1);
                self.final_rate = Some(tokens as f64 / secs);
            }
        } else if self.turn_chars > 0 && self.first_delta.is_some() {
            let secs = now
                .duration_since(self.first_delta.unwrap())
                .as_secs_f64()
                .max(0.1);
            self.output_tokens = Some((self.turn_chars as f64 / CHARS_PER_TOKEN).round() as u64);
            self.final_rate = Some(self.turn_chars as f64 / CHARS_PER_TOKEN / secs);
        }
    }

    pub fn finish_run(&mut self, now: Instant) {
        self.finish_turn_inner(now);
        self.running = false;
    }

    pub fn active(&self) -> bool {
        self.running && self.first_delta.is_some()
    }

    /// Current tokens/sec estimate while streaming, else frozen final rate.
    pub fn rate(&self, now: Instant) -> Option<f64> {
        if let Some(rate) = self.final_rate {
            return Some(rate);
        }
        if self.running && self.first_delta.is_some() {
            let window = WINDOW;
            let now_t = now
                .duration_since(self.run_start.unwrap_or(now))
                .as_secs_f64();
            let cutoff = now_t - window;
            let samples: Vec<(f64, usize)> = self
                .chars_at_delta
                .iter()
                .copied()
                .filter(|(t, _)| *t >= cutoff)
                .collect();
            if samples.len() >= 2 {
                let (t0, c0) = samples[0];
                let (t1, c1) = *samples.last().unwrap();
                let dt = (t1 - t0).max(0.05);
                return Some((c1.saturating_sub(c0)) as f64 / CHARS_PER_TOKEN / dt);
            }
            if let Some(first) = self.first_delta {
                let dt = now.duration_since(first).as_secs_f64().max(0.05);
                return Some(self.turn_chars as f64 / CHARS_PER_TOKEN / dt);
            }
            return Some(0.0);
        }
        self.final_rate
    }

    pub fn label(&self, now: Instant) -> Option<String> {
        let rate = self.rate(now)?;
        let prefix = if self.running && self.final_rate.is_none() {
            "~"
        } else {
            ""
        };
        Some(format!("{prefix}{rate:.1} tok/s"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn live_rate_then_frozen_usage_rate() {
        let start = Instant::now();
        let mut m = Metrics::default();
        m.begin_run(start);
        m.record_delta(80, start + Duration::from_millis(500));
        let live = m.label(start + Duration::from_millis(1000)).unwrap();
        assert!(live.starts_with('~'), "{live}");
        m.finish_turn(Some(40), start + Duration::from_secs(2));
        let final_label = m.label(start + Duration::from_secs(9)).unwrap();
        // 40 tokens over the 1.5 s generation window (first delta at 0.5 s).
        assert_eq!(final_label, "26.7 tok/s");
    }
}
