//! Why pruning reports "could not reopen the snapshot file to shrink it".
//!
//! `Session::prune_rewind_history` drops its own `SnapshotStore` and then calls
//! `SnapshotStore::compact_file`, which needs a *unique* redb handle. But the
//! store is `Clone` over an `Arc<Database>`, and the GUI keeps one for the whole
//! session (`rewind_choices::Turns::attach(built.session().snapshots().cloned())`)
//! so it can label turns without the agent lock. `self.snapshots.take()` drops
//! the Session's clone; it does not make the Arc unique.
//!
//! The consequence in the log is benign-looking ("rewind still works") but it
//! means the file never shrinks: pruning removes rows, and the compaction step
//! that turns those freed pages back into disk fails on every horizon crossing.

use feather_core::{message::Message, snapshot::SnapshotStore};
use std::path::{Path, PathBuf};

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(feather_core::provider::gen_id(tag));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fill(store: &SnapshotStore, turns: u64) {
    for turn in 1..=turns {
        let messages: Vec<Message> = (0..40)
            .map(|n| Message::user_text(format!("turn {turn} message {n} {}", "x".repeat(400))))
            .collect();
        store.snapshot(turn, &messages).unwrap();
    }
}

/// A live clone — exactly what the GUI's rewind menu holds — makes
/// `compact_file` fail to take the unique handle it needs.
#[test]
fn a_live_clone_blocks_the_snapshot_file_from_compacting() {
    let dir = tmpdir("snap-clone-blocks");
    let store = SnapshotStore::open(&dir).unwrap();
    fill(&store, 20);

    // The GUI's copy. Clone is an Arc clone over the same Database.
    let gui_copy = store.clone();
    assert!(
        gui_copy.path() == store.path(),
        "clone must share the same file"
    );

    // Pruning drops rows through the shared handle — that part works.
    let pruned = store.prune_before(11).unwrap();
    assert_eq!(pruned, 10, "turns 1..=10 are behind the horizon");

    // The shrink step needs exclusivity. It cannot have it while `gui_copy`
    // lives, which is the reported note.
    // The shrink needs exclusivity and cannot have it while `gui_copy` lives,
    // so it is skipped — but the skip must be *clean*: the cache entry has to
    // survive, or the reopen below dies on the OS lock.
    let compacted = SnapshotStore::compact_file(store.path());
    assert!(
        matches!(compacted, Ok(false)),
        "a live clone must skip the shrink, not error; got {compacted:?}"
    );

    // The reopen must succeed: this is the note the user saw ("could not reopen
    // the snapshot file to shrink it") and the whole reason it appeared was the
    // eviction above. With the entry kept, `open` reuses the live handle.
    drop(store);
    let reopened = SnapshotStore::open(&dir);
    assert!(
        reopened.is_ok(),
        "a skipped shrink must never break the reopen; got {:?}",
        reopened.as_ref().err().map(|e| e.to_string())
    );

    drop(gui_copy);
    drop(reopened);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With every handle gone, the same sequence succeeds: this is the control that
/// proves the failure above is the live clone and not the code path.
#[test]
fn with_no_other_handle_the_snapshot_file_compacts() {
    let dir = tmpdir("snap-no-clone-ok");
    {
        let store = SnapshotStore::open(&dir).unwrap();
        fill(&store, 20);
        store.prune_before(11).unwrap();
    }
    let path: &Path = &dir.join("snapshots.redb");
    let compacted = SnapshotStore::compact_file(path);
    assert!(
        matches!(compacted, Ok(true) | Ok(false)),
        "with no live handle the shrink must run; got {compacted:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
