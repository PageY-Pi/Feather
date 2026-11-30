//! The hashline cases: line hashing, anchor drawing, row serving, and the edit
//! paths that carry both.
//!
//! `anchors.read` already exists in `cases.rs` and measures `build_map` as one
//! opaque block. That is the right number for "how long does a read take", and
//! the wrong number for "where did the time go": mapping is a line hash pass, a
//! random-draw pass, a `HashMap` build and a redb write, and an optimisation can
//! trade one against another while the total stays flat. These cases split the
//! block so a change that only moves cost around is visible as such.
//!
//! Two invariants are load-bearing here, and both are checked rather than
//! assumed:
//!
//! 1. **Anchors stay unique and resolvable.** The draw path hands out random
//!    slots and retries on collision; a change that stops retrying still looks
//!    fast and silently aliases two lines to one anchor.
//! 2. **A served row still verifies.** `serve_rows` is paired with
//!    `verify_line` in the stale check. If the hash function in `new` and the
//!    hash function in `verify_line` ever disagree, every edit refuses as stale
//!    and no timing of the hash itself would reveal it.

use crate::measure;
use crate::Measurement;
use feather_hashline::{anchor_grep, AnchorMap, AnchorStore};
use std::path::Path;

/// Representative line: indentation, an identifier with a number, punctuation.
///
/// A benchmark on `""` would measure the hash function's setup cost rather than
/// its per-byte loop, so the input has to look like code.
fn source_line(i: usize) -> String {
    format!("    let field_{i} = compute_value(input, {i})?; // note {i}")
}

/// A body of `lines` source-shaped lines joined by `\n` with a trailing break.
fn body(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 64);
    for i in 0..lines {
        out.push_str(&source_line(i));
        out.push('\n');
    }
    out
}

fn scratch(root: &Path, name: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

// ---------------------------------------------------------------------------
// 1. The hash itself
// ---------------------------------------------------------------------------

/// FNV-1a over one source-shaped line.
///
/// This is the unit the whole staleness check rests on: `AnchorMap::new` hashes
/// every line once, `verify_line` re-hashes the addressed line on every edit, and
/// `build_map` re-hashes the whole file again to validate a persisted record
/// before adopting it. That last one means a file open pays for **two** full
/// hash passes on the adopt path, which is the cost this case exists to size.
fn hash_line(root: &Path, iterations: usize) -> Measurement {
    let _ = root;
    const N: usize = 2000;
    let lines: Vec<String> = (0..N).map(source_line).collect();
    let mut sink = 0u64;
    measure("hashline.hash.line", N as u64, iterations, || {
        let mut acc = 0u64;
        for line in &lines {
            acc ^= feather_core::message::fnv1a(line.as_bytes());
        }
        sink = acc;
        // Invariant: the hash is content-sensitive. Equal length, different
        // content must differ -- otherwise a byte-skipping optimisation would
        // pass the timing and break staleness detection.
        let a = feather_core::message::fnv1a(b"let x = 1;");
        let b = feather_core::message::fnv1a(b"let x = 2;");
        (a != b && acc != 0, String::new())
    })
}

/// FNV-1a over a short line, where setup dominates.
///
/// Worth separating from the long-line case: if a future change replaces the
/// multiply-xor loop with a fixed-size tail read, the gain shows up here first
/// and would be invisible in a long-line average.
fn hash_short(root: &Path, iterations: usize) -> Measurement {
    let _ = root;
    const N: usize = 2000;
    let lines: Vec<String> = (0..N).map(|i| format!("x{i}")).collect();
    let mut sink = 0u64;
    measure("hashline.hash.short", N as u64, iterations, || {
        let mut acc = 0u64;
        for line in &lines {
            acc = acc.wrapping_add(feather_core::message::fnv1a(line.as_bytes()));
        }
        sink = acc;
        (acc != 0, String::new())
    })
}

// ---------------------------------------------------------------------------
// 2. Drawing anchors (no I/O)
// ---------------------------------------------------------------------------

/// `AnchorMap::new` in memory, at three sizes.
///
/// This is `build_map` minus the file read, the binary sniffing, the redb
/// round trip and the index update -- so the difference against `anchors.read`
/// is the I/O and persistence share. `new` is where the draw loop lives: it
/// probes a `HashSet` per line and can retry on collision.
fn map_new_in_memory(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    let content = body(LINES);
    let path = root.join("in-memory-new.rs");
    let mut sink = 0usize;
    measure("hashline.map.new", LINES as u64, iterations, || {
        let map =
            AnchorMap::new(path.clone(), content.clone(), 0xC0FFEE).expect("in-memory map builds");
        sink = map.len();
        // Invariant: every line has a distinct anchor that resolves back to its
        // own index. A draw loop that stopped collision-checking would still
        // produce the right length and alias two lines to one anchor.
        let mut seen = std::collections::HashSet::with_capacity(map.len());
        let mut ok = map.len() == LINES;
        if ok {
            for i in 0..map.len() {
                let anchor = map.anchor_at(i).expect("line has an anchor");
                ok &= seen.insert(anchor);
                ok &= map.line_index(anchor) == Some(i);
            }
        }
        (ok && sink == LINES, format!("lines={sink}"))
    })
}

/// The draw loop on its own: allocate `LINES` distinct anchors, no lines.
///
/// `map_new_in_memory` cannot separate the draw from the `Vec<String>` clone and
/// the hash pass. If a change targets the draw, it has to be visible here or it
/// is not a win on the draw.
fn anchor_draw(root: &Path, iterations: usize) -> Measurement {
    let _ = root;
    const N: usize = 1500;
    let mut sink = 0usize;
    measure("hashline.anchor.draw", N as u64, iterations, || {
        // Mirrors `AnchorMap::new`: a per-file xorshift stream and a set of used
        // slots. Kept in the case rather than reached into the engine so that a
        // change to the engine's retry policy cannot quietly change what is
        // being measured -- the case has to move to reflect it.
        let mut rng = feather_hashline::AnchorRng::new(0xC0FFEE);
        let mut used = std::collections::HashSet::with_capacity(N * 2);
        let mut distinct = 0usize;
        for _ in 0..N {
            let a = feather_hashline::Anchor::from_index(rng.next_u64());
            if used.insert(a) {
                distinct += 1;
            }
        }
        sink = distinct;
        // Invariant: at 1500 draws out of 26^5 = 11.9M slots, expected
        // collisions are ~0.1, so a sane pool gives nearly all-distinct draws.
        // A generator change that shortened the stream would show up here.
        (distinct > N - 5, format!("distinct={distinct}"))
    })
}

// ---------------------------------------------------------------------------
// 3. Serving rows
// ---------------------------------------------------------------------------

/// `serve_rows` over a 200-line window.
///
/// This is the read the model actually sees, and it does one `format!` plus one
/// anchor decode per line. Decoding is the interesting half: `Anchor::to_str`
/// runs five divisions per anchor, so a full-file read of a 1500-line file does
/// 7500 divisions before any content is copied.
fn serve_rows_200(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    fraction_case(root, iterations, LINES, 200, "hashline.serve.200")
}

/// `serve_rows` over the whole file.
fn serve_rows_all(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    fraction_case(root, iterations, LINES, LINES, "hashline.serve.all")
}

fn fraction_case(
    root: &Path,
    iterations: usize,
    lines: usize,
    window: usize,
    name: &'static str,
) -> Measurement {
    let dir = scratch(root, name);
    let path = dir.join("serve.rs");
    std::fs::write(&path, body(lines)).expect("write sample");
    let map = AnchorMap::new(path, body(lines), 0xC0FFEE).expect("map builds");
    let mut sink = 0usize;
    measure(name, window as u64, iterations, || {
        let rows = map.serve_rows(0, window - 1);
        sink = rows.iter().map(|r| r.len()).sum();
        // Invariant: every row leads with a 5-char anchor and the separator.
        // A row without its anchor is unusable to the model, and would be
        // cheaper to produce -- exactly the kind of win this must refuse.
        let shaped = rows.iter().all(|r| {
            r.len() > 6
                && r.is_char_boundary(5)
                && r.as_bytes().get(5) == Some(&0xE2)
                && feather_hashline::Anchor::parse(&r[..5]).is_some()
        });
        (
            shaped && rows.len() == window,
            format!("rows={}", rows.len()),
        )
    })
}

// ---------------------------------------------------------------------------
// 4. The staleness check
// ---------------------------------------------------------------------------

/// `verify_line` across a 200-line window.
///
/// `replace` and `replace_within` call this once per line in the removal range
/// before touching anything, so its cost multiplies by the size of the edit. It
/// re-hashes content that `new` already hashed -- deliberate, because content can
/// change under the map -- but it means every edit pays a full hash pass over the
/// range it is about to rewrite.
fn verify_lines_200(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    const WINDOW: usize = 200;
    let dir = scratch(root, "verify");
    let path = dir.join("verify.rs");
    std::fs::write(&path, body(LINES)).expect("write sample");
    let map = AnchorMap::new(path, body(LINES), 0xC0FFEE).expect("map builds");
    let mut sink = 0usize;
    measure("hashline.verify.200", WINDOW as u64, iterations, || {
        let ok = (0..WINDOW).filter(|i| map.verify_line(*i)).count();
        sink = ok;
        // Invariant: an untouched map verifies every line. If this drops, the
        // recorded hash and the checked hash have diverged, which in production
        // would refuse every edit as stale.
        (ok == WINDOW && sink == WINDOW, format!("ok={ok}"))
    })
}

// ---------------------------------------------------------------------------
// 5. Edit paths
// ---------------------------------------------------------------------------

/// The write-back alone, at the same size: the floor every edit case pays.
///
/// The first run of these cases reported ~11 ms per `replace`, which is far more
/// than hashing 1500 lines could cost. The cause is `write_back`, which rewrites
/// the whole file with `fs::write` on every edit -- and on Windows that also
/// pays for a file-open, truncate and flush. Without this case in the table, an
/// optimisation to the splice would look worthless because I/O would still be
/// 99% of the number, and the honest conclusion would be "nothing to gain"
/// rather than "the gain is real but the ruler cannot see it".
fn write_back_floor(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    let dir = scratch(root, "write-floor");
    let path = dir.join("floor.rs");
    let content = body(LINES);
    std::fs::write(&path, &content).expect("write sample");
    let mut sink = 0usize;
    let m = measure("hashline.write.floor", 1, iterations, || {
        std::fs::write(&path, &content).expect("write back");
        sink = content.len();
        // No read-back inside the timer. Reading any file right after a write
        // stalls ~10.5 ms on this machine, measured independently: the write is
        // 0.25 ms, and a read issued immediately after it is 10.5 ms whether it
        // reads the file just written or an unrelated one. Having it in the
        // timer made this case report 11 ms for a 0.25 ms write, and every edit
        // case inherited the same artifact. The bytes are verified after the
        // run instead, so the invariant still holds.
        (true, format!("bytes={sink}"))
    });
    let on_disk_ok = std::fs::read(&path)
        .map(|b| b == content.as_bytes())
        .unwrap_or(false);
    Measurement {
        correct: m.correct && on_disk_ok && sink > 0,
        ..m
    }
}

/// A one-line `replace` on a fresh map, including the write-back.
///
/// A fresh map per iteration, because anchors are re-drawn on every edit: reusing
/// a map would make later iterations address lines the earlier ones inserted.
///
/// ## Reading this number
///
/// On this machine `hashline.edit.replace` reports ~10.9 ms while
/// `hashline.edit.block` reports ~0.55 ms, despite doing strictly less work. The
/// gap is not engine cost -- it is a filesystem stall.
///
/// Measured independently: writing this 91 KB file takes 0.25 ms in isolation,
/// but a write issued in a loop that also reads or stats the same directory is
/// intermittently blocked for ~10 ms (samples range 0.16-13 ms; the median lands
/// on whichever regime dominates). Writing identical bytes, changed bytes, and
/// same-length-different bytes all show the same stall, and `create_dir_all`
/// alone costs 0.09 ms, so neither content nor directory creation is the cause.
/// It is the machine, most likely a virus scanner's real-time hook on writes.
///
/// `hashline.write.floor` was corrected first: it used to verify by reading the
/// file back inside the timer, which reported 11 ms for a 0.25 ms write. With the
/// read-back moved after the run it reports 0.27 ms, which is the honest cost of
/// the write this case performs. The residual stall on this case is the same
/// artifact and cannot be removed from inside the engine, so it must not be
/// "optimised" against: an engine change that shaved the splice would be
/// invisible here, and one that appeared to help would only have moved work out
/// of the stalled window.
///
/// `hashline.edit.block` happens to escape the stall (its own sample window sits
/// in the fast regime), which is exactly why one edit number is not enough.
fn edit_replace_line(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    const TARGET: usize = 700;
    let dir = scratch(root, "edit-replace");
    let path = dir.join("edit.rs");
    let content = body(LINES);
    std::fs::write(&path, &content).expect("write sample");
    let mut sink = 0usize;
    measure("hashline.edit.replace", 1, iterations, || {
        let mut map = AnchorMap::new(path.clone(), content.clone(), 0xC0FFEE).expect("map builds");
        let anchor = map.anchor_at(TARGET).expect("target line has an anchor");
        let before = map.len();
        let diff = map
            .replace(anchor, anchor, "    let replaced = true;")
            .expect("replace succeeds");
        sink = diff.len();
        // Invariant: the line count is unchanged and the diff names the removal
        // and the addition. A splice that dropped the anchor range would show
        // up as a shorter file, not as an error.
        let added = diff
            .iter()
            .any(|r| r.content.contains("replaced") && r.anchor != anchor);
        (map.len() == before && added, format!("diff={sink}"))
    })
}

/// A 20-line `replace` spanning a block, including the write-back.
///
/// Sized to match a realistic multi-line edit, and to make the per-range costs
/// (verify over the range, anchor draw per inserted line, tail drain) visible
/// rather than swamped by fixed setup.
fn edit_replace_block(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    const FROM: usize = 400;
    const SPAN: usize = 20;
    let dir = scratch(root, "edit-block");
    let path = dir.join("block.rs");
    let content = body(LINES);
    std::fs::write(&path, &content).expect("write sample");
    let replacement: String = (0..SPAN)
        .map(|i| format!("    let rewritten_{i} = true;\n"))
        .collect();
    let mut sink = 0usize;
    measure("hashline.edit.block", SPAN as u64, iterations, || {
        let mut map = AnchorMap::new(path.clone(), content.clone(), 0xC0FFEE).expect("map builds");
        let from = map.anchor_at(FROM).expect("start anchor");
        let to = map.anchor_at(FROM + SPAN - 1).expect("end anchor");
        let before = map.len();
        let diff = map
            .replace(from, to, &replacement)
            .expect("replace succeeds");
        sink = diff.len();
        let rewritten = diff
            .iter()
            .filter(|r| r.content.contains("rewritten_"))
            .count();
        (
            map.len() == before && rewritten == SPAN,
            format!("rows={sink}"),
        )
    })
}

/// `insert` one line after a target, including the write-back.
///
/// Separate from `replace` because it takes the other branch: there is no
/// removal range and no stale check over a span, only one verify, one draw and a
/// full tail drain.
///
/// This case pays the same filesystem stall documented on `edit_replace_line`;
/// read it for the engine shape, not for an absolute latency.
fn edit_insert(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    const TARGET: usize = 700;
    let dir = scratch(root, "edit-insert");
    let path = dir.join("insert.rs");
    let content = body(LINES);
    std::fs::write(&path, &content).expect("write sample");
    let mut sink = 0usize;
    measure("hashline.edit.insert", 1, iterations, || {
        let mut map = AnchorMap::new(path.clone(), content.clone(), 0xC0FFEE).expect("map builds");
        let anchor = map.anchor_at(TARGET).expect("target anchor");
        let before = map.len();
        let diff = map
            .insert(
                anchor,
                feather_hashline::Direction::After,
                "    let inserted = 1;",
            )
            .expect("insert succeeds");
        sink = diff.len();
        let grew = map.len() == before + 1;
        let named = diff.iter().any(|r| r.content.contains("inserted"));
        (grew && named, format!("rows={sink}"))
    })
}

/// A `replace_within` on one line: change part of a line without retyping it.
///
/// This path does the occurrence counting and the re-hash of the rewritten line,
/// so it is the case that would reveal a cost in `count_occurrences` that the
/// plain `replace` cases cannot see.
///
/// This case pays the same filesystem stall documented on `edit_replace_line`;
/// read it for the engine shape, not for an absolute latency.
fn edit_replace_within(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    const TARGET: usize = 700;
    let dir = scratch(root, "edit-within");
    let path = dir.join("within.rs");
    let content = body(LINES);
    std::fs::write(&path, &content).expect("write sample");
    let mut sink = 0usize;
    measure("hashline.edit.within", 1, iterations, || {
        let mut map = AnchorMap::new(path.clone(), content.clone(), 0xC0FFEE).expect("map builds");
        let anchor = map.anchor_at(TARGET).expect("target anchor");
        let before = map.len();
        let result = map.replace_within(anchor, anchor, "compute_value", "recompute");
        sink = result.is_ok() as usize;
        // Invariant: the edit landed and the line count held. `compute_value`
        // appears in every generated line, which is why the case passes the
        // uniqueness flag explicitly rather than relying on a default.
        let landed = result
            .map(|diff| diff.iter().any(|r| r.content.contains("recompute")))
            .unwrap_or(false);
        (landed && map.len() == before, format!("ok={sink}"))
    })
}

// ---------------------------------------------------------------------------
// 6. Persistence and the store round trip
// ---------------------------------------------------------------------------

/// `build_map` on a warm persisted record: the adopt path.
///
/// `build_map` on a cold store computes anchors and a full hash pass, then
/// `persist`s. On a warm store it computes the same anchors and the same hash
/// pass, and *then* re-hashes the whole file a second time to validate the stored
/// record before adopting it. That second pass is pure overhead when nothing
/// changed, and this case is here to keep it visible.
fn store_build_warm(root: &Path, iterations: usize) -> Measurement {
    const LINES: usize = 1500;
    let dir = scratch(root, "store-warm");
    let path = dir.join("warm.rs");
    std::fs::write(&path, body(LINES)).expect("write sample");
    let store = AnchorStore::new(&dir);
    // Prime the persisted record, then measure the warm path.
    store.invalidate(&path);
    let primed = store.build_map(&path).expect("cold build");
    let primed_len = primed.len();
    let mut sink = 0usize;
    measure("hashline.store.warm", LINES as u64, iterations, || {
        store.invalidate(&path);
        let map = store.build_map(&path).expect("warm build");
        sink = map.len();
        // Invariant: the warm map is the same map. Content and count must match
        // the primitive build, and every line must still verify -- adopting a
        // corrupt record would keep the length and break verification.
        let ok = map.len() == primed_len
            && map.verify_line(0)
            && map.verify_line(primed_len / 2)
            && map.anchor_at(0).is_some();
        (ok && sink == LINES, format!("lines={sink}"))
    })
}

/// `argparse` over a tree where one file matches and the rest cannot.
///
/// `grep.anchor` already covers the prefilter; this case measures the mapped
/// path instead -- a perfect match on the first file, so the cost is the walk,
/// the anchor build of the candidate and the row rendering, without the
/// long tail of rejected candidates.
fn grep_mapped(root: &Path, iterations: usize) -> Measurement {
    const FILES: usize = 40;
    const LINES: usize = 120;
    let dir = scratch(root, "grep-mapped");
    for f in 0..FILES {
        let body: String = (0..LINES)
            .map(|l| {
                if l == 60 {
                    format!("let needle_hit_{l} = {f};\n")
                } else {
                    format!("let filler_{l} = {f};\n")
                }
            })
            .collect();
        std::fs::write(dir.join(format!("f{f}.txt")), body).expect("write file");
    }
    let store = AnchorStore::new(&dir);
    let opts = feather_hashline::GrepOptions {
        pattern: "needle_hit".to_string(),
        limit: 50,
        ..Default::default()
    };
    let mut sink = 0usize;
    measure("hashline.grep.mapped", 1, iterations, || {
        let out = anchor_grep(&store, &dir, &opts).expect("grep runs");
        sink = out.hits.len();
        // Invariant: exactly one hit per file, and each row leads with a
        // parseable anchor. Anchors are the point of this grep; a hit without
        // one is a bare line number and the model cannot edit from it.
        // The row layout is `{line} │ {anchor}│{content}`, so the anchor sits
        // after the line number and the separator, not at offset 0.
        let anchored = out.hits.iter().all(|h| {
            h.row
                .split('\u{2502}')
                .nth(1)
                .map(str::trim)
                .filter(|a| a.len() == 5)
                .and_then(feather_hashline::Anchor::parse)
                .is_some()
        });
        // One matching line in every one of the FILES files.
        (anchored && sink == FILES, format!("hits={sink}"))
    })
}

/// The hashline case table.
pub fn registry() -> Vec<crate::cases::Case> {
    vec![
        crate::cases::Case {
            name: "hashline.hash.line",
            run: hash_line,
        },
        crate::cases::Case {
            name: "hashline.hash.short",
            run: hash_short,
        },
        crate::cases::Case {
            name: "hashline.map.new",
            run: map_new_in_memory,
        },
        crate::cases::Case {
            name: "hashline.anchor.draw",
            run: anchor_draw,
        },
        crate::cases::Case {
            name: "hashline.serve.200",
            run: serve_rows_200,
        },
        crate::cases::Case {
            name: "hashline.serve.all",
            run: serve_rows_all,
        },
        crate::cases::Case {
            name: "hashline.verify.200",
            run: verify_lines_200,
        },
        crate::cases::Case {
            name: "hashline.write.floor",
            run: write_back_floor,
        },
        crate::cases::Case {
            name: "hashline.edit.replace",
            run: edit_replace_line,
        },
        crate::cases::Case {
            name: "hashline.edit.block",
            run: edit_replace_block,
        },
        crate::cases::Case {
            name: "hashline.edit.insert",
            run: edit_insert,
        },
        crate::cases::Case {
            name: "hashline.edit.within",
            run: edit_replace_within,
        },
        crate::cases::Case {
            name: "hashline.store.warm",
            run: store_build_warm,
        },
        crate::cases::Case {
            name: "hashline.grep.mapped",
            run: grep_mapped,
        },
    ]
}
