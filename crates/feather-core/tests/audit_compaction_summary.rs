//! A compaction summary must be findable in the durable audit.
//!
//! The summary is the only text that says what was folded away and why the model
//! lost the earlier work. It was installed into the live context and never
//! written to `raw_messages`, so:
//!
//!   * `search_context` could not find the reason a subject disappeared,
//!   * a reader of the audit saw an unexplained gap,
//!   * and the only durable copy lived in the snapshot file, which is pruned to
//!     a rewind horizon and compacted — the record of the fold could go away
//!     while the fold itself stayed in force.
//!
//! These tests pin both halves: the summary reaches the audit *in addition to*
//! being installed live, and the live list is not double-written.

use feather_core::{compaction, message::Message, Session};

fn tmp(tag: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(feather_core::provider::gen_id(tag));
    std::fs::create_dir_all(home.join("ws")).unwrap();
    home
}

fn summary_text() -> String {
    let folded = compaction::FoldedRange {
        messages: 12,
        from_ms: 1,
        to_ms: 2,
    };
    compaction::summary_message("the folded body", &[], &[], folded).text()
}

#[test]
fn an_audited_summary_is_readable_from_the_raw_history() {
    let home = tmp("audit-summary");
    let mut session = Session::new(&home, &home.join("ws")).unwrap();
    session.push(Message::user_text("request one")).unwrap();
    session.commit_turn().unwrap();
    let before = session.raw_entries().unwrap().len();

    session
        .audit_compaction_summary(compaction::summary_message(
            "the folded body",
            &[],
            &[],
            compaction::FoldedRange::default(),
        ))
        .unwrap();
    // The audit row is buffered until the turn commits, like every other row.
    session.commit_turn().unwrap();

    let rows = session.raw_entries().unwrap();
    assert_eq!(
        rows.len(),
        before + 1,
        "the summary adds exactly one audit row"
    );
    let stored = rows.last().unwrap().message.text();
    assert!(
        compaction::is_compaction_summary(&stored),
        "the stored row must be recognizable as a summary: {stored:?}"
    );
    assert!(
        stored.contains("the folded body"),
        "the summary body must be preserved verbatim: {stored:?}"
    );

    drop(session);
    let _ = std::fs::remove_dir_all(&home);
}

/// The audit row must not also land in the linear list: `set_messages_for_compaction`
/// installs the live list, and a second copy would be sent to the provider.
#[test]
fn auditing_a_summary_does_not_append_it_to_the_live_context() {
    let home = tmp("audit-summary-live");
    let mut session = Session::new(&home, &home.join("ws")).unwrap();
    session.push(Message::user_text("request one")).unwrap();

    let live_before = session.messages().len();
    session
        .audit_compaction_summary(compaction::summary_message(
            "body",
            &[],
            &[],
            compaction::FoldedRange::default(),
        ))
        .unwrap();

    assert_eq!(
        session.messages().len(),
        live_before,
        "auditing a summary must not touch the linear list"
    );

    drop(session);
    let _ = std::fs::remove_dir_all(&home);
}

/// An in-memory session has no audit store; the call must be a no-op rather than
/// a failure, because compaction still has to install its summary there.
#[test]
fn a_memory_session_audits_nothing_and_does_not_fail() {
    let mut session = Session::memory(std::path::Path::new("."), "vm");
    session
        .audit_compaction_summary(Message::user_text(summary_text()))
        .unwrap();
    assert!(
        session.raw_entries().is_err() || session.raw_entries().unwrap().is_empty(),
        "a memory session has no raw audit to write to"
    );
}
