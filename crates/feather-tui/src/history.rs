//! Feather-core state plumbing shared by the TUI: session discovery, the
//! durable transcript pager, and the agent-driving bridge.
//!
//! Everything here is a thin port of `feather-gui`'s proven logic so the
//! terminal frontend observes the exact same audit, queues and event
//! contract as the GUI.

use feather::{config::Settings, wiring};
use feather_core::{
    message::Message,
    session_catalog::SessionInfo,
    session_store::{RawPage, SessionStore},
    Agent, AgentEvent, Session,
};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::mpsc;
use std::sync::Arc;

pub const PAGE_ROWS: usize = 96;
pub const PAGE_BYTES: usize = 1024 * 1024;
const RETAIN_ABOVE_VIEWPORT_PAGES: usize = 2;

// ---------------------------------------------------------------------------
// Session discovery helpers (ports of feather-gui/sessions.rs)
// ---------------------------------------------------------------------------

pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn relative_time(modified_ms: u128, now_ms: u128) -> String {
    let secs = now_ms.saturating_sub(modified_ms) / 1000;
    if secs < 60 {
        "just now".into()
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3_600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// Title for a session as opencode shows it: first prompt, else session id tail.
pub fn session_title(info: &SessionInfo) -> String {
    let trimmed = info.first_prompt.trim();
    let title: String = trimmed
        .lines()
        .next()
        .unwrap_or(trimmed)
        .chars()
        .take(60)
        .collect();
    if title.is_empty() {
        format!("Session {}", short_id(&info.id))
    } else {
        title
    }
}

pub fn short_id(id: &str) -> String {
    let head: String = id
        .chars()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if id.chars().count() > 8 {
        format!("…{head}")
    } else {
        head
    }
}

// ---------------------------------------------------------------------------
// Durable transcript pager (port of feather-gui/history.rs)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct LoadedPage {
    before: Option<u64>,
    keys: Vec<u64>,
}

/// Pages the original redb audit, never `Session::messages()` (which is the
/// compacted LLM context). Mirrors `feather-gui/src/history.rs`.
#[derive(Default)]
pub struct History {
    store: Option<SessionStore>,
    before: Option<u64>,
    tail_before: Option<u64>,
    loaded: VecDeque<LoadedPage>,
    pending: Option<mpsc::Receiver<Result<RawPage, String>>>,
    tail_pending: Option<(u64, mpsc::Receiver<Result<RawPage, String>>)>,
    committed_before: Option<u64>,
    committed_key: Option<u64>,
    tail_refresh_ready: bool,
    pub error: Option<String>,
}

impl History {
    pub fn from_session(session: &Session) -> Result<(Self, Vec<crate::types::ChatRow>), String> {
        let Some(store) = session.transcript_store() else {
            return Ok((
                Self::default(),
                crate::types::rows_from_messages(session.messages()),
            ));
        };
        let page = session
            .raw_tail_page(None, PAGE_ROWS, PAGE_BYTES)
            .map_err(|e| e.to_string())?;
        let messages: Vec<_> = page.entries.into_iter().map(|e| e.message).collect();
        Ok((
            Self {
                store: Some(store),
                before: page.next_before,
                tail_before: page.next_before,
                loaded: VecDeque::new(),
                pending: None,
                tail_pending: None,
                committed_before: None,
                committed_key: None,
                tail_refresh_ready: false,
                error: None,
            },
            crate::types::rows_from_messages(&messages),
        ))
    }

    pub fn remaining(&self) -> u64 {
        self.before.unwrap_or(0)
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some() || self.tail_pending.is_some()
    }
    pub fn durable_tail_changed(&mut self) {
        self.tail_refresh_ready = true;
    }

    pub fn committed(&mut self, raw_before: u64, rows: &[crate::types::ChatRow]) {
        self.committed_before = Some(raw_before);
        self.committed_key = rows.last().map(|r| r.ui_key);
        self.tail_refresh_ready = true;
    }

    /// Rebase the live tail onto the newest bounded redb page, once the user
    /// sits at the bottom and the live rows grew past the row/byte budget.
    /// Port of the GUI's `bound_live_tail` without the egui repaint (the TUI
    /// UI loop polls every frame instead).
    pub fn bound_live_tail(
        &mut self,
        rows: &mut Vec<crate::types::ChatRow>,
        at_bottom: bool,
    ) -> bool {
        if !at_bottom
            || !self.tail_refresh_ready
            || self.pending.is_some()
            || self.tail_pending.is_some()
        {
            return false;
        }
        if rows.iter().any(|r| r.streaming) && self.committed_before.is_none() {
            return false;
        }
        if let Some(key) = self.committed_key {
            if !rows.iter().any(|r| r.ui_key == key) {
                return false;
            }
        }
        // `rows.len() <= 256 && bytes <= ...` short-circuits, so when the page
        // is already longer than the row budget the byte total cannot change
        // the outcome — skip measuring it.
        if rows.len() <= 256 {
            let bytes: usize = rows
                .iter()
                .map(|r| {
                    r.text.len()
                        + r.thinking.len()
                        + r.tool_args.len()
                        + r.tool_output.as_ref().map_or(0, String::len)
                })
                .sum();
            if bytes <= 2 * PAGE_BYTES {
                return false;
            }
        }
        let Some(store) = self.store.clone() else {
            return false;
        };
        let Some(last) = self
            .committed_key
            .and_then(|key| rows.iter().find(|r| r.ui_key == key))
            .or_else(|| {
                if self.committed_before.is_none() {
                    rows.last()
                } else {
                    None
                }
            })
        else {
            return false;
        };
        let key = last.ui_key;
        let (tx, rx) = mpsc::channel();
        self.tail_pending = Some((key, rx));
        let before = self.committed_before;
        std::thread::spawn(move || {
            let page = store
                .raw_page_before(before, PAGE_ROWS, PAGE_BYTES)
                .map_err(|e| e.to_string());
            let _ = tx.send(page);
        });
        self.poll(rows);
        true
    }
    /// Evict fully older pages above the viewport; returns rows removed.
    pub fn evict_above(
        &mut self,
        rows: &mut Vec<crate::types::ChatRow>,
        first_visible_key: Option<u64>,
        at_bottom: bool,
    ) -> usize {
        if self.loaded.is_empty() || self.pending.is_some() {
            return 0;
        }
        let evict = if at_bottom {
            self.loaded.len()
        } else if let Some(key) = first_visible_key {
            if !rows.iter().any(|row| row.ui_key == key) {
                return 0;
            }
            let visible_group = self
                .loaded
                .iter()
                .position(|page| page.keys.contains(&key))
                .unwrap_or(self.loaded.len());
            visible_group.saturating_sub(RETAIN_ABOVE_VIEWPORT_PAGES)
        } else {
            0
        };
        if evict == 0 {
            return 0;
        }
        let mut keys = HashSet::new();
        let mut restore = self.before;
        for _ in 0..evict {
            if let Some(page) = self.loaded.pop_front() {
                restore = page.before;
                keys.extend(page.keys);
            }
        }
        self.before = restore.or(self.tail_before);
        let before_len = rows.len();
        rows.retain(|row| !keys.contains(&row.ui_key));
        before_len - rows.len()
    }
    fn poll_tail(&mut self, rows: &mut Vec<crate::types::ChatRow>) -> bool {
        let Some((key, rx)) = &self.tail_pending else {
            return false;
        };
        let key = *key;
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => Err("History tail reader stopped".into()),
        };
        self.tail_pending = None;
        let Some(boundary) = rows.iter().position(|r| r.ui_key == key) else {
            return false;
        };
        if rows
            .iter()
            .skip(boundary + 1)
            .any(|r| !r.streaming && r.kind != crate::types::RowKind::User)
        {
            return false;
        }
        let mut live = rows.split_off(boundary + 1);
        match result {
            Ok(page) => {
                if self.committed_before.is_some() && page.before != self.committed_before {
                    rows.append(&mut live);
                    return false;
                }
                let mut tail = crate::types::rows_from_messages(
                    &page
                        .entries
                        .into_iter()
                        .map(|e| e.message)
                        .collect::<Vec<_>>(),
                );
                preserve_tail_keys(&mut tail, rows);
                self.committed_key = tail.last().map(|r| r.ui_key);
                tail.append(&mut live);
                *rows = tail;
                self.before = page.next_before;
                self.tail_before = page.next_before;
                self.loaded.clear();
                self.tail_refresh_ready = false;
                true
            }
            Err(e) => {
                rows.append(&mut live);
                self.error = Some(e);
                false
            }
        }
    }

    pub fn request_older(&mut self) {
        if self.pending.is_some() || self.tail_pending.is_some() {
            return;
        }
        let (Some(before), Some(store)) = (self.before, self.store.clone()) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        std::thread::spawn(move || {
            let page = store
                .raw_page_before(Some(before), PAGE_ROWS, PAGE_BYTES)
                .map_err(|e| e.to_string());
            let _ = tx.send(page);
        });
    }

    pub fn poll(&mut self, rows: &mut Vec<crate::types::ChatRow>) -> bool {
        if self.poll_tail(rows) {
            return true;
        }
        let Some(rx) = &self.pending else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("History reader stopped".into()),
        };
        self.pending = None;
        match result {
            Ok(page) => {
                if page.before != self.before {
                    return false;
                }
                let page_before = page.before;
                self.before = page.next_before;
                let messages: Vec<_> = page.entries.into_iter().map(|e| e.message).collect();
                let keys = prepend(crate::types::rows_from_messages(&messages), rows);
                if !keys.is_empty() {
                    self.loaded.push_front(LoadedPage {
                        before: page_before,
                        keys,
                    });
                }
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }
}

fn preserve_tail_keys(tail: &mut [crate::types::ChatRow], old: &[crate::types::ChatRow]) {
    let mut end = old.len();
    for row in tail.iter_mut().rev() {
        if let Some(index) = old[..end].iter().rposition(|r| {
            r.kind == row.kind
                && r.text == row.text
                && r.thinking == row.thinking
                && r.tool_id == row.tool_id
                && r.tool_output == row.tool_output
        }) {
            row.ui_key = old[index].ui_key;
            row.expanded = old[index].expanded;
            end = index;
        }
    }
}

fn prepend(
    mut older: Vec<crate::types::ChatRow>,
    current: &mut Vec<crate::types::ChatRow>,
) -> Vec<u64> {
    let current_keys: HashSet<_> = current.iter().map(|r| r.ui_key).collect();
    current.retain(|row| {
        if let Some(id) = &row.tool_id {
            if let Some(call) = older
                .iter_mut()
                .find(|old| old.tool_id.as_ref() == Some(id))
            {
                call.ui_key = row.ui_key;
                if row.tool_output.is_some() {
                    call.tool_output = row.tool_output.clone();
                    call.tool_error = row.tool_error;
                    call.streaming = row.streaming;
                    call.elapsed = row.elapsed;
                }
                if call.tool_args.is_empty() {
                    call.tool_args = row.tool_args.clone();
                }
                return false;
            }
        }
        true
    });
    let owned = older
        .iter()
        .filter(|r| !current_keys.contains(&r.ui_key))
        .map(|row| row.ui_key)
        .collect();
    older.append(current);
    *current = older;
    owned
}

// ---------------------------------------------------------------------------
// Agent bridge
// ---------------------------------------------------------------------------

/// Events forwarded from the background `drive_prompt` task to the UI loop.
#[derive(Debug)]
pub enum UiEvent {
    Agent(AgentEvent),
    EventsLost(u64),
    RunDone(Result<feather_core::RunResult, String>),
}

/// One producer owns prompt events and completion so RunDone cannot overtake
/// final assistant messages. Mirrors `feather-gui::drive_prompt`.
pub async fn drive_prompt(
    agent: Arc<tokio::sync::Mutex<Agent>>,
    message: Message,
    tx: tokio::sync::mpsc::UnboundedSender<UiEvent>,
) {
    let mut guard = agent.lock().await;
    let mut events = guard.subscribe();
    let mut prompt = Box::pin(guard.prompt_message_prepared(message));
    let result = loop {
        tokio::select! {
            result = &mut prompt => break result.map_err(|e| e.to_string()),
            event = events.recv() => match event {
                Ok(event) => {
                    if tx.send(UiEvent::Agent(event)).is_err() { return; }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    if tx.send(UiEvent::EventsLost(n)).is_err() { return; }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break Err("agent event stream closed".into()),
            }
        }
    };
    drop(prompt);
    loop {
        match events.try_recv() {
            Ok(event) => {
                if tx.send(UiEvent::Agent(event)).is_err() {
                    return;
                }
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                if tx.send(UiEvent::EventsLost(n)).is_err() {
                    return;
                }
                continue;
            }
            Err(_) => break,
        }
    }
    drop(guard);
    let _ = tx.send(UiEvent::RunDone(result));
}

/// Build an agent from settings. Port of the GUI's ensure_agent / rebuild.
pub fn build_agent(
    root: &Path,
    settings: &Settings,
    new_session: bool,
    session_dir: &Path,
) -> anyhow::Result<(Agent, Arc<feather::tasks::TaskStore>)> {
    if new_session || session_dir.as_os_str().is_empty() {
        wiring::make_agent(&root.to_path_buf(), settings, false).map_err(anyhow::Error::from)
    } else {
        let session = Session::open(session_dir, &feather::config::feather_home())
            .map_err(|e| anyhow::anyhow!("reopen session: {e}"))?;
        wiring::make_agent_for_session(&root.to_path_buf(), settings, session)
            .map_err(anyhow::Error::from)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn relative_time_steps() {
        let now = 1_000_000_000u128;
        assert_eq!(relative_time(now - 5_000, now), "just now");
        assert_eq!(relative_time(now - 120_000, now), "2m ago");
        assert_eq!(relative_time(now - 7_200_000, now), "2h ago");
        assert_eq!(relative_time(now - 172_800_000, now), "2d ago");
    }

    #[test]
    fn title_uses_first_prompt_or_id_tail() {
        let info = SessionInfo {
            id: "ses_1234567890".into(),
            dir: PathBuf::new(),
            modified_ms: 0,
            first_prompt: "Fix the bug\nsecond line".into(),
            created_ms: 0,
            cwd: PathBuf::new(),
        };
        assert_eq!(session_title(&info), "Fix the bug");
        let info = SessionInfo {
            first_prompt: String::new(),
            ..info
        };
        assert!(session_title(&info).starts_with("Session "));
    }

    // -- durable transcript paging (ports of the feather-gui history tests) --

    fn poll_until_idle(history: &mut History, rows: &mut Vec<crate::types::ChatRow>) {
        let started = std::time::Instant::now();
        while history.loading() {
            history.poll(rows);
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn live_tail_offload_committed_prefix_preserves_current_stream_and_cursor() {
        let home =
            std::env::temp_dir().join(feather_core::provider::gen_id("tui-live-stream-bound"));
        let root = home.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut session = Session::new(&home, &root).unwrap();
        for n in 0..400 {
            session
                .push(Message::user_text(format!("durable {n}")))
                .unwrap();
        }
        // The pager reads committed rows from redb, so the turn must commit.
        session.commit_turn().unwrap();
        let (mut history, _) = History::from_session(&session).unwrap();
        let mut rows = crate::types::rows_from_messages(&session.messages());
        // 400 rows is past the 256-row budget, so the byte scan is skipped.
        history.committed(400, &rows);
        let mut stream =
            crate::types::ChatRow::new(crate::types::RowKind::Assistant, "CURRENT LIVE TEXT");
        stream.streaming = true;
        let key = stream.ui_key;
        rows.push(stream);
        assert!(history.bound_live_tail(&mut rows, true));
        poll_until_idle(&mut history, &mut rows);
        assert_eq!(rows.len(), PAGE_ROWS + 1);
        assert_eq!(rows.last().unwrap().ui_key, key);
        assert!(rows.last().unwrap().streaming);
        assert_eq!(rows[0].text, "durable 304");
        drop(history);
        drop(session);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn continuing_live_dialog_rebases_to_bounded_redb_tail_and_reloads_originals() {
        let home = std::env::temp_dir().join(feather_core::provider::gen_id("tui-live-tail-bound"));
        let root = home.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut session = Session::new(&home, &root).unwrap();
        let (mut history, mut rows) = History::from_session(&session).unwrap();
        for n in 0..400 {
            let message = Message::user_text(format!("live request {n}"));
            session.push(message.clone()).unwrap();
            rows.extend(crate::types::rows_from_messages(&[message]));
        }
        session.commit_turn().unwrap();
        history.durable_tail_changed();
        assert!(history.bound_live_tail(&mut rows, true));
        poll_until_idle(&mut history, &mut rows);
        assert_eq!(rows.len(), PAGE_ROWS);
        assert_eq!(rows[0].text, "live request 304");
        assert!(history.remaining() > 0);
        while history.remaining() > 0 {
            history.request_older();
            poll_until_idle(&mut history, &mut rows);
        }
        assert_eq!(rows.len(), 400);
        assert_eq!(rows[0].text, "live request 0");
        drop(history);
        drop(session);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn bound_live_tail_requires_sitting_at_bottom() {
        let home =
            std::env::temp_dir().join(feather_core::provider::gen_id("tui-live-tail-at-bottom"));
        let root = home.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut session = Session::new(&home, &root).unwrap();
        for n in 0..300 {
            session
                .push(Message::user_text(format!("durable {n}")))
                .unwrap();
        }
        session.commit_turn().unwrap();
        let (mut history, mut rows) = History::from_session(&session).unwrap();
        history.durable_tail_changed();
        assert!(!history.bound_live_tail(&mut rows, false));
        assert!(!history.loading());
        // With no committed cursor a streaming row blocks the offload too.
        let mut stream =
            crate::types::ChatRow::new(crate::types::RowKind::Assistant, "CURRENT LIVE TEXT");
        stream.streaming = true;
        rows.push(stream);
        assert!(!history.bound_live_tail(&mut rows, true));
        assert!(!history.loading());
        drop(history);
        drop(session);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn evict_above_keeps_two_page_buffer_until_bottom() {
        let mut rows: Vec<_> = (0..20)
            .map(|n| crate::types::ChatRow::new(crate::types::RowKind::User, format!("buffer {n}")))
            .collect();
        let groups: Vec<LoadedPage> = rows
            .chunks(5)
            .take(3)
            .enumerate()
            .map(|(i, chunk)| LoadedPage {
                before: Some(((i + 1) * 5) as u64),
                keys: chunk.iter().map(|row| row.ui_key).collect(),
            })
            .collect();
        let tail_key = rows[15].ui_key;
        let mut history = History {
            store: None,
            before: None,
            tail_before: Some(15),
            loaded: std::collections::VecDeque::from(groups),
            pending: None,
            tail_pending: None,
            committed_before: None,
            committed_key: None,
            tail_refresh_ready: false,
            error: None,
        };
        assert_eq!(history.evict_above(&mut rows, Some(tail_key), false), 5);
        assert_eq!(rows.len(), 15);
        assert_eq!(rows[0].text, "buffer 5");
        assert_eq!(history.remaining(), 5);
        assert_eq!(history.evict_above(&mut rows, None, true), 10);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].text, "buffer 15");
        assert_eq!(history.remaining(), 15);
    }

    #[test]
    fn evicting_loaded_pages_restores_cursor_and_reloads_exact_sequence() {
        let home = std::env::temp_dir().join(feather_core::provider::gen_id("tui-history-evict"));
        let root = home.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut session = Session::new(&home, &root).unwrap();
        for n in 0..250 {
            session
                .push(Message::user_text(format!("evict prompt {n}")))
                .unwrap();
        }
        // The pager reads committed rows from redb.
        session.commit_turn().unwrap();
        let (mut history, mut rows) = History::from_session(&session).unwrap();
        while history.remaining() > 0 {
            history.request_older();
            poll_until_idle(&mut history, &mut rows);
        }
        assert_eq!(rows.len(), 250);
        assert_eq!(history.remaining(), 0);
        assert_eq!(history.evict_above(&mut rows, None, true), 154);
        assert_eq!(rows.len(), PAGE_ROWS);
        assert_eq!(rows[0].text, "evict prompt 154");
        assert!(history.remaining() > 0);
        while history.remaining() > 0 {
            history.request_older();
            poll_until_idle(&mut history, &mut rows);
        }
        assert_eq!(rows.len(), 250);
        for (n, row) in rows.iter().enumerate() {
            assert_eq!(row.text, format!("evict prompt {n}"));
        }
        drop(history);
        drop(session);
        std::fs::remove_dir_all(home).unwrap();
    }
}
