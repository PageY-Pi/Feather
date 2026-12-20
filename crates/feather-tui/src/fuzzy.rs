//! Approximate fuzzysort matching for opencode-style filter inputs.

pub struct Match {
    pub score: i32,
    pub indices: Vec<usize>,
}

/// Score `query` against `target`. Case-insensitive subsequence match with
/// word-boundary and consecutive bonuses (title matches score highest).
pub fn score(query: &str, target: &str) -> Option<Match> {
    let q: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    if q.is_empty() {
        return Some(Match {
            score: 0,
            indices: Vec::new(),
        });
    }
    let t: Vec<char> = target.chars().collect();
    let lower: Vec<char> = t.iter().flat_map(|c| c.to_lowercase()).collect();
    if q.len() > lower.len() {
        return None;
    }

    // Greedy forward positions, then reward tighter windows and boundaries.
    let mut indices = Vec::with_capacity(q.len());
    let mut ti = 0usize;
    for (qi, qc) in q.iter().enumerate() {
        let mut found = None;
        while ti < lower.len() {
            if lower[ti] == *qc {
                found = Some(ti);
                ti += 1;
                break;
            }
            ti += 1;
        }
        let pos = found?;
        indices.push(pos);
        let _ = qi;
    }

    let mut total: i32 = 0;
    let mut prev: Option<usize> = None;
    let mut streak: i32 = 0;
    for (qi, &pos) in indices.iter().enumerate() {
        let mut s = 12;
        if t.get(pos) == Some(&q[qi]) {
            s += 2; // exact case bonus
        }
        let boundary = pos == 0
            || matches!(
                t.get(pos - 1),
                Some(' ') | Some('-') | Some('_') | Some('/') | Some('.')
            );
        if boundary {
            s += 28;
            streak = 0;
        }
        if prev.map_or(false, |p| p + 1 == pos) {
            streak += 1;
            s += 20 + streak.min(20) * 6;
        } else {
            streak = 0;
            if let Some(p) = prev {
                s -= ((pos - p - 1).min(30) as i32) * 1;
            }
        }
        total += s;
        prev = Some(pos);
    }
    // Prefer matches covering more of the target.
    if indices.first() == Some(&0) {
        total += 16;
    }
    if indices.last().map_or(false, |p| *p + 1 == lower.len()) {
        total += 8;
    }
    let _ = lower;
    Some(Match {
        score: total,
        indices,
    })
}

/// 0..1 confidence similar to fuzzysort's normalized score used for thresholds.
pub fn confidence(query: &str, target: &str) -> f32 {
    let Some(m) = score(query, target) else {
        return 0.0;
    };
    let len = target.chars().count().max(1) as f32;
    let raw = m.score as f32 / (len * 40.0).max(1.0);
    raw.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_subsequences_and_rejects_misses() {
        assert!(score("mdl", "model").is_some());
        assert!(score("xyz", "model").is_none());
        assert!(score("", "anything").is_some());
    }

    #[test]
    fn boundary_and_prefix_matches_win() {
        let a = score("son", "sonnet").unwrap().score;
        let b = score("son", "claude-sonnet-4-5").unwrap().score;
        assert!(a > b);
    }
}
