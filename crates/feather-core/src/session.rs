//! Linear session: raw audit history + metadata on redb (`session.redb`) with
//! turn-granularity snapshots.
//!
//! Differences from pi by design:
//! - **linear, not a tree** — no branches, no `parentId`; context is the
//!   plain message list (requested feature: 线性上下文).
//! - **turn-granularity snapshots** — every completed turn commits a
//!   snapshot in a redb store; `/rewind N` restores the message list from
//!   the snapshot N turns back.
//! - the raw audit history lives in `session.redb` (see
//!   [`crate::session_store`]) and keeps every pushed message, including
//!   pre-compaction and pre-shrink tool results; model context is rebuilt from
//!   the linear list where compaction may have shrunk tool results. Legacy
//!   `session.jsonl` files are migrated on open.

use crate::message::{Message, Usage};
use crate::session_store::{self, RawEntry, RawPage, SessionMeta, SessionStore};
use crate::snapshot::{SnapshotChunks, SnapshotStore};
use std::path::{Path, PathBuf};

pub struct Session {
    id: String,
    cwd: PathBuf,
    dir: PathBuf,
    /// Feather home the session belongs to (empty for in-memory sessions);
    /// used to refresh the discovery catalog.
    home: PathBuf,
    /// Weak handle to the discovery catalog, so the per-turn registration does
    /// not reopen the database (and pay a redb startup) every turn. Weak keeps
    /// the file lock releasable once no session needs it.
    catalog: std::sync::Mutex<Option<std::sync::Weak<redb::Database>>>,
    /// The `modified_ms` this session last wrote to the catalog.
    ///
    /// The catalog is a rebuildable index — `list_sessions` reconstructs any
    /// missing row from the session directory — and the first prompt already
    /// registers the session so it is discoverable while the turn runs. Writing
    /// it again on *every* turn therefore buys almost nothing: it only keeps the
    /// "recently active" ordering fresh, and a durable redb commit per turn cost
    /// 18 ms of a 45 ms `commit_turn` (measured by `feather-bench` with and
    /// without the write). Skipping writes that would not move the ordering
    /// meaningfully keeps that ordering usable without paying it every turn.
    catalog_written_ms: std::sync::atomic::AtomicU64,
    store: Option<SessionStore>,
    child_store: Option<(std::sync::Arc<crate::substore::SubagentStore>, String)>,
    child_seq: u64,
    messages: std::sync::Arc<Vec<Message>>,
    /// Running token estimate of every message, reasoning included.
    context_tokens: u64,
    /// Same sum minus reasoning blocks. Which of the two a request actually
    /// pays for depends on the endpoint, so both are maintained as rows arrive
    /// and the API choice is applied when the request estimate is read.
    context_tokens_without_thinking: u64,
    history_hash: u64,
    message_hashes: Vec<u64>,
    prefix_tokens: Vec<u64>,
    /// Off-thread workspace checkpoints. `None` for in-memory sessions, which
    /// have no workspace directory to checkpoint.
    checkpoints: Option<crate::checkpoint_worker::CheckpointWorker>,
    snapshots: Option<SnapshotStore>,
    /// Per-session handle cache for `checkpoints.redb`, held across turns.
    ///
    /// `commit_turn` needs this database every turn (`tracked_paths`, then `commit`).
    /// Constructing a fresh `FileSnapshots` per turn gave each instance its own
    /// `OnceLock`, so the handle died at the end of the turn and the next turn paid a
    /// full redb open: measured 10.06 ms cold vs 0.19 ms with the handle kept alive —
    /// 9.9 ms of a 10.0 ms turn spent reopening a file it had just closed.
    ///
    /// `None` for in-memory sessions, which have no session directory.
    file_snapshots: Option<crate::file_snapshots::FileSnapshots>,
    /// What the last snapshot commit stored, so the next one only has to store
    /// the messages that changed (see `SnapshotStore::snapshot_reusing`). Purely
    /// an optimisation: an empty or stale value costs a full store, never a
    /// wrong snapshot, because every reused entry is re-verified by hash.
    snapshot_chunks: SnapshotChunks,
    turn: u64,
    /// Snapshot turn at which each user instruction began, oldest first.
    ///
    /// `turn` counts model round trips, not instructions — `commit_turn` runs once
    /// per assistant message, so one user prompt spans dozens of turns (measured on
    /// a real session: 2372 turns for 32 instructions, ~74 each). "Rewind ten
    /// instructions" therefore cannot be turn arithmetic; it needs one marker per
    /// instruction. This records the turn each instruction's snapshot lands on, so
    /// the horizon is an index into this list rather than a subtraction.
    instruction_turns: Vec<u64>,
    created_ms: u64,
    first_prompt: String,
    /// Audit rows pushed since the last turn commit, in push order.
    ///
    /// `push` buffers here instead of writing each message to redb, so a turn
    /// costs one durable commit rather than one per message. `commit_turn`
    /// flushes the batch; anything that must be durable *before* a turn ends
    /// (rewind, close, compaction) flushes it too.
    pending_audit: Vec<(String, u64, Message)>,
    /// Whether this turn's discovery metadata already went out with its audit rows.
    ///
    /// `flush_audit` batches (modified_ms, first_prompt) into the same transaction as
    /// the rows, so `commit_turn`'s separate `touch` was a second durable write of
    /// identical bytes — one avoidable fsync per turn. This flag records that the
    /// metadata is current, so only a turn that skipped the batch still touches.
    touched_this_turn: bool,
    /// Whether the snapshot for the instruction now in flight has been written.
    ///
    /// A snapshot is what `/rewind` offers, so there must be one per *user
    /// instruction*, not per model round trip. `commit_turn` runs after every
    /// assistant message in the tool loop (measured: 2372 turns for 32
    /// instructions, ~74 each), so writing here made the rewind menu a list of
    /// AI steps inside one request. Instead the intermediate turns only flush the
    /// audit trail; the snapshot is written once, when the instruction ends.
    instruction_snapshot_written: bool,
    /// Cumulative usage across the whole session (incl. compaction calls).
    total_usage: Usage,
    /// Host-side problems the *model* has to know about (skipped checkpoint
    /// paths). Injected into the context as a `<feather-runtime-diagnostic>`
    /// user message on the next turn.
    runtime_diagnostics: Vec<String>,
    /// Repair bookkeeping the *user* has to know about. Never enters the model
    /// context: a repaired call/result pairing is not something to instruct a
    /// model about, it is a notice that the session was healed.
    notes: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("snapshot: {0}")]
    Snapshot(#[from] crate::snapshot::SnapshotError),
    #[error("session store: {0}")]
    Store(#[from] session_store::SessionStoreError),
    #[error("catalog: {0}")]
    Catalog(String),
    #[error("git checkpoint: {0}")]
    Git(String),
}

/// How stale the discovery catalog's `modified_ms` may get before a turn
/// rewrites it.
///
/// The catalog orders sessions by "recently active" for the picker; a minute of
/// staleness does not change which session a user picks, while a durable write
/// per turn costs 18 ms of a 45 ms `commit_turn`. Sessions that can be
/// discovered at all come from `list_sessions`, which re-registers any row whose
/// directory still exists, so this value trades freshness — never existence.
const CATALOG_REFRESH_MS: u64 = 60_000;
/// How many user instructions `/rewind` can reach back.
///
/// Instructions, not snapshot turns. One instruction spans dozens of turns because
/// `commit_turn` runs after every assistant message in the tool loop — a real
/// session measured 2372 turns for 32 instructions, so a ten-*turn* horizon covered
/// well under a single instruction. Ten instructions is the stated requirement:
/// enough to undo a wrong direction.
pub const REWIND_HORIZON_INSTRUCTIONS: usize = 10;
/// One-line note for a repaired context. It rides [`Session::notes`], which is
/// flushed to the UI as a Notice on the next committed turn — user-visible,
/// never fed back to the model — so a repaired session is not silently
/// rewritten.
fn repaired_context_diagnostic(changed: usize, source: &str) -> String {
    format!(
        "context repaired ({source}): {changed} tool message(s) re-paired so the next request is \
         accepted; the raw transcript keeps everything"
    )
}

impl Session {
    /// Create a fresh session under `<feather_home>/sessions/`.
    pub fn new(feather_home: &Path, cwd: &Path) -> Result<Self, SessionError> {
        let id = crate::provider::gen_id("s");
        let dir = feather_home.join("sessions").join(&id);
        std::fs::create_dir_all(&dir)?;
        let snapshot_dir = dir.join("snapshots");
        let snapshots = SnapshotStore::open(&snapshot_dir)?;
        let store = SessionStore::open(&dir)?;
        let now = crate::message::now_millis();
        let meta = SessionMeta {
            id: id.clone(),
            cwd: cwd.to_path_buf(),
            created_ms: now,
            modified_ms: now,
            first_prompt: String::new(),
        };
        store.write_meta(&meta)?;
        let session = Self {
            // Built from a clone of `dir` because `dir` is moved into the struct
            // below; the instance holds the same path either way.
            file_snapshots: Some(crate::file_snapshots::FileSnapshots::new(&dir)),
            id,
            cwd: cwd.to_path_buf(),
            dir,
            home: feather_home.to_path_buf(),
            catalog: std::sync::Mutex::new(None),
            catalog_written_ms: std::sync::atomic::AtomicU64::new(0),
            store: Some(store),
            child_store: None,
            child_seq: 0,
            messages: std::sync::Arc::new(Vec::new()),
            context_tokens: 16,
            context_tokens_without_thinking: 16,
            history_hash: crate::message::fnv1a(b"feather-history-v1"),
            message_hashes: Vec::new(),
            prefix_tokens: vec![16],
            checkpoints: Some(crate::checkpoint_worker::CheckpointWorker::start()),
            snapshots: Some(snapshots),
            snapshot_chunks: SnapshotChunks::default(),
            instruction_turns: Vec::new(),
            turn: 0,
            created_ms: now,
            first_prompt: String::new(),
            pending_audit: Vec::new(),
            touched_this_turn: false,
            // A fresh session has no instruction in flight, so the first one that
            // arrives still owes its snapshot.
            instruction_snapshot_written: true,
            total_usage: Usage::default(),
            runtime_diagnostics: Vec::new(),
            notes: Vec::new(),
        };
        session.register_catalog()?;
        Ok(session)
    }

    /// In-memory child session: no session redb or snapshot files are created.
    /// Each pushed message streams to the supplied parent-owned child redb store.
    pub fn child(
        cwd: &Path,
        id: String,
        store: std::sync::Arc<crate::substore::SubagentStore>,
    ) -> Self {
        let mut session = Self::memory(cwd, id.clone());
        session.child_store = Some((store, id));
        session
    }
    pub fn memory(cwd: &Path, id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            cwd: cwd.to_path_buf(),
            dir: PathBuf::new(),
            home: PathBuf::new(),
            catalog: std::sync::Mutex::new(None),
            catalog_written_ms: std::sync::atomic::AtomicU64::new(0),
            store: None,
            child_store: None,
            child_seq: 0,
            messages: std::sync::Arc::new(Vec::new()),
            context_tokens: 16,
            context_tokens_without_thinking: 16,
            history_hash: crate::message::fnv1a(b"feather-history-v1"),
            message_hashes: Vec::new(),
            prefix_tokens: vec![16],
            checkpoints: None,
            snapshots: None,
            file_snapshots: None,
            snapshot_chunks: SnapshotChunks::default(),
            instruction_turns: Vec::new(),
            turn: 0,
            created_ms: crate::message::now_millis(),
            first_prompt: String::new(),
            pending_audit: Vec::new(),
            touched_this_turn: false,
            instruction_snapshot_written: true,
            total_usage: Usage::default(),
            runtime_diagnostics: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Reopen the most recent session for `cwd` (used by `/resume`).
    pub fn resume_latest(feather_home: &Path, cwd: &Path) -> Result<Option<Self>, SessionError> {
        for info in crate::session_catalog::list_sessions(feather_home, cwd)? {
            match Self::open(&info.dir, feather_home) {
                Ok(session) => return Ok(Some(session)),
                Err(e) => {
                    // silently skipping a broken newer session would resume an
                    // OLDER one with no explanation
                    eprintln!("feather: skipping session {}: {e}", info.dir.display());
                }
            }
        }
        Ok(None)
    }

    /// Open an existing session directory, migrating a legacy `session.jsonl`
    /// first (atomic + verified; the JSONL is only retired afterwards).
    pub fn open(dir: &Path, feather_home: &Path) -> Result<Self, SessionError> {
        session_store::import_legacy(dir)?;
        let store = SessionStore::open(dir)?;
        let meta = match store.read_meta()? {
            Some(m) => m,
            None => {
                // A store created outside `Session::new` (or by a crash before
                // the metadata txn): synthesize identity from the directory.
                let id = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let now = crate::message::now_millis();
                let m = SessionMeta {
                    id,
                    cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                    created_ms: now,
                    modified_ms: now,
                    first_prompt: String::new(),
                };
                store.write_meta(&m)?;
                m
            }
        };
        let id = meta.id.clone();
        let cwd = if meta.cwd.as_os_str().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            meta.cwd.clone()
        };
        let first_prompt = if meta.first_prompt.is_empty() {
            let page = store.raw_page_before(Some(64), 64, 256 * 1024)?;
            session_store::first_prompt_from(page.entries.iter().map(|e| &e.message))
        } else {
            meta.first_prompt.clone()
        };

        let snapshots = SnapshotStore::open(&dir.join("snapshots"))?;
        let turn = snapshots.current_turn()?;
        // Rebuild the linear list from the durable current snapshot when
        // available (crash-resume: the tail after the snapshot is discarded).
        let mut messages = if turn > 0 {
            match snapshots.load(turn) {
                Ok(m) => m,
                Err(e) => {
                    // silent fallback would resurrect turns that compaction
                    // or /rewind already discarded — at least make it visible
                    eprintln!(
                        "feather: snapshot load failed for turn {turn} ({e}); \
                         falling back to raw history replay"
                    );
                    store.raw_messages()?
                }
            }
        } else {
            Vec::new()
        };
        // A snapshot written by a build whose compaction cut between a tool
        // call and its result reopens every request as a 400 (a `tool` message
        // with no `tool_calls` assistant before it). Repair on load, once, so
        // the session is usable instead of bricked.
        let mut notes = Vec::new();
        let repaired = crate::compaction::repair_tool_pairs(&mut messages);
        // Instruction boundaries are persisted in the snapshot store (see
        // `SnapshotStore::instruction_turns`), so a resumed session keeps exactly the
        // window it had instead of guessing one from message roles.
        let instruction_turns = snapshots.instruction_turns().unwrap_or_default();
        if repaired > 0 {
            notes.push(repaired_context_diagnostic(repaired, "resume"));
        }
        let mut total_usage = Usage::default();
        for m in &messages {
            if let Some(u) = m.usage {
                total_usage = add_usage(total_usage, u);
            }
        }
        let mut session = Self {
            file_snapshots: Some(crate::file_snapshots::FileSnapshots::new(dir)),
            id,
            cwd,
            dir: dir.to_path_buf(),
            home: feather_home.to_path_buf(),
            catalog: std::sync::Mutex::new(None),
            catalog_written_ms: std::sync::atomic::AtomicU64::new(0),
            store: Some(store),
            child_store: None,
            child_seq: 0,
            context_tokens: 16,
            context_tokens_without_thinking: 16,
            message_hashes: Vec::new(),
            prefix_tokens: Vec::new(),
            history_hash: crate::message::fnv1a(b"feather-history-v1"),
            messages: std::sync::Arc::new(messages),
            checkpoints: Some(crate::checkpoint_worker::CheckpointWorker::start()),
            snapshots: Some(snapshots),
            snapshot_chunks: SnapshotChunks::default(),
            instruction_turns,
            turn,
            created_ms: meta.created_ms,
            first_prompt,
            pending_audit: Vec::new(),
            touched_this_turn: false,
            // A resume lands on a committed instruction boundary, so nothing is owed
            // until the next prompt arrives.
            instruction_snapshot_written: true,
            total_usage,
            runtime_diagnostics: Vec::new(),
            notes,
        };
        session.refresh_context_metrics();
        session.register_catalog()?;
        Ok(session)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Absolute path of the session's redb storage (`<dir>/session.redb`), the
    /// value the RPC/GUI surface as `sessionFile`. `None` for memory sessions.
    pub fn session_file(&self) -> Option<&Path> {
        self.store.as_ref().map(SessionStore::path)
    }

    pub fn turn(&self) -> u64 {
        self.turn
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Immutable request context: one Arc increment, no deep history clone.
    /// Requests must be dropped before pushing to keep the copy-on-write path
    /// unique; external snapshots remain valid if a caller retains a handle.
    pub fn shared_messages(&self) -> std::sync::Arc<Vec<Message>> {
        std::sync::Arc::clone(&self.messages)
    }
    /// Running estimate of the linear context, reasoning included. Kept up to
    /// date by `push`/`refresh_context_metrics`, so reading it is free.
    pub fn context_tokens(&self) -> u64 {
        self.context_tokens
    }

    /// The same estimate with reasoning blocks excluded. `push` maintains
    /// both so the request estimate can pick the right one without rescanning
    /// the history every time the API changes.
    pub fn context_tokens_without_thinking(&self) -> u64 {
        self.context_tokens_without_thinking
    }
    pub fn history_hash(&self) -> u64 {
        self.history_hash
    }
    pub fn message_hashes(&self) -> &[u64] {
        &self.message_hashes
    }
    pub fn prefix_tokens(&self) -> &[u64] {
        &self.prefix_tokens
    }
    fn refresh_context_metrics(&mut self) {
        self.context_tokens = 16;
        self.context_tokens_without_thinking = 16;
        self.history_hash = crate::message::fnv1a(b"feather-history-v1");
        self.message_hashes.clear();
        self.prefix_tokens.clear();
        self.prefix_tokens.push(16);
        for message in self.messages.iter() {
            let hash =
                crate::message::json_hash(message).expect("Message serialization is infallible");
            self.context_tokens += crate::tokenizer::estimate_message_tokens(message);
            self.context_tokens_without_thinking +=
                crate::tokenizer::estimate_message_tokens_without_thinking(message);
            self.history_hash = self.history_hash.rotate_left(1) ^ hash;
            self.message_hashes.push(hash);
            self.prefix_tokens.push(self.context_tokens);
        }
    }

    pub fn snapshots(&self) -> Option<&SnapshotStore> {
        self.snapshots.as_ref()
    }

    pub fn total_usage(&self) -> Usage {
        self.total_usage
    }

    /// Independent read handle for UI audit paging. It shares the existing
    /// redb database and never waits for the Agent mutex during a live run.
    pub fn transcript_store(&self) -> Option<SessionStore> {
        self.store.clone()
    }

    /// Raw audit history (every pushed message, pre-compaction originals
    /// included). Replaces reading the old JSONL transcript.
    pub fn raw_messages(&self) -> Result<Vec<Message>, SessionError> {
        self.raw_entries().map(|entries| {
            entries
                .into_iter()
                .map(|entry| entry.message)
                .collect::<Vec<_>>()
        })
    }

    /// Raw audit history with entry ids/timestamps, in push order.
    ///
    /// Includes rows still buffered for the current turn, so a reader never
    /// sees a truncated audit just because the turn has not committed yet.
    pub fn raw_entries(&self) -> Result<Vec<RawEntry>, SessionError> {
        let mut entries = match self.store.as_ref() {
            Some(s) => s.raw_entries()?,
            None => Vec::new(),
        };
        // Buffered rows are contiguous with what is on disk: `push` assigns ids
        // in order and a commit writes the whole buffer.
        let base = entries.last().map(|e| e.seq + 1).unwrap_or(0);
        for (offset, (id, timestamp, message)) in self.pending_audit.iter().enumerate() {
            entries.push(RawEntry {
                seq: base + offset as u64,
                id: id.clone(),
                timestamp: *timestamp,
                message: message.clone(),
            });
        }
        Ok(entries)
    }

    /// Newest page of the raw audit, *including* rows buffered for the current
    /// uncommitted turn.
    ///
    /// [`SessionStore::raw_page_before`] reads redb directly, and `push` only
    /// buffers rows in `pending_audit` until `commit_turn`. A frontend that
    /// rebuilt its transcript from the store mid-turn therefore saw a history
    /// that stopped at the previous commit and dropped the live turn — the model
    /// kept working on a context the screen no longer showed.
    ///
    /// This mirrors `raw_page_before`'s contract exactly (`before` is the
    /// exclusive cursor, `entries` ascend by `seq`, `next_before` stops on
    /// `None`) but sources the newest rows from the buffer first, so a rebuild
    /// at any point in a run loses nothing.
    pub fn raw_tail_page(
        &self,
        before: Option<u64>,
        limit: usize,
        max_bytes: usize,
    ) -> Result<RawPage, SessionError> {
        let limit = limit.clamp(1, crate::session_store::RAW_PAGE_MAX_ROWS);
        // Buffered rows are contiguous with the store: `push` assigns ids in
        // order and a commit writes the whole buffer, so the store's row count
        // is exactly the first buffered seq.
        // Newest rows first: the buffer always sits *after* every stored row.
        let mut collected: Vec<RawEntry> = Vec::new();
        let mut store_older_remain = false;
        match self.store.as_ref() {
            Some(store) => {
                let base = store.raw_len()? as u64;
                for (offset, (id, timestamp, message)) in self.pending_audit.iter().enumerate() {
                    let seq = base + offset as u64;
                    if before.is_some_and(|cut| seq >= cut) {
                        continue;
                    }
                    collected.push(RawEntry {
                        seq,
                        id: id.clone(),
                        timestamp: *timestamp,
                        message: message.clone(),
                    });
                }
                // Fill the rest of the page from redb, newest-first, stopping at
                // whatever the buffer already covered.
                let buffered_floor = collected.first().map(|entry| entry.seq);
                if collected.len() < limit {
                    let cursor = match (before, buffered_floor) {
                        (Some(cut), Some(floor)) => Some(cut.min(floor)),
                        (Some(cut), None) => Some(cut),
                        (None, Some(floor)) => Some(floor),
                        (None, None) => None,
                    };
                    let page = store.raw_page_before(cursor, limit, max_bytes)?;
                    // The store knows whether older rows exist beyond its page.
                    // That signal must survive: a page that happens to fill
                    // exactly to `limit` would otherwise report "no history
                    // left" and strand the reader at the top of the page.
                    store_older_remain = page.next_before.is_some();
                    collected.extend(page.entries);
                }
            }
            None => {
                for (offset, message) in self.messages.iter().enumerate() {
                    let seq = offset as u64;
                    if before.is_some_and(|cut| seq >= cut) {
                        continue;
                    }
                    collected.push(RawEntry {
                        seq,
                        id: String::new(),
                        timestamp: message.timestamp,
                        message: message.clone(),
                    });
                }
            }
        }
        // Newest-first, bounded by the same row and byte budget the store uses.
        // Sizes come from one serialization pass that also produces the total.
        let mut newest_first: Vec<RawEntry> = collected;
        newest_first.sort_by_key(|entry| std::cmp::Reverse(entry.seq));
        let mut bytes = 0usize;
        let mut entries: Vec<RawEntry> = Vec::new();
        // Did the row/byte budget stop us short? That is the only correct source
        // for `next_before`; inferring it from `seq == 0` silently disabled
        // "load older" whenever the oldest row happened to be seq 0.
        let mut older_remain = store_older_remain;
        for entry in newest_first {
            if entries.len() >= limit {
                older_remain = true;
                break;
            }
            let stored = serde_json::to_vec(&entry.message).map_or(0, |v| v.len());
            if !entries.is_empty() && bytes.saturating_add(stored) > max_bytes {
                older_remain = true;
                break;
            }
            bytes = bytes.saturating_add(stored);
            entries.push(entry);
        }
        let total = match self.store.as_ref() {
            Some(store) => store.raw_len()? as u64 + self.pending_audit.len() as u64,
            None => self.messages.len() as u64,
        };
        // How many rows sit below the requested cursor. Whatever this page does
        // not take is exactly the older remainder: a row/byte cutoff and a page
        // landing precisely on `limit` look identical to the reader, so both must
        // leave the cursor set.
        let below = match before {
            Some(cut) => total.min(cut),
            None => total,
        };
        if (entries.len() as u64) < below {
            older_remain = true;
        }
        // `entries` is newest-first here; the page contract is oldest-first.
        let next_before = if older_remain {
            entries.last().map(|entry| entry.seq)
        } else {
            None
        };
        let mut entries = entries;
        entries.reverse();
        Ok(RawPage {
            before,
            entries,
            next_before,
            total,
            bytes,
        })
    }

    pub fn add_usage(&mut self, u: Usage) {
        self.total_usage = add_usage(self.total_usage, u);
    }

    pub fn take_runtime_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(&mut self.runtime_diagnostics)
    }
    /// User-facing notes (currently: a repaired context). Never injected into
    /// the model context — see [`Session::runtime_diagnostics`] for the
    /// provider-visible channel.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }
    /// Append a message to the linear list and the raw redb audit history.
    pub fn push(&mut self, msg: Message) -> Result<(), SessionError> {
        let message_hash = crate::message::json_hash(&msg)?;
        // A new user instruction opens a new rewind window. A tool result is also
        // User-role, so `tool_call_id` is what distinguishes them; a compaction
        // summary arrives as a User message but is not something the user asked for.
        let starts_instruction = msg.role == crate::message::Role::User
            && msg.tool_call_id.is_none()
            && !crate::compaction::is_compaction_summary(&msg.text())
            && !msg.text().starts_with("<feather-runtime-diagnostic>");
        if starts_instruction {
            // The snapshot describing this instruction is written when the
            // instruction *ends*, not when it starts — until then the rewind
            // entry does not exist, so record only that one is owed. The turn it
            // lands on is recorded by `commit_instruction`.
            self.instruction_snapshot_written = false;
        }
        if let Some((store, id)) = &self.child_store {
            store
                .push_message(id, self.child_seq, &msg)
                .map_err(|e| SessionError::Catalog(e.to_string()))?;
        }
        if self.store.is_some() {
            let is_first_prompt =
                self.first_prompt.is_empty() && msg.role == crate::message::Role::User;
            let first_prompt = if is_first_prompt {
                Some(crate::session_store::first_prompt_from(std::iter::once(
                    &msg,
                )))
            } else {
                None
            };
            // Buffer the audit row; `commit_turn` writes the turn's rows in one
            // transaction. The first prompt is recorded in memory so discovery
            // can see it before the turn commits.
            self.pending_audit
                .push((crate::provider::gen_id("e"), msg.timestamp, msg.clone()));
            if let Some(first_prompt) = first_prompt {
                self.first_prompt = first_prompt;
            }
            if is_first_prompt {
                // Make the prompt visible to discovery immediately, before the
                // first turn commits.
                self.register_catalog()?;
            }
        }
        self.child_seq += 1;
        self.context_tokens += crate::tokenizer::estimate_message_tokens(&msg);
        self.context_tokens_without_thinking +=
            crate::tokenizer::estimate_message_tokens_without_thinking(&msg);
        self.history_hash = self.history_hash.rotate_left(1) ^ message_hash;
        self.message_hashes.push(message_hash);
        self.prefix_tokens.push(self.context_tokens);
        std::sync::Arc::make_mut(&mut self.messages).push(msg);
        Ok(())
    }

    /// Write buffered audit rows to redb in a single transaction.
    ///
    /// Safe to call at any point: it is a no-op when nothing is buffered, so a
    /// rewind or close can flush defensively without paying for an empty
    /// commit.
    pub fn flush_audit(&mut self) -> Result<(), SessionError> {
        if self.pending_audit.is_empty() {
            return Ok(());
        }
        let Some(store) = self.store.as_ref() else {
            // In-memory session: the audit trail lives in `messages` only.
            self.pending_audit.clear();
            return Ok(());
        };
        let rows = std::mem::take(&mut self.pending_audit);
        let touch = (crate::message::now_millis(), self.first_prompt.clone());
        store
            .append_raw_batch(rows, Some((touch.0, touch.1.as_str())))
            .map_err(|e| SessionError::Catalog(e.to_string()))?;
        // The batch carried (modified_ms, first_prompt), so `commit_turn` need not
        // write them again. This is the whole point of batching them here.
        self.touched_this_turn = true;
        Ok(())
    }
    /// Commit the current message list as a snapshot for the given turn and
    /// Advance the model round trip and make everything it produced durable.
    ///
    /// This runs after every assistant message in the tool loop, so it must stay
    /// cheap and must not create a rewind entry: an entry per round trip turns the
    /// `/rewind` menu into a list of AI steps inside one user request. The snapshot
    /// itself is written by [`Session::commit_instruction`] when the user request
    /// that owns these turns is finished.
    pub fn commit_turn(&mut self) -> Result<u64, SessionError> {
        self.commit_turn_inner(false)
    }
    /// Finish the user request in flight: write its snapshot, then advance.
    ///
    /// This is the unit `/rewind` offers. Called once per user instruction instead
    /// of once per round trip, so a request that took forty tool calls contributes
    /// one rewind entry rather than forty.
    ///
    /// The raw audit is flushed either way — it is the record of what happened, and
    /// a mid-instruction crash must not lose it. Only the snapshot is deferred,
    /// because a snapshot of a half-finished instruction is exactly the
    /// mid-loop rewind target this exists to avoid.
    pub fn commit_instruction(&mut self) -> Result<u64, SessionError> {
        self.commit_turn_inner(true)
    }
    /// Make a mid-request context rewrite (compaction) durable without ending
    /// the request.
    ///
    /// The fold has to reach the snapshot store at once: crash-resume reloads
    /// `current_turn`, and the snapshot before the fold still carries every
    /// message the summary just replaced. But this is *not* the request's
    /// rewind entry, and writing it through `commit_instruction` is what broke
    /// a real session: it marked the request's snapshot as written, so the
    /// end of the request wrote nothing and `current_turn` stayed frozen at
    /// the fold. Reopening a day later restored the context as it stood
    /// mid-request — everything done after the fold was invisible to the
    /// model. It saw a task list claiming the follow-up chapters were revised,
    /// no history of that work, and went back to redo a request that had
    /// already been answered.
    ///
    /// So: write the snapshot and move the durable pointer, but record no
    /// rewind boundary and do not mark the request's snapshot as written.
    pub fn commit_folded_context(&mut self) -> Result<u64, SessionError> {
        if self.snapshots.is_none() {
            return Ok(self.turn);
        }
        // Same key rule as an instruction commit: a turn that already produced
        // round trips owns the current number, otherwise the fold needs the next.
        let last_instruction_turn = self.instruction_turns.last().copied().unwrap_or(0);
        let next_turn = if self.turn > last_instruction_turn {
            self.turn
        } else {
            self.turn + 1
        };
        self.flush_audit()?;
        self.write_snapshot(next_turn)?;
        self.turn = next_turn;
        Ok(self.turn)
    }
    fn write_snapshot(&mut self, next_turn: u64) -> Result<(), SessionError> {
        // Reuse the chunk keys the previous snapshot already stored for the
        // unchanged prefix. `message_hashes` is maintained incrementally by
        // `push`, so this costs one hash comparison per message instead of a
        // full re-serialization of the conversation.
        let stored = self.snapshots.as_ref().unwrap().snapshot_reusing(
            next_turn,
            &self.messages,
            &self.message_hashes,
            &self.snapshot_chunks,
        )?;
        self.snapshot_chunks = stored.chunks;
        Ok(())
    }
    fn commit_turn_inner(&mut self, ends_instruction: bool) -> Result<u64, SessionError> {
        // An instruction commit does not add a model round trip, so it normally writes
        // its snapshot on the turn the last round trip already advanced to — bumping it
        // again would leave a turn number no request corresponds to.
        //
        // The exception is a session that finished an instruction without any round
        // trip in between (a caller driving `commit_instruction` directly, or a run whose
        // turns were all folded into one). There the current turn is already the previous
        // instruction's snapshot key, so writing again would silently overwrite it and
        // lose a rewind entry. In that case — and only that case — advance.
        let next_turn = if ends_instruction {
            let last_instruction_turn = self.instruction_turns.last().copied().unwrap_or(0);
            if self.turn > last_instruction_turn {
                self.turn
            } else {
                self.turn + 1
            }
        } else {
            self.turn + 1
        };
        if self.snapshots.is_none() {
            self.turn = next_turn;
            return Ok(self.turn);
        }
        // Write this turn's audit rows in one durable commit. Doing it here
        // (rather than per message in `push`) is what makes a turn cost one
        // fsync instead of one per message; the rows are only needed once the
        // turn is finished anyway.
        self.flush_audit()?;
        // Working-directory checkpoints are best-effort diagnostics now: a git
        // index/path failure must not abort the prompt or prevent the durable
        // message snapshot from advancing. Rewind still has file_snapshots for
        // anchor-tool edits; git remains an auxiliary workspace restore path.
        let (_, writes) = crate::compaction::file_ops(&self.messages);
        // The handle lives on the session, not on this turn. Building a fresh
        // `FileSnapshots` here gave every turn its own `OnceLock`, so the handle died
        // with the turn and the next one reopened the database: 10.06 ms cold vs
        // 0.19 ms warm, measured. `tracked_paths` and `commit` now share one handle
        // for the session's whole life.
        let file_snapshots = self
            .file_snapshots
            .clone()
            .ok_or_else(|| SessionError::Catalog("session has no checkpoint directory".into()))?;
        let owned = file_snapshots.tracked_paths().unwrap_or_default();
        let mut files = writes
            .into_iter()
            .filter(|file| {
                let raw = crate::workspace_path::normalize_input(Path::new(file));
                let full = if raw.is_absolute() {
                    raw
                } else {
                    self.cwd.join(raw)
                };
                !owned.iter().any(|path| {
                    crate::workspace_path::comparison_key(path)
                        == crate::workspace_path::comparison_key(&full)
                })
            })
            .collect::<Vec<_>>();
        for tracker in ["TODO.md", "README.md"] {
            if !files.iter().any(|f| f == tracker) {
                files.push(tracker.to_string());
            }
        }
        // Validate paths on this thread, spawn git on the worker.
        //
        // The split matters for correctness, not just speed: `precheck` is
        // pure filesystem work and produces the "skipped this path"
        // diagnostics the model must see on *this* turn, so it has to run
        // before the snapshot is written. The git half (check-ignore, add,
        // write-tree, commit-tree, update-ref) is what costs ~80ms and buys
        // nothing until a rewind, so it goes to the worker.
        let checkpoints = crate::gitckpt::GitCheckpoints::open(&self.cwd);
        let prepared = checkpoints.precheck(&self.dir, &files);
        let (accepted, path_diagnostics) = match prepared {
            Some((accepted, diagnostics)) => (accepted, diagnostics),
            None => (files, Vec::new()),
        };
        self.runtime_diagnostics.extend(path_diagnostics);
        if let Some(worker) = self.checkpoints.as_ref() {
            worker.submit_windowed(
                next_turn,
                self.rewind_floor(),
                &self.cwd,
                &self.dir,
                accepted,
            );
        }
        // Collect outcomes from earlier turns. A failure is reported once, on
        // the turn that follows it.
        if let Some(worker) = self.checkpoints.as_ref() {
            for outcome in worker.drain() {
                if let Some(error) = outcome.error {
                    self.runtime_diagnostics.push(format!(
                        "workspace checkpoint skipped; durable session snapshot continued: {error}"
                    ));
                }
                self.runtime_diagnostics.extend(outcome.diagnostics);
            }
        }
        if !self.runtime_diagnostics.is_empty() {
            // Diagnostic is provider-visible data, not a user instruction. Keep
            // it in the same durable snapshot so reopen cannot lose the reason
            // a checkpoint/path was skipped. Tool errors already persist as
            // ToolResult; internal host errors need this explicit bridge.
            let diagnostics = self
                .runtime_diagnostics
                .iter()
                .take(16)
                .map(|d| d.chars().take(1200).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            let text=format!("<feather-runtime-diagnostic>\n{diagnostics}\nSome checkpoint paths or operations were skipped (see reasons above). Continue with an allowed alternative; do not retry the same illegal operation.\n</feather-runtime-diagnostic>");
            let duplicate = self.messages.last().is_some_and(|m| m.text_cow() == text);
            if !duplicate {
                self.push(Message::user_text(text))?;
            }
        }
        file_snapshots.commit(next_turn)?;
        // Same window as the message snapshots, in the same unit: a file version from
        // before the oldest kept instruction can no longer be restored, so it is only
        // disk. Derived from the same list so the two cannot drift apart.
        let file_floor = self.rewind_floor();
        if file_floor > 0 {
            // Best-effort: a fat checkpoint file is a maintenance problem, and the
            // turn is already durable by this point.
            let _ = file_snapshots.prune_before(file_floor);
        }
        // The snapshot is the rewind entry, so it is written only when the user
        // request ends. A mid-instruction turn still advances `turn` and flushes the
        // audit above, so nothing in flight is lost — there is simply no rewind
        // target inside a request the user is still waiting on.
        //
        // `turn` still counts round trips even though snapshots are sparse: the file
        // versions and git checkpoints are keyed by the same counter, and restoring
        // "the state before instruction N" needs the turn the instruction ended on,
        // which is recorded in `instruction_turns`.
        // An instruction that never pushed a user message has nothing to rewind to,
        // so `run()` on a bare session cannot manufacture a boundary.
        if ends_instruction && !self.instruction_snapshot_written {
            self.write_snapshot(next_turn)?;
            // This instruction now has a rewind entry, and it landed on `next_turn`.
            self.instruction_turns.push(next_turn);
            self.instruction_snapshot_written = true;
            if let Some(store) = self.snapshots.as_ref() {
                if let Err(e) = store.set_instruction_turns(&self.instruction_turns) {
                    self.notes
                        .push(format!("rewind window not saved for the next resume ({e})"));
                }
            }
        }
        self.turn = next_turn;
        // `flush_audit` above already carried (modified_ms, first_prompt) in the same
        // transaction as this turn's rows, so the common path needs nothing more.
        // Only a turn with no queued rows skipped that write, and discovery freshness
        // still has to advance for it — one durable commit, not two.
        if self.touched_this_turn == false {
            if let Some(store) = self.store.as_ref() {
                store.touch(crate::message::now_millis(), &self.first_prompt)?;
            }
        }
        self.touched_this_turn = false;
        self.prune_rewind_history();
        // Only refresh the catalog when this turn moved the session's
        // "recently active" position by a meaningful amount. The first prompt
        // already registered the session (so it is discoverable mid-turn), and
        // `list_sessions` rebuilds any missing row from disk, so a per-turn
        // durable commit was buying ordering freshness at 18 ms a turn
        // (45 ms -> 27 ms with the write removed, measured by `feather-bench`).
        self.register_catalog_if(|previous, now| {
            previous == 0 || now.saturating_sub(previous) >= CATALOG_REFRESH_MS
        })?;
        Ok(self.turn)
    }

    /// Oldest snapshot turn the rewind window may restore to, or `0` when unbounded.
    ///
    /// One helper so the three stores that prune cannot disagree about the window.
    /// `0` means "nothing to prune yet", which every pruning path treats as a no-op.
    fn rewind_floor(&self) -> u64 {
        if self.instruction_turns.len() <= REWIND_HORIZON_INSTRUCTIONS {
            return 0;
        }
        self.instruction_turns[self.instruction_turns.len() - REWIND_HORIZON_INSTRUCTIONS]
    }

    /// Bound `/rewind` to the last [`REWIND_HORIZON_INSTRUCTIONS`] instructions.
    ///
    /// The unit is a user instruction, not a snapshot turn. `commit_turn` runs after
    /// every assistant message in the tool loop, so one instruction spans dozens of
    /// turns — measured on a real session, 2372 turns for 32 instructions (~74 each).
    /// Bounding `turn` directly therefore kept well under one instruction's worth of
    /// history, which is why this works from `instruction_turns` instead.
    ///
    /// The cut is the first snapshot at or after the *eleventh*-newest instruction,
    /// so everything back to the start of the tenth-newest instruction survives and
    /// a rewind to it lands on a real instruction boundary rather than mid-loop.
    ///
    /// Every snapshot stores the full message list, so this is what keeps a session
    /// from holding one copy of its conversation per round trip. Failures are notes,
    /// not errors: the turn is already durably committed and a fat file is a
    /// maintenance problem, not a broken session.
    fn prune_rewind_history(&mut self) {
        let keep_from_turn = self.rewind_floor();
        if keep_from_turn == 0 {
            return;
        }
        let keep_from_index = self.instruction_turns.len() - REWIND_HORIZON_INSTRUCTIONS;
        // Drop the instruction records that fell out of the window so this list does
        // not grow for the life of the session either.
        self.instruction_turns.drain(..keep_from_index);
        // Persist the trimmed list so a reopen sees the same window. Failure is not
        // fatal — it only costs the horizon on the next resume — so it is a note.
        if let Some(store) = self.snapshots.as_ref() {
            if let Err(e) = store.set_instruction_turns(&self.instruction_turns) {
                self.notes
                    .push(format!("rewind window not saved for the next resume ({e})"));
            }
        }
        let pruned = match self.snapshots.as_ref() {
            Some(store) => match store.prune_before(keep_from_turn) {
                Ok(0) => return,
                Ok(n) => n,
                Err(e) => {
                    self.notes.push(format!(
                        "rewind history not pruned ({e}); the session still works, \
                         its snapshot file is just larger than it needs to be"
                    ));
                    return;
                }
            },
            None => return,
        };
        // Compaction needs a unique handle, so this session drops its own first.
        // Another clone may still hold one — the GUI's `/rewind` menu keeps a
        // store for the whole session so it can label turns without the agent
        // lock — and then compaction reports `TransactionInProgress` and the
        // reopen below fails with "Database already open. Cannot acquire lock.".
        // Dropping the store in that case disabled rewind for the rest of the
        // session ("rewind history is unavailable until this session is
        // reopened"), which is far worse than a file that stays fat: pruning
        // has already removed the rows, so only the disk footprint suffers.
        // Keep the old handle and skip the shrink instead.
        let previous = self.snapshots.take();
        let Some(previous) = previous else { return };
        let path = previous.path().to_path_buf();
        let compacted = crate::snapshot::SnapshotStore::compact_file(&path);
        match crate::snapshot::SnapshotStore::open(path.parent().unwrap_or(&path)) {
            Ok(store) => self.snapshots = Some(store),
            Err(e) => {
                // The reopen failed because a clone still holds the file. The
                // store we already had is valid — it may even be the same
                // handle the cache would have returned — so keep using it.
                self.notes.push(format!(
                    "dropped {pruned} old rewind snapshots but could not reopen the \
                     snapshot file to shrink it ({e}); rewind still works"
                ));
                self.snapshots = Some(previous);
                return;
            }
        }
        if let Err(e) = compacted {
            self.notes.push(format!(
                "dropped {pruned} old rewind snapshots but could not shrink the file ({e})"
            ));
        }
    }

    /// Restore the message list from `turn` AND the working directory from
    /// that turn's git checkpoint (managed repos get an exact tree restore;
    /// pre-existing repos get content restore only). Raw audit history keeps
    /// every message.
    pub fn rewind_to(&mut self, turn: u64) -> Result<Vec<Message>, SessionError> {
        // Nothing buffered may be lost or reordered by the rewind: the audit
        // trail is a record of what actually happened, independent of which
        // context the session continues from.
        self.flush_audit()?;
        let Some(snapshots) = self.snapshots.as_ref() else {
            return Err(SessionError::Snapshot(
                crate::snapshot::SnapshotError::Table(
                    "memory session has no rewind snapshots".into(),
                ),
            ));
        };
        let msgs = snapshots.load(turn)?;
        // Drain the whole queue, not just this turn.
        //
        // Turns checkpoint in order, so a checkpoint for turn 2 can still be
        // running when we rewind to turn 1. Restoring the workspace underneath
        // an in-flight checkpoint would race the files *and* contend for the
        // turn-map database, so wait for everything queued.
        if let Some(worker) = self.checkpoints.as_ref() {
            worker.flush();
        }
        let workspace = crate::gitckpt::GitCheckpoints::open(&self.cwd);
        let file_store = crate::file_snapshots::FileSnapshots::new(&self.dir);
        let excluded = file_store.tracked_paths().unwrap_or_default();
        crate::file_snapshots::FileSnapshots::new(&self.dir).restore_with(turn, || {
            if workspace.has_checkpoint(turn, &self.dir) {
                workspace.restore_excluding(turn, &self.dir, &excluded)
            } else {
                Ok(())
            }
        })?;
        // Durable current pointer: reopening after this rewind (with no further
        // prompt) restores `turn`, not the newest snapshot the store still
        // holds for forward history.
        snapshots.set_current(turn)?;
        // A snapshot from before the repair fix can carry a tool result whose
        // call is gone. Rewind restores the snapshot verbatim (that is its
        // contract, and `/rewind N` must show exactly what turn N held); the
        // repair runs before the next request instead — see
        // [`Session::repair_context`] and its call sites.
        let discarded = std::mem::replace(&mut self.messages, std::sync::Arc::new(msgs));
        self.refresh_context_metrics();
        self.turn = turn;
        Ok(std::sync::Arc::try_unwrap(discarded).unwrap_or_else(|shared| shared.as_ref().clone()))
    }

    pub fn latest_snapshot_turn(&self) -> Result<u64, SessionError> {
        Ok(self
            .snapshots
            .as_ref()
            .map(|s| s.latest_turn())
            .transpose()?
            .unwrap_or(self.turn))
    }

    /// Kernel-internal seam used by compaction: swap the linear list without
    /// touching the raw audit history (originals stay durable in redb).
    pub fn set_messages_for_compaction(&mut self, mut msgs: Vec<Message>) {
        // Compaction is the one place that rewrites the whole context. Install
        // it only in a shape providers accept: a kept span that opens on a tool
        // result (call summarized away) makes every later request a 400.
        let repaired = crate::compaction::repair_tool_pairs(&mut msgs);
        if repaired > 0 {
            self.notes
                .push(repaired_context_diagnostic(repaired, "compaction"));
        }
        self.messages = std::sync::Arc::new(msgs);
        // The context was rewritten, so the durable snapshot no longer describes it.
        // Marking a snapshot as owed means a caller that commits this rewrite through
        // `commit_instruction` writes the snapshot instead of skipping it because the
        // instruction that triggered compaction was already committed. The real flow
        // commits it through `commit_folded_context` (which leaves this flag alone so
        // the request still records its own rewind entry when it ends); there the flag
        // is already false because the request's user message set it.
        self.instruction_snapshot_written = false;
        self.refresh_context_metrics();
    }

    /// Record a compaction summary in the durable audit without adding it to the
    /// linear list.
    ///
    /// The summary *is* part of what happened in the session: it is why the model
    /// forgot the earlier work, and it is the only text that says what was folded
    /// away. Leaving it out of the audit meant `search_context` could not find it,
    /// a transcript reader could not explain the gap, and the summary survived a
    /// restart only through the snapshot — a store that is pruned to a rewind
    /// horizon and compacted, so the record of the fold could disappear while the
    /// fold itself stayed in force.
    ///
    /// `push` is deliberately not used: it would append to `messages` as well, and
    /// the live list is installed separately by [`Self::set_messages_for_compaction`]
    /// (which also runs `repair_tool_pairs`, and whose callers include tests that
    /// mean "replace the context" rather than "a compaction happened").
    pub fn audit_compaction_summary(&mut self, summary: Message) -> Result<(), SessionError> {
        if self.store.is_none() {
            // In-memory session: the audit exists only as `messages`, and the
            // summary is installed there by the caller.
            return Ok(());
        }
        self.pending_audit
            .push((crate::provider::gen_id("e"), summary.timestamp, summary));
        Ok(())
    }

    /// Repair tool call/result pairing on the live context. Idempotent, and a
    /// no-op that does not touch the messages when they are already valid, so
    /// callers can run it before every request.
    pub fn repair_context(&mut self, source: &str) {
        if !crate::compaction::has_broken_tool_pairs(&self.messages) {
            return;
        }
        // Only pay for the copy when there is something to repair: the live
        // history is shared with in-flight requests, and cloning it on every
        // prompt is exactly the copy-on-write this list is designed to avoid.
        let mut messages = match std::sync::Arc::try_unwrap(std::mem::replace(
            &mut self.messages,
            std::sync::Arc::new(Vec::new()),
        )) {
            Ok(owned) => owned,
            Err(shared) => shared.as_ref().clone(),
        };
        let repaired = crate::compaction::repair_tool_pairs(&mut messages);
        self.messages = std::sync::Arc::new(messages);
        if repaired > 0 {
            self.notes
                .push(repaired_context_diagnostic(repaired, source));
        }
        self.refresh_context_metrics();
    }

    /// pi's /fork: copy the whole session (raw history, snapshots) to a fresh id
    /// and continue in the copy. The original stays untouched on disk.
    pub fn fork(&self) -> Result<Self, SessionError> {
        // rebuild instead of copying: session.redb / snapshots.redb are held
        // open (locked on Windows), and a fresh store is cleaner than a copied
        // one anyway. The git checkpoint map (turn → commit) is deliberately
        // NOT carried over — the fork starts its own working-dir history.
        let home = if self.home.as_os_str().is_empty() {
            self.dir
                .parent()
                .and_then(|p| p.parent())
                .ok_or_else(|| SessionError::Io(std::io::Error::other("session dir has no home")))?
                .to_path_buf()
        } else {
            self.home.clone()
        };
        let mut s = Session::new(&home, &self.cwd)?;
        for m in self.messages() {
            s.push(m.clone())?;
        }
        s.turn = self.turn;
        s.total_usage = self.total_usage;
        s.first_prompt = self.first_prompt.clone();
        if self.turn > 0 {
            s.snapshots
                .as_ref()
                .unwrap()
                .snapshot(self.turn, &s.messages)?;
        }
        if !self.dir.as_os_str().is_empty() {
            crate::file_snapshots::FileSnapshots::new(&self.dir).fork_into(&s.dir)?;
        }
        s.register_catalog()?;
        Ok(s)
    }

    /// Refresh the discovery catalog with this session's metadata. Best-effort
    /// for memory sessions (no home).
    fn register_catalog(&self) -> Result<(), SessionError> {
        self.register_catalog_if(|_, _| true)
    }

    /// Refresh the catalog only when `should_write` agrees.
    ///
    /// `commit_turn` passes a predicate that skips writes which would not move
    /// this session's place in the "recently active" ordering by a meaningful
    /// amount. See `catalog_written_ms` for why that write is not load-bearing.
    fn register_catalog_if(
        &self,
        should_write: impl FnOnce(u64, u64) -> bool,
    ) -> Result<(), SessionError> {
        if self.home.as_os_str().is_empty() {
            return Ok(());
        }
        let modified_ms = crate::message::now_millis();
        let previous = self
            .catalog_written_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        if !should_write(previous, modified_ms) {
            return Ok(());
        }
        let meta = SessionMeta {
            id: self.id.clone(),
            cwd: self.cwd.clone(),
            created_ms: self.created_ms,
            modified_ms,
            first_prompt: self.first_prompt.clone(),
        };
        // Hold the catalog handle for the session's lifetime instead of letting
        // the free function reopen it. A reopen costs a redb startup (~6 ms) plus
        // its own durable commit; keeping the handle makes later writes cheap.
        // If another session in this process already closed the handle we simply
        // reopen it.
        // Take the cached handle out of the lock before doing anything else.
        // The guard must not be alive while the `else` arm re-locks the same
        // mutex — that is a self-deadlock, not a contention problem.
        let cached = self
            .catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(std::sync::Weak::upgrade);
        let written = match cached {
            Some(db) => crate::session_catalog::register_session_with(&db, &self.dir, &meta),
            None => {
                let db = crate::session_catalog::open_catalog_for(&self.home)?;
                *self.catalog.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(std::sync::Arc::downgrade(&db));
                crate::session_catalog::register_session_with(&db, &self.dir, &meta)
            }
        };
        if written.is_ok() {
            self.catalog_written_ms
                .store(modified_ms, std::sync::atomic::Ordering::Relaxed);
        }
        written
    }
}
impl Drop for Session {
    /// Flush any buffered audit rows on close so a session that ends
    /// mid-turn (a crash-free shutdown, a dropped agent) still records what
    /// happened. `flush_audit` is a no-op when nothing is buffered.
    fn drop(&mut self) {
        if self.pending_audit.is_empty() {
            return;
        }
        // A failure here cannot be reported: the session is going away. The
        // durable snapshot written by `commit_turn` is the crash-recovery
        // authority; the raw audit is a secondary history.
        let _ = self.flush_audit();
    }
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "feather-fork-{tag}-{}-{}",
            std::process::id(),
            crate::message::now_millis()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn fork_copies_history_and_gets_its_own_identity() {
        let home = temp("home");
        let cwd = temp("cwd");
        let mut s = Session::new(&home, &cwd).unwrap();
        s.push(Message::user_text("before fork")).unwrap();
        s.commit_turn().unwrap();

        let mut f = s.fork().unwrap();
        assert_ne!(f.id(), s.id());
        assert_eq!(f.dir().parent(), s.dir().parent());
        // the fork resumes the same context…
        assert_eq!(f.messages().len(), 1);
        assert_eq!(f.messages()[0].text(), "before fork");
        // …and continues independently
        f.push(Message::user_text("after fork")).unwrap();
        f.commit_turn().unwrap();
        assert_eq!(f.turn(), 2);
        // original untouched
        assert_eq!(s.turn(), 1);
        assert_eq!(s.messages().len(), 1);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }
}

pub fn add_usage(mut a: Usage, b: Usage) -> Usage {
    a.input += b.input;
    a.output += b.output;
    a.cache_read += b.cache_read;
    a.cache_write += b.cache_write;
    a
}

#[cfg(test)]
mod tests {
    #[test]
    fn shared_requests_and_cached_metrics_track_push_compaction_and_retention() {
        let mut session = Session::memory(Path::new("fixture"), "metrics");
        let check = |s: &Session| {
            assert_eq!(
                s.context_tokens(),
                crate::tokenizer::estimate_context_tokens(s.messages())
            );
            assert_eq!(s.history_hash(), SnapshotStore::history_hash(s.messages()));
            assert_eq!(s.message_hashes().len(), s.messages().len());
            for (index, message) in s.messages().iter().enumerate() {
                assert_eq!(
                    s.message_hashes()[index],
                    crate::message::fnv1a(&serde_json::to_vec(message).unwrap())
                );
                assert_eq!(
                    s.prefix_tokens()[index + 1],
                    crate::tokenizer::estimate_context_tokens(&s.messages()[..=index])
                );
            }
            // The second counter must always agree with an independent scan,
            // including after rewinds and compaction rewrites.
            assert_eq!(
                s.context_tokens_without_thinking(),
                crate::tokenizer::estimate_context_tokens_without_thinking(s.messages())
            );
        };
        check(&session);
        for n in 0..50 {
            session
                .push(Message::user_text(format!("{n} 羽毛 repeat")))
                .unwrap();
            check(&session);
            let shared = session.shared_messages();
            assert!(std::ptr::eq(
                session.messages().as_ptr(),
                shared.as_slice().as_ptr()
            ));
            drop(shared);
        }
        let retained = session.shared_messages();
        let old_len = retained.len();
        session.push(Message::user_text("new")).unwrap();
        assert_eq!(retained.len(), old_len);
        check(&session);
        session.set_messages_for_compaction(vec![Message::user_text("summary")]);
        check(&session);
        assert_eq!(retained.len(), old_len);
    }
    /// The turn boundary must not wait for git. `commit_turn` hands the
    /// checkpoint to the worker and returns, so a slow or hung git cannot stall
    /// a prompt. This asserts the contract, not a wall-clock number.
    #[test]
    fn commit_turn_does_not_wait_for_the_workspace_checkpoint() {
        let h = home("async-ckpt");
        let cwd = h.join("ws");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("a.txt"), "v1").unwrap();
        let mut s = Session::new(&h, &cwd).unwrap();
        s.push(Message::user_text("one")).unwrap();
        s.commit_instruction().unwrap();
        // The durable message snapshot is immediately usable...
        assert_eq!(s.turn(), 1);
        assert_eq!(s.messages().len(), 1);
        // ...and a rewind right after still finds the checkpoint, because it
        // drains the queue first.
        //
        // Two instructions, so `rewind_to(1)` has a snapshot at turn 1 to land on:
        // snapshots are per instruction now, not per round trip.
        s.push(Message::user_text("two")).unwrap();
        s.commit_instruction().unwrap();
        s.rewind_to(1).unwrap();
        assert_eq!(s.messages().len(), 1);
        assert_eq!(s.messages()[0].text(), "one");
        let _ = std::fs::remove_dir_all(&h);
    }
    /// Audit rows are buffered per turn but must all be durable once the turn
    /// commits — batching changes *when* they are written, never *whether*.
    #[test]
    fn a_turn_batches_its_audit_rows_but_loses_none_of_them() {
        let h = home("batched-audit");
        let cwd = h.join("ws");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut s = Session::new(&h.join("sessions").join("s1"), &cwd).unwrap();
        for i in 0..5 {
            s.push(Message::user_text(format!("m{i}"))).unwrap();
        }
        // Nothing is durable until the turn commits: the buffer holds them.
        let store = crate::session_store::SessionStore::open(s.dir()).unwrap();
        assert_eq!(
            store.raw_len().unwrap(),
            0,
            "rows must be batched, not fanned out"
        );
        s.commit_turn().unwrap();
        // One commit later, every row is there, in push order.
        let store = crate::session_store::SessionStore::open(s.dir()).unwrap();
        let rows = store.raw_messages().unwrap();
        assert_eq!(rows.len(), 5);
        let texts: Vec<String> = rows.iter().map(Message::text).collect();
        assert_eq!(texts, ["m0", "m1", "m2", "m3", "m4"]);
        drop(s);
        let _ = std::fs::remove_dir_all(&h);
    }

    /// A session closed mid-turn must not silently drop what it recorded.
    #[test]
    fn dropping_a_session_flushes_buffered_audit_rows() {
        let h = home("drop-flush");
        let cwd = h.join("ws");
        std::fs::create_dir_all(&cwd).unwrap();
        let dir;
        {
            let mut s = Session::new(&h.join("sessions").join("s1"), &cwd).unwrap();
            dir = s.dir().to_path_buf();
            s.push(Message::user_text("unfinished")).unwrap();
            // No commit_turn: the turn never completed.
        }
        let store = crate::session_store::SessionStore::open(&dir).unwrap();
        assert_eq!(store.raw_len().unwrap(), 1, "close must flush, not discard");
        let _ = std::fs::remove_dir_all(&h);
    }
    #[test]
    fn checkpoint_rejection_is_a_context_diagnostic_not_a_session_abort() {
        let h = home("checkpoint-diagnostic");
        let root = h.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut session = Session::new(&h, &root).unwrap();
        session.push(Message::user_text("normal prompt")).unwrap();
        let call = crate::message::ToolCall {
            id: "blocked-path".into(),
            name: "write".into(),
            arguments: serde_json::json!({"path":"../outside.txt"}),
        };
        session
            .push(Message::assistant(
                vec![crate::message::ContentBlock::ToolCall(call)],
                "synthetic",
                crate::message::Api::Faux,
                Usage::default(),
                crate::message::StopReason::ToolUse,
            ))
            .unwrap();
        session
            .push(Message::tool_result(
                "blocked-path",
                "write",
                "[ILLEGAL_COMMAND] outside path not executed",
                true,
            ))
            .unwrap();
        // The diagnostic must survive a reopen, and reopen reads the snapshot — so
        // this has to be an instruction commit, not a bare turn.
        assert_eq!(session.commit_instruction().unwrap(), 1);
        assert!(session
            .messages()
            .last()
            .unwrap()
            .text()
            .contains("<feather-runtime-diagnostic>"));
        assert!(session
            .messages()
            .last()
            .unwrap()
            .text()
            .contains("ILLEGAL_COMMAND"));
        let dir = session.dir().to_path_buf();
        drop(session);
        let reopened = Session::open(&dir, &h).unwrap();
        assert!(reopened
            .messages()
            .last()
            .unwrap()
            .text()
            .contains("ILLEGAL_COMMAND"));
        assert!(!h.join("outside.txt").exists());
        drop(reopened);
        std::fs::remove_dir_all(h).unwrap();
    }
    use super::*;
    use crate::message::{ContentBlock, StopReason};

    fn home(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "feather-sess-{tag}-{}-{}",
            std::process::id(),
            crate::message::now_millis()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn push_commit_rewind_roundtrip() {
        let h = home("pcr");
        let mut s = Session::new(&h, Path::new("/tmp")).unwrap();
        s.push(Message::user_text("one")).unwrap();
        s.push(Message::assistant(
            vec![ContentBlock::Text { text: "r1".into() }],
            "m",
            crate::message::Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ))
        .unwrap();
        // One instruction = one rewind entry, so the instruction commit is what
        // `/rewind` will see. `commit_turn` alone no longer writes a snapshot.
        assert_eq!(s.commit_instruction().unwrap(), 1);
        s.push(Message::user_text("two")).unwrap();
        s.push(Message::assistant(
            vec![ContentBlock::Text { text: "r2".into() }],
            "m",
            crate::message::Api::Faux,
            Usage::default(),
            StopReason::Stop,
        ))
        .unwrap();
        assert_eq!(s.commit_instruction().unwrap(), 2);
        assert_eq!(s.messages().len(), 4);
        // rewind to turn 1
        s.rewind_to(1).unwrap();
        assert_eq!(s.messages().len(), 2);
        assert_eq!(s.messages()[0].text(), "one");
        // raw redb audit still holds everything
        let raw = s.raw_messages().unwrap();
        assert_eq!(raw.len(), 4);
        assert_eq!(raw[2].text(), "two");
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn reopen_resumes_from_latest_snapshot() {
        let h = home("ro");
        let mut s = Session::new(&h, Path::new("/tmp")).unwrap();
        s.push(Message::user_text("persist me")).unwrap();
        // A durable snapshot has to exist for the resume to land on it, and snapshots
        // are now written by the instruction commit.
        s.commit_instruction().unwrap();
        // uncommitted tail (simulated crash)
        s.push(Message::user_text("lost turn")).unwrap();
        let dir = s.dir().to_path_buf();
        let id = s.id().to_string();
        drop(s);
        let home2 = h.clone();
        let s2 = Session::open(&dir, &home2).unwrap();
        assert_eq!(s2.id(), id);
        assert_eq!(s2.messages().len(), 1);
        assert_eq!(s2.messages()[0].text(), "persist me");
        // the raw audit keeps the uncommitted tail even though context drops it
        assert_eq!(s2.raw_messages().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&h);
    }

    /// `commit_turn` must reuse the previous snapshot's chunks for an unchanged
    /// prefix, and the resulting snapshots must still load back exactly.
    ///
    /// This pins the invariant the whole optimisation rests on: `Session`'s
    /// `message_hashes` are the same FNV-1a of canonical JSON that keys the chunk
    /// table. If those ever diverge (a different serializer, a normalization
    /// step), reuse would record wrong keys and rewind would restore a corrupt
    /// conversation — so this asserts both the cost and the restored content.
    #[test]
    fn commit_turn_reuses_unchanged_snapshot_chunks() {
        let h = home("reuse-commit");
        let mut s = Session::new(&h, Path::new("/tmp")).unwrap();
        for n in 0..40 {
            s.push(Message::user_text(format!("row {n}"))).unwrap();
        }
        s.commit_instruction().unwrap();
        let expected: Vec<String> = s.messages().iter().map(|m| m.text()).collect();
        // The first commit had no hint, so it stored every message.
        assert_eq!(s.snapshot_chunks.bases.len(), 40);

        // Appending one message then committing must carry the hint forward.
        s.push(Message::user_text("row 40")).unwrap();
        s.commit_instruction().unwrap();
        assert_eq!(s.snapshot_chunks.bases.len(), 41);

        // Control: a fresh hint re-stores everything.
        let full = s
            .snapshots()
            .unwrap()
            .snapshot_reusing(99, s.messages(), &[], &SnapshotChunks::default())
            .unwrap()
            .cost;
        assert_eq!(full.serialized, 41, "no hint means a full store");

        // The carried hint reuses every message: that is the whole optimisation.
        let carried = s.snapshot_chunks.clone();
        let reused = s
            .snapshots()
            .unwrap()
            .snapshot_reusing(100, s.messages(), &carried.bases, &carried)
            .unwrap()
            .cost;
        assert_eq!(reused.serialized, 0, "a matching hint reuses every message");
        assert_eq!(reused.reused, 41);

        // The real path: commit_turn carries the hint from the previous commit.
        s.commit_instruction().unwrap();
        let dir = s.dir().to_path_buf();
        drop(s);

        let reopened = Session::open(&dir, &h).unwrap();
        let texts: Vec<String> = reopened.messages().iter().map(|m| m.text()).collect();
        assert_eq!(texts.len(), expected.len() + 1);
        assert_eq!(&texts[..expected.len()], &expected[..]);
        assert_eq!(texts.last().unwrap(), "row 40");
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn reopen_after_rewind_restores_current_not_stale_future() {
        let h = home("rr");
        let mut s = Session::new(&h, Path::new("/tmp")).unwrap();
        s.push(Message::user_text("turn one")).unwrap();
        // Each of these is a whole user instruction, so each writes one rewind
        // entry — `rewind_to(1)` below needs snapshots at turns 1..3 to exist.
        s.commit_instruction().unwrap();
        s.push(Message::user_text("turn two")).unwrap();
        s.commit_instruction().unwrap();
        s.push(Message::user_text("turn three")).unwrap();
        s.commit_instruction().unwrap();
        assert_eq!(s.turn(), 3);

        // rewind and *do not prompt again* — the durable pointer must win
        s.rewind_to(1).unwrap();
        assert_eq!(s.messages().len(), 1);
        let dir = s.dir().to_path_buf();
        drop(s);

        let reopened = Session::open(&dir, &h).unwrap();
        assert_eq!(reopened.turn(), 1);
        assert_eq!(reopened.messages().len(), 1);
        assert_eq!(reopened.messages()[0].text(), "turn one");
        // forward history is still available for an explicit forward rewind
        assert_eq!(reopened.latest_snapshot_turn().unwrap(), 3);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn fork_after_rewind_keeps_current_pointer() {
        let h = home("frk");
        let mut s = Session::new(&h, Path::new("/tmp")).unwrap();
        s.push(Message::user_text("one")).unwrap();
        s.commit_instruction().unwrap();
        s.push(Message::user_text("two")).unwrap();
        s.commit_instruction().unwrap();
        s.rewind_to(1).unwrap();

        let f = s.fork().unwrap();
        assert_eq!(f.turn(), 1);
        assert_eq!(f.messages().len(), 1);
        assert_eq!(f.messages()[0].text(), "one");
        let fdir = f.dir().to_path_buf();
        drop(f);
        let reopened = Session::open(&fdir, &h).unwrap();
        assert_eq!(reopened.turn(), 1);
        assert_eq!(reopened.messages()[0].text(), "one");
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn session_file_points_at_redb_not_jsonl() {
        let h = home("file");
        let s = Session::new(&h, Path::new("/tmp")).unwrap();
        let file = s.session_file().unwrap().to_path_buf();
        assert!(file.ends_with("session.redb"));
        assert!(!file.to_string_lossy().ends_with(".jsonl"));
        assert!(file.exists());
        assert!(!s.dir().join("session.jsonl").exists());
        let _ = std::fs::remove_dir_all(&h);
    }

    /// Commits inside the refresh window must not each cost a catalog write,
    /// and skipping those writes must not cost discoverability.
    ///
    /// This is the behavioural half of the 18 ms-per-turn optimization: the
    /// first prompt registers the session, `CATALOG_REFRESH_MS` throttles the
    /// rest, and `list_sessions` is what actually has to keep working.
    #[test]
    fn repeated_turns_skip_redundant_catalog_writes_but_stay_discoverable() {
        let h = home("catalog-throttle");
        let cwd = h.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut s = Session::new(&h, &cwd).unwrap();

        // The first push registers the session, so the clock starts non-zero.
        s.push(Message::user_text("first")).unwrap();
        let after_first = s
            .catalog_written_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            after_first > 0,
            "the first prompt must register the session immediately"
        );

        // A turn right after that must leave the timestamp untouched: the write
        // would not move the ordering, so it is skipped.
        s.commit_turn().unwrap();
        assert_eq!(
            s.catalog_written_ms
                .load(std::sync::atomic::Ordering::Relaxed),
            after_first,
            "a turn inside the refresh window must not rewrite the catalog"
        );

        // Skipping the write must not make the session undiscoverable.
        let found = crate::session_catalog::list_sessions(&h, &cwd)
            .unwrap()
            .into_iter()
            .any(|info| info.id == s.id);
        assert!(
            found,
            "the session must still be listed after a skipped write"
        );

        let _ = std::fs::remove_dir_all(&h);
    }

    /// The predicate used by `commit_turn` must eventually allow a write, or
    /// `modified_ms` would stay frozen for the whole session.
    #[test]
    fn catalog_refresh_window_is_bounded() {
        let h = home("catalog-window");
        let cwd = h.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut s = Session::new(&h, &cwd).unwrap();
        s.push(Message::user_text("first")).unwrap();

        // Pretend the last write happened long ago: the same predicate the
        // commit path uses must now agree to write.
        s.catalog_written_ms
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let mut wrote = false;
        s.register_catalog_if(|previous, now| {
            wrote = previous == 0 || now.saturating_sub(previous) >= CATALOG_REFRESH_MS;
            wrote
        })
        .unwrap();
        assert!(wrote, "a stale catalog must be refreshed");
        assert!(
            s.catalog_written_ms
                .load(std::sync::atomic::Ordering::Relaxed)
                > 1,
            "a successful write must advance the recorded timestamp"
        );

        let _ = std::fs::remove_dir_all(&h);
    }

    /// The tail page must include rows the current turn has only buffered.
    ///
    /// `push` keeps a turn's audit rows in `pending_audit` and `commit_turn`
    /// writes them; a reader that went to the store directly saw a history that
    /// stopped at the previous commit. A mid-run transcript rebuild then dropped
    /// the live turn, so the screen disagreed with a model still working on it.
    #[test]
    fn raw_tail_page_includes_the_uncommitted_turn() {
        let h = std::env::temp_dir().join(crate::provider::gen_id("raw-tail-page"));
        let root = h.join("w");
        std::fs::create_dir_all(&root).unwrap();
        let mut s = Session::new(&h, &root).unwrap();

        s.push(Message::user_text("committed prompt")).unwrap();
        s.commit_turn().unwrap();

        // Buffered only: no commit after these.
        s.push(Message::user_text("LIVE prompt")).unwrap();
        s.push(Message::assistant(
            vec![crate::message::ContentBlock::Text {
                text: "LIVE answer".into(),
            }],
            "synthetic",
            crate::message::Api::Faux,
            Usage::default(),
            crate::message::StopReason::Stop,
        ))
        .unwrap();

        let page = s.raw_tail_page(None, 96, 1024 * 1024).unwrap();
        let texts: Vec<String> = page
            .entries
            .iter()
            .map(|entry| entry.message.text())
            .collect();
        assert_eq!(
            texts,
            vec!["committed prompt", "LIVE prompt", "LIVE answer"],
            "the page must carry committed rows and the live buffer together"
        );
        assert_eq!(page.total, 3);
        assert!(
            page.next_before.is_none(),
            "the whole history fits one page, so the cursor stops"
        );

        // Rows ascend by seq, contiguous across the store/buffer boundary.
        let seqs: Vec<u64> = page.entries.iter().map(|entry| entry.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2]);

        drop(s);
        let _ = std::fs::remove_dir_all(&h);
    }
}
