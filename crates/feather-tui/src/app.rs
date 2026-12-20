//! Full-screen terminal application: event loop, Feather agent bridge,
//! opencode-style Home/Session views, dialogs and slash commands.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use feather::config::{self, Settings};
use feather::models::{self, ModelsFile};
use feather::resources::ResourceLoad;
use feather::tasks::TaskStore;
use feather_core::agent::InputQueue;
use feather_core::message::{ContentBlock, Message, Role, StopReason, Usage};
use feather_core::provider::transport::{ProxyProtocol, Route};
use feather_core::{Agent, AgentEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::commands;
use crate::dialogs::{self, DialogItem, DialogState, DIALOG_WIDTH_MEDIUM, DIALOG_WIDTH_SMALL};
use crate::editor::Dir;
use crate::format;
use crate::history::{self, History, UiEvent};
use crate::logo::{self, LogoKind};
use crate::metrics::Metrics;
use crate::prompt_view::{self, Mode, PromptMeta, PromptState};
use crate::sidebar::{self, SidebarData, TodoItem, TodoStatus};
use crate::theme::Theme;
use crate::transcript::{self, Verbosity, ViewOptions};
use crate::types::{self, ChatRow, RowImage, RowKind};
use crate::ui;

// ---------------------------------------------------------------------------
// Background task results not carried by `UiEvent`
// ---------------------------------------------------------------------------

enum Op {
    Compact(Result<usize, String>),
    ProxyScan(feather::proxy::Catalog),
    ShellDone {
        key: u64,
        text: String,
        is_error: bool,
        elapsed: f64,
    },
}

// ---------------------------------------------------------------------------
// Dialog routing
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum DialogAction {
    Info,
    Palette,
    Models,
    Thinking,
    Sessions,
    Rewind,
    Proxy,
    NetLimit,
    NetLimitCustom,
    Skill,
    Agent,
    Rename,
    ConfirmDelete { dir: PathBuf, title: String },
}

struct ActiveDialog {
    state: DialogState,
    action: DialogAction,
}

fn info_item(title: impl Into<String>, description: impl Into<String>) -> DialogItem {
    let title = title.into();
    let description = description.into();
    let search = format!("{title} {description}");
    DialogItem {
        id: String::new(),
        title,
        description,
        category: String::new(),
        search,
        footer: String::new(),
    }
}

fn info_item_cat(
    category: &str,
    title: impl Into<String>,
    description: impl Into<String>,
) -> DialogItem {
    let mut item = info_item(title, description);
    item.category = category.to_string();
    item
}

fn protocol_label(protocol: &ProxyProtocol) -> &'static str {
    match protocol {
        ProxyProtocol::HttpConnect => "HTTP",
        ProxyProtocol::Socks5 => "SOCKS5",
    }
}

fn proxy_label(route: &Route) -> String {
    match route {
        Route::Direct => "Proxy: Off".into(),
        Route::Proxy { url } => {
            let short = url
                .strip_prefix("http://")
                .or_else(|| url.strip_prefix("socks5h://"))
                .unwrap_or(url);
            format!("Proxy: {short}")
        }
    }
}

fn first_line_chars(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    trimmed
        .lines()
        .next()
        .unwrap_or(trimmed)
        .chars()
        .take(max)
        .collect()
}

fn cost_for_usage(cost: Option<models::ModelCost>, usage: &Usage) -> f64 {
    let Some(cost) = cost else {
        return 0.0;
    };
    let per_m = |v: Option<f64>| v.unwrap_or(0.0) / 1_000_000.0;
    usage.input as f64 * per_m(cost.input)
        + usage.output as f64 * per_m(cost.output)
        + usage.cache_read as f64 * per_m(cost.cache_read)
        + usage.cache_write as f64 * per_m(cost.cache_write)
}

fn logo_columns(kind: LogoKind) -> u16 {
    match kind {
        LogoKind::None => 0,
        LogoKind::Go => logo::GO_RIGHT
            .iter()
            .skip(1)
            .map(|line| format::width(line))
            .max()
            .unwrap_or(0) as u16,
        LogoKind::Stacked => logo::LOGO_LEFT
            .iter()
            .skip(1)
            .chain(logo::LOGO_RIGHT.iter())
            .map(|line| format::width(line))
            .max()
            .unwrap_or(0) as u16,
        LogoKind::Full => {
            let left = logo::LOGO_LEFT
                .iter()
                .map(|line| format::width(line))
                .max()
                .unwrap_or(0);
            let right = logo::LOGO_RIGHT
                .iter()
                .map(|line| format::width(line))
                .max()
                .unwrap_or(0);
            (left + 1 + right) as u16
        }
    }
}

// ---------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------

pub struct App {
    root: PathBuf,
    home: PathBuf,
    settings: Settings,
    resources: ResourceLoad,
    catalog: Option<ModelsFile>,
    theme: Theme,
    start: Instant,
    rt: tokio::runtime::Runtime,
    ev_tx: UnboundedSender<UiEvent>,
    ev_rx: UnboundedReceiver<UiEvent>,
    ops_tx: UnboundedSender<Op>,
    ops_rx: UnboundedReceiver<Op>,

    agent: Option<Arc<tokio::sync::Mutex<Agent>>>,
    tasks: Option<Arc<TaskStore>>,
    session_dir: PathBuf,
    session_id: String,
    session_title_override: Option<String>,
    session_context_tokens: u64,
    session_usage: Usage,
    cache_hit_percent: Option<f32>,
    input_queue: InputQueue,
    abort_tx: Option<tokio::sync::watch::Sender<bool>>,
    rows: Vec<ChatRow>,
    history: History,
    metrics: Metrics,
    rebuild_pending: bool,

    running: bool,
    agent_name: String,
    show_thinking: bool,
    group_exploration: bool,
    verbosity: Verbosity,
    show_timestamps: bool,
    expand_tools: bool,

    prompt: PromptState,
    suppress_for: Option<String>,
    dialog: Option<ActiveDialog>,
    proxy_catalog: feather::proxy::Catalog,
    netlimit: feather::netlimit::Limit,
    sidebar_forced: Option<bool>,
    leader_until: Option<Instant>,
    exit: bool,

    scroll_from_bottom: usize,
    last_max_scroll: usize,
    last_viewport_h: usize,
    last_term_width: u16,
    /// First chat-row key visible at the top of the transcript last frame
    /// (drives `History::evict_above`).
    first_visible_key: Option<u64>,
    /// Whether the transcript was pinned to the bottom when last rendered.
    at_bottom: bool,
    /// Previous frame's `scroll_from_bottom`, to detect downward scrolling
    /// (drives `History::evict_above` like the GUI's `scrolling_down`).
    last_scroll_from_bottom: usize,
    dirty: bool,
    last_draw: Instant,
    transcript_cache: transcript::TranscriptCache,
    /// Cached pricing for the active model, rebuilt when the selection changes.
    active_cost: Option<models::ModelCost>,
    active_context_limit: u64,
    active_cost_model: String,
    /// Sidebar todo snapshot, refreshed only when the task store changes.
    todos_snapshot: Vec<TodoItem>,
    todos_dirty: bool,
    /// Cached location label (recomputed when the working dir changes).
    location_cache: String,
}

impl App {
    pub fn new() -> anyhow::Result<Self> {
        let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let home = config::feather_home();
        let settings = Settings::load_for(&root, &home);
        let resources = config::resources_for(&root, &home);
        let catalog = models::load();
        let theme = Theme::dark();
        let proxy_catalog = feather::proxy::initialize(&home);
        let netlimit = feather::netlimit::load(&home);
        netlimit.apply();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (ops_tx, ops_rx) = mpsc::unbounded_channel();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let location_cache = location_label(&root, &os_home());
        let mut prompt = PromptState::default();
        prompt.location = Some(location_cache.clone());
        Ok(App {
            root,
            home,
            settings,
            resources,
            catalog,
            theme,
            start: Instant::now(),
            rt,
            ev_tx,
            ev_rx,
            ops_tx,
            ops_rx,
            agent: None,
            tasks: None,
            session_dir: PathBuf::new(),
            session_id: String::new(),
            session_title_override: None,
            session_context_tokens: 0,
            session_usage: Usage::default(),
            cache_hit_percent: None,
            input_queue: InputQueue::default(),
            abort_tx: None,
            rows: Vec::new(),
            history: History::default(),
            metrics: Metrics::default(),
            rebuild_pending: false,
            running: false,
            agent_name: "build".into(),
            show_thinking: false,
            group_exploration: true,
            verbosity: Verbosity::Low,
            show_timestamps: false,
            expand_tools: false,
            prompt,
            suppress_for: None,
            dialog: None,
            proxy_catalog,
            netlimit,
            sidebar_forced: None,
            leader_until: None,
            exit: false,
            scroll_from_bottom: 0,
            last_max_scroll: 0,
            last_viewport_h: 10,
            last_term_width: 100,
            first_visible_key: None,
            at_bottom: true,
            last_scroll_from_bottom: 0,
            dirty: true,
            last_draw: Instant::now(),
            transcript_cache: transcript::TranscriptCache::new(),
            active_cost: None,
            active_context_limit: 0,
            active_cost_model: String::new(),
            todos_snapshot: Vec::new(),
            todos_dirty: true,
            location_cache,
        })
    }

    fn now_secs(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn touch_rows(&mut self) {
        self.dirty = true;
    }

    /// Recompute the cached pricing for the active model after a model change.
    fn refresh_active_cost(&mut self) {
        if self.active_cost_model != self.settings.model
            || self.active_context_limit == 0
            || self.active_cost_model.is_empty()
        {
            let (cost, context) = match self.catalog.as_ref() {
                Some(catalog) => {
                    let found = models::find(catalog, &self.settings.model);
                    let cost = found.as_ref().and_then(|(_, _, model)| model.cost.clone());
                    let cap = found
                        .as_ref()
                        .and_then(|(_, _, model)| model.context_window)
                        .filter(|cap| *cap > 0);
                    let limit = match cap {
                        Some(cap) => self.settings.context_window.min(cap),
                        None => self.settings.context_window,
                    };
                    (cost, limit)
                }
                None => (None, self.settings.context_window),
            };
            self.active_cost = cost;
            self.active_context_limit = context;
            self.active_cost_model = self.settings.model.clone();
        }
    }

    fn push_row(&mut self, row: ChatRow) {
        self.rows.push(row);
        self.touch_rows();
    }

    fn session_view(&self) -> bool {
        self.agent.is_some() || !self.rows.is_empty() || !self.session_dir.as_os_str().is_empty()
    }

    // -- agent lifecycle ---------------------------------------------------

    fn install_agent(&mut self, agent: Arc<tokio::sync::Mutex<Agent>>, tasks: Arc<TaskStore>) {
        {
            let guard = agent.blocking_lock();
            let pending = std::mem::take(&mut self.input_queue);
            self.input_queue = guard.input_queue();
            self.input_queue.adopt(&pending);
            self.abort_tx = Some(guard.abort_sender());
            self.session_dir = guard.session().dir().to_path_buf();
            self.session_id = guard.session().id().to_string();
            self.session_context_tokens = guard.session().context_tokens();
            self.session_usage = guard.session().total_usage();
            self.cache_hit_percent = guard
                .cache_metrics()
                .and_then(|m| m.hit_rate())
                .map(|r| (r * 100.0) as f32);
            if let Ok((history, _)) = History::from_session(guard.session()) {
                self.history = history;
            }
        }
        self.agent = Some(agent);
        self.tasks = Some(tasks);
        self.todos_dirty = true;
        self.rebuild_pending = false;
        self.touch_rows();
    }

    fn refresh_session_stats(&mut self) {
        let Some(agent) = &self.agent else {
            return;
        };
        if let Ok(guard) = agent.try_lock() {
            let session = guard.session();
            self.session_id = session.id().to_string();
            self.session_context_tokens = session.context_tokens();
            self.session_usage = session.total_usage();
            self.cache_hit_percent = guard
                .cache_metrics()
                .and_then(|m| m.hit_rate())
                .map(|r| (r * 100.0) as f32);
        }
    }

    fn ensure_agent(&mut self) -> bool {
        if self.agent.is_some() {
            return true;
        }
        match feather::wiring::make_agent(&self.root, &self.settings, false) {
            Ok((agent, tasks)) => {
                self.install_agent(Arc::new(tokio::sync::Mutex::new(agent)), tasks);
                true
            }
            Err(e) => {
                self.push_row(ChatRow::new(
                    RowKind::Error,
                    format!("session start failed: {e}"),
                ));
                false
            }
        }
    }

    fn start_new_session(&mut self) {
        if self.running {
            return;
        }
        self.dialog = None;
        self.abort_tx = None;
        self.agent = None;
        self.tasks = None;
        self.todos_dirty = true;
        self.history = History::default();
        self.session_dir.clear();
        self.session_id.clear();
        self.session_title_override = None;
        self.session_context_tokens = 0;
        self.session_usage = Usage::default();
        self.cache_hit_percent = None;
        self.rows.clear();
        self.metrics = Metrics::default();
        self.input_queue = InputQueue::default();
        self.scroll_from_bottom = 0;
        self.transcript_cache = transcript::TranscriptCache::new();
        self.prompt.editor.clear();
        self.prompt.mode = Mode::Normal;
        self.suppress_for = None;
        self.refresh_suggestions();
        self.touch_rows();
    }

    fn switch_to_session(&mut self, dir: PathBuf) {
        if self.running {
            return;
        }
        self.dialog = None;
        self.abort_tx = None;
        let old = self.agent.take();
        drop(old);
        self.tasks = None;
        self.todos_dirty = true;
        self.input_queue.clear();
        self.session_dir = dir;
        match history::build_agent(&self.root, &self.settings, false, &self.session_dir) {
            Ok((agent, tasks)) => {
                let agent = Arc::new(tokio::sync::Mutex::new(agent));
                let loaded = {
                    let guard = agent.blocking_lock();
                    let result = History::from_session(guard.session());
                    let usage = guard.session().total_usage();
                    let stop = guard
                        .session()
                        .messages()
                        .iter()
                        .rev()
                        .find_map(|m| m.stop_reason);
                    (result, usage, stop)
                };
                match loaded.0 {
                    Ok((history, rows)) => {
                        self.install_agent(agent, tasks);
                        self.rows = rows;
                        self.history = history;
                        self.session_usage = loaded.1;
                        self.session_title_override = None;
                        self.metrics = Metrics::default();
                        self.scroll_from_bottom = 0;
                        self.transcript_cache = transcript::TranscriptCache::new();
                        self.prompt.mode = Mode::Normal;
                        self.prompt.editor.clear();
                        self.suppress_for = None;
                        self.refresh_suggestions();
                        self.touch_rows();
                    }
                    Err(error) => {
                        self.install_agent(agent, tasks);
                        self.push_row(ChatRow::new(
                            RowKind::Error,
                            format!("load transcript: {error}"),
                        ));
                    }
                }
            }
            Err(e) => self.push_row(ChatRow::new(RowKind::Error, format!("open session: {e}"))),
        }
    }

    fn rebuild_agent(&mut self, new_session: bool) {
        self.running = false;
        if self.agent.is_none() && !new_session {
            self.catalog = models::load();
            return;
        }
        self.abort_tx = None;
        let old = self.agent.take();
        drop(old);
        if new_session {
            self.input_queue.clear();
        }
        let result =
            history::build_agent(&self.root, &self.settings, new_session, &self.session_dir);
        match result {
            Ok((agent, tasks)) => {
                self.install_agent(Arc::new(tokio::sync::Mutex::new(agent)), tasks);
                if new_session {
                    self.rows.clear();
                    self.metrics = Metrics::default();
                    self.session_title_override = None;
                    self.scroll_from_bottom = 0;
                    self.transcript_cache = transcript::TranscriptCache::new();
                    self.touch_rows();
                }
            }
            Err(e) => self.push_row(ChatRow::new(
                RowKind::Error,
                format!("agent rebuild failed: {e}"),
            )),
        }
        self.catalog = models::load();
    }

    fn abort_run(&mut self) {
        if let Some(tx) = &self.abort_tx {
            let _ = tx.send(true);
        }
        self.prompt.interrupt_armed_until = None;
    }

    // -- model / thinking / settings --------------------------------------

    fn select_model(&mut self, provider_id: &str, model_id: &str) {
        if self.running {
            return;
        }
        self.settings.model = format!("{provider_id}/{model_id}");
        self.apply_settings_change();
    }

    fn set_thinking(&mut self, level: &str) {
        if self.running {
            return;
        }
        let model = self.settings.model.clone();
        self.settings
            .model_thinking_levels
            .get_or_insert_with(Default::default)
            .insert(model, level.to_string());
        self.apply_settings_change();
    }

    fn apply_settings_change(&mut self) {
        self.settings.save_default_if_missing();
        if let Err(e) = self.settings.save() {
            self.push_row(ChatRow::new(RowKind::Error, format!("settings save: {e}")));
        }
        self.rebuild_agent(false);
    }

    fn current_thinking(&self) -> String {
        if self
            .catalog
            .as_ref()
            .and_then(|c| models::find(c, &self.settings.model))
            .map(|(_, _, m)| m.reasoning_not_supported)
            .unwrap_or(false)
        {
            return "off".into();
        }
        self.settings
            .model_thinking_levels
            .as_ref()
            .and_then(|m| m.get(&self.settings.model))
            .cloned()
            .or_else(|| self.settings.default_thinking_level.clone())
            .unwrap_or_else(|| "off".into())
    }

    fn effort_levels(&self) -> Vec<String> {
        self.catalog
            .as_ref()
            .and_then(|cat| {
                let (pid, id) = self.settings.model.split_once('/')?;
                let provider = cat.providers.get(pid)?;
                let model = provider.models.iter().find(|m| m.id == id)?;
                Some(models::thinking_levels(model, provider))
            })
            .filter(|levels| !levels.is_empty())
            .unwrap_or_else(|| {
                models::DEFAULT_EFFORTS
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            })
    }

    fn provider_available(
        &self,
        pid: &str,
        p: &models::ProviderEntry,
        auth: &feather::oauth::AuthStore,
    ) -> bool {
        feather::oauth::provider(pid).is_none()
            || feather::auth::credential_available(auth, pid, p.api_key.as_deref())
    }

    // -- submit / queue / drive -------------------------------------------

    fn push_user_row_from_message(&mut self, m: &Message) {
        let mut row = ChatRow::new(RowKind::User, m.text());
        row.timestamp_ms = Some(m.timestamp);
        row.images = m
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Image { media_type, data } => Some(RowImage {
                    media_type: media_type.clone(),
                    data: data.clone(),
                }),
                _ => None,
            })
            .collect();
        self.push_row(row);
    }

    fn drive_prepared(&mut self, message: Message) {
        let Some(agent) = self.agent.clone() else {
            self.push_row(ChatRow::new(RowKind::Error, "no agent"));
            return;
        };
        if let Some(tx) = &self.abort_tx {
            let _ = tx.send(false);
        }
        self.running = true;
        self.prompt.running = true;
        self.prompt.interrupt_armed_until = None;
        self.metrics.begin_run(Instant::now());
        let tx = self.ev_tx.clone();
        self.rt.spawn(history::drive_prompt(agent, message, tx));
        self.touch_rows();
    }

    fn drive_message(&mut self, message: Message) {
        self.push_user_row_from_message(&message);
        self.drive_prepared(message);
    }

    fn submit(&mut self) {
        if self.exit {
            return;
        }
        let raw = self.prompt.editor.text.clone();
        let trimmed = raw.trim();
        let skill_invocation = raw.starts_with("/skill:")
            || commands::parse(&raw).is_some_and(|p| p.name == "skill" && !p.rest.is_empty());
        if raw.starts_with('/') && !skill_invocation {
            self.prompt.editor.clear();
            self.suppress_for = None;
            self.refresh_suggestions();
            self.execute_command_line(&raw);
            return;
        }
        let text = if skill_invocation {
            match config::resources_for(&self.root, &self.home).expand_user_prompt(trimmed) {
                Ok(text) => text,
                Err(error) => {
                    self.push_row(ChatRow::new(RowKind::Error, error));
                    return;
                }
            }
        } else {
            trimmed.to_string()
        };
        if text.is_empty() {
            return;
        }
        self.prompt.editor.clear();
        self.prompt.placeholder_index = self.prompt.placeholder_index.wrapping_add(1);
        self.suppress_for = None;
        self.refresh_suggestions();
        self.scroll_from_bottom = 0;
        if self.running {
            let message = feather::mentions::message_from_mentions(&text, &self.root);
            self.input_queue.push(message, false);
            return;
        }
        if self.agent.is_none() && !self.ensure_agent() {
            self.prompt.editor.set(text);
            self.refresh_suggestions();
            return;
        }
        let mut row = ChatRow::new(RowKind::User, text.clone());
        row.timestamp_ms = Some(history::now_ms() as u64);
        self.push_row(row);
        let message = feather::mentions::message_from_mentions(&text, &self.root);
        self.drive_prepared(message);
    }

    fn submit_shell(&mut self) {
        let command = self.prompt.editor.text.trim().to_string();
        self.prompt.editor.clear();
        self.prompt.mode = Mode::Normal;
        self.suppress_for = None;
        self.refresh_suggestions();
        if command.is_empty() {
            return;
        }
        let args = serde_json::json!({
            "command": command,
            "description": "shell command",
        });
        let mut row = ChatRow::new(RowKind::Tool, "");
        row.tool_name = "bash".into();
        row.tool_args = types::tool_summary(&args);
        row.tool_detail = command.clone();
        row.tool_input = args.clone();
        row.streaming = true;
        row.started_at = Some(self.now_secs());
        let key = row.ui_key;
        self.push_row(row);
        self.scroll_from_bottom = 0;

        let tool = feather::bash::BashTool {
            timeout: Duration::from_secs(self.settings.bash.timeout_secs.clamp(1, 3600)),
            cwd: self.root.clone(),
        };
        let (abort_tx, abort_rx) = tokio::sync::watch::channel(false);
        let ops = self.ops_tx.clone();
        let start = Instant::now();
        self.rt.spawn(async move {
            use feather_core::tool::AgentTool;
            let _keep_abort_open = abort_tx;
            let outcome = tool.execute(args, abort_rx).await;
            let _ = ops.send(Op::ShellDone {
                key,
                text: outcome.text,
                is_error: outcome.is_error,
                elapsed: start.elapsed().as_secs_f64(),
            });
        });
    }

    // -- slash commands ----------------------------------------------------

    fn execute_command_line(&mut self, input: &str) {
        let Some(parsed) = commands::parse(input) else {
            return;
        };
        let name = parsed.name.as_str();
        let args = parsed.rest.trim().to_string();
        let allowed_running = matches!(
            name,
            "stop"
                | "help"
                | "thoughts"
                | "tools"
                | "verbosity"
                | "grouping"
                | "timestamps"
                | "status"
                | "cost"
        );
        if self.running && !allowed_running {
            self.push_row(ChatRow::new(
                RowKind::Error,
                "Stop the response before running this command.",
            ));
            return;
        }
        match name {
            "new" => self.start_new_session(),
            "resume" | "sessions" => self.open_sessions_dialog(),
            "rename" => {
                if args.is_empty() {
                    self.open_rename_dialog();
                } else {
                    self.rename_session(&args);
                }
            }
            "compact" => self.start_compact(),
            "rewind" | "undo" | "redo" => {
                if args.is_empty() {
                    self.open_rewind_dialog();
                } else {
                    match args.parse::<u64>() {
                        Ok(turn) => self.perform_rewind(turn),
                        Err(_) => {
                            self.push_row(ChatRow::new(RowKind::Error, "Usage: /rewind <request>"))
                        }
                    }
                }
            }
            "snapshot" => self.open_snapshot_dialog(),
            "export" => {
                if args.is_empty() {
                    self.push_row(ChatRow::new(RowKind::Error, "Usage: /export <path>"));
                } else {
                    self.export_transcript(&args);
                }
            }
            "model" => {
                if args.is_empty() {
                    self.open_models_dialog();
                } else if let Some((pid, _p, m)) =
                    self.catalog.as_ref().and_then(|c| models::find(c, &args))
                {
                    let pid = pid.to_string();
                    let id = m.id.clone();
                    self.select_model(&pid, &id);
                } else {
                    self.push_row(ChatRow::new(
                        RowKind::Error,
                        format!("Unknown model: {args}"),
                    ));
                }
            }
            "think" | "thinking" => {
                if args.is_empty() {
                    self.open_thinking_dialog();
                } else {
                    let level = if args == "med" {
                        "medium".to_string()
                    } else {
                        args.clone()
                    };
                    if self.effort_levels().iter().any(|v| v == &level) {
                        self.set_thinking(&level);
                    } else {
                        self.push_row(ChatRow::new(
                            RowKind::Error,
                            format!("Unsupported effort: {args}"),
                        ));
                    }
                }
            }
            "agent" => {
                if args.is_empty() {
                    self.open_agent_dialog();
                } else if args == "build" || args == "plan" {
                    self.agent_name = args.clone();
                } else {
                    self.push_row(ChatRow::new(
                        RowKind::Error,
                        format!("Unknown agent: {args}"),
                    ));
                }
            }
            "skill" => self.open_skill_dialog(),
            "proxy" => self.open_proxy_dialog(),
            "netlimit" => self.open_netlimit_dialog(),
            "status" => self.open_status_dialog(),
            "cost" => self.open_cost_dialog(),
            "tools" => self.open_tools_dialog(),
            "thoughts" => {
                self.show_thinking = !self.show_thinking;
                self.touch_rows();
            }
            "grouping" => {
                self.group_exploration = !self.group_exploration;
                self.touch_rows();
            }
            "verbosity" => {
                if args.is_empty() {
                    self.verbosity = match self.verbosity {
                        Verbosity::Low => Verbosity::Medium,
                        Verbosity::Medium => Verbosity::High,
                        Verbosity::High => Verbosity::Low,
                    };
                    self.touch_rows();
                } else {
                    match args.to_ascii_lowercase().as_str() {
                        "low" => {
                            self.verbosity = Verbosity::Low;
                            self.touch_rows();
                        }
                        "medium" | "med" => {
                            self.verbosity = Verbosity::Medium;
                            self.touch_rows();
                        }
                        "high" => {
                            self.verbosity = Verbosity::High;
                            self.touch_rows();
                        }
                        _ => self.push_row(ChatRow::new(
                            RowKind::Error,
                            format!("Unsupported verbosity: {args}"),
                        )),
                    }
                }
            }
            "timestamps" => {
                self.show_timestamps = !self.show_timestamps;
                self.touch_rows();
            }
            "help" => self.open_help_dialog(),
            "stop" => self.abort_run(),
            "quit" => self.exit = true,
            _ => self.push_row(ChatRow::new(
                RowKind::Error,
                format!("Unknown command /{name}. Use /help."),
            )),
        }
    }

    fn rename_session(&mut self, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        self.session_title_override = Some(title.to_string());
        self.push_row(ChatRow::new(
            RowKind::Notice,
            format!("Session renamed to {title}"),
        ));
    }

    fn export_transcript(&mut self, path: &str) {
        let mut out = String::new();
        for row in &self.rows {
            match row.kind {
                RowKind::User => {
                    out.push_str("## User\n");
                    out.push_str(&row.text);
                    out.push_str("\n\n");
                }
                RowKind::Assistant => {
                    if !row.thinking.is_empty() {
                        out.push_str("## Thinking\n");
                        out.push_str(&row.thinking);
                        out.push_str("\n\n");
                    }
                    if !row.text.is_empty() {
                        out.push_str("## Assistant\n");
                        out.push_str(&row.text);
                        out.push_str("\n\n");
                    }
                }
                RowKind::Tool => {
                    out.push_str(&format!("## Tool {}\n", row.tool_name));
                    if !row.tool_detail.is_empty() {
                        out.push_str(&format!("$ {}\n", row.tool_detail));
                    }
                    if let Some(output) = &row.tool_output {
                        out.push_str(output);
                        out.push('\n');
                    }
                    out.push('\n');
                }
                RowKind::Notice => {
                    out.push_str(&format!("> {}\n\n", row.text));
                }
                RowKind::Error => {
                    out.push_str(&format!("! {}\n\n", row.text));
                }
            }
        }
        let target = PathBuf::from(path);
        let target = if target.is_absolute() {
            target
        } else {
            self.root.join(target)
        };
        match std::fs::write(&target, out) {
            Ok(()) => self.push_row(ChatRow::new(
                RowKind::Notice,
                format!("Exported transcript to {}", target.display()),
            )),
            Err(e) => self.push_row(ChatRow::new(RowKind::Error, format!("export failed: {e}"))),
        }
    }

    fn start_compact(&mut self) {
        if self.running {
            self.push_row(ChatRow::new(
                RowKind::Error,
                "Stop the response before running this command.",
            ));
            return;
        }
        let Some(agent) = self.agent.clone() else {
            self.push_row(ChatRow::new(RowKind::Error, "No active session"));
            return;
        };
        let ops = self.ops_tx.clone();
        self.rt.spawn(async move {
            let result = {
                let mut guard = agent.lock().await;
                guard.compact("manual").await.map_err(|e| e.to_string())
            };
            let _ = ops.send(Op::Compact(result));
        });
    }

    fn perform_rewind(&mut self, turn: u64) {
        let Some(agent) = self.agent.clone() else {
            self.push_row(ChatRow::new(RowKind::Error, "No active session"));
            return;
        };
        let result: Result<(History, Vec<ChatRow>), String> = (|| {
            let mut guard = agent.try_lock().map_err(|_| "Agent is busy".to_string())?;
            guard
                .session_mut()
                .rewind_to(turn)
                .map_err(|e| e.to_string())?;
            History::from_session(guard.session())
        })();
        match result {
            Ok((history, rows)) => {
                self.history = history;
                self.rows = rows;
                self.scroll_from_bottom = 0;
                self.transcript_cache = transcript::TranscriptCache::new();
                self.refresh_session_stats();
                self.touch_rows();
                self.push_row(ChatRow::new(
                    RowKind::Notice,
                    format!(
                        "Rewound LLM context to request {turn}. Original conversation is retained in history."
                    ),
                ));
            }
            Err(e) => self.push_row(ChatRow::new(RowKind::Error, e)),
        }
    }

    // -- dialog builders ---------------------------------------------------

    fn open_palette(&mut self) {
        let items = commands::palette_items()
            .into_iter()
            .map(|(label, desc)| {
                let id = label.trim_start_matches('/').to_string();
                let search = format!("{label} {desc}");
                DialogItem {
                    id,
                    title: label,
                    description: desc,
                    category: String::new(),
                    search,
                    footer: String::new(),
                }
            })
            .collect();
        let mut state = DialogState::select("Commands", items);
        state.description = "Run a command".into();
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_MEDIUM;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Palette,
        });
    }

    fn open_help_dialog(&mut self) {
        let mut items = Vec::new();
        for command in commands::all().into_iter().filter(|c| !c.hidden) {
            items.push(info_item_cat(
                "Commands",
                command.usage(),
                command.description.clone(),
            ));
        }
        let keys: [(&str, &str); 22] = [
            ("enter", "send prompt / accept"),
            ("shift+enter, ctrl+j", "insert newline"),
            ("tab", "accept suggestion"),
            ("esc", "interrupt, cancel or exit shell"),
            ("ctrl+c", "clear input, then quit"),
            ("ctrl+d", "delete character, quit on empty"),
            ("ctrl+p", "command palette"),
            ("ctrl+o", "switch session"),
            ("ctrl+z / ctrl+y", "undo / redo input"),
            ("ctrl+w", "delete word"),
            ("ctrl+a / ctrl+e", "line start / end"),
            ("ctrl+k / ctrl+u", "kill to line end / start"),
            ("!", "shell mode on empty prompt"),
            ("ctrl+x n", "new session"),
            ("ctrl+x l", "session list"),
            ("ctrl+x m", "model list"),
            ("ctrl+x b", "toggle sidebar"),
            ("ctrl+x c", "compact session"),
            ("ctrl+x s", "status"),
            ("ctrl+x a", "agents"),
            ("pageup / pagedown", "scroll transcript"),
            ("home / end", "jump to top / latest"),
        ];
        for (key, action) in keys {
            items.push(info_item_cat("Keys", key, action));
        }
        let mut state = DialogState::info("Help", items);
        state.description = "Slash commands and keyboard shortcuts".into();
        state.width = DIALOG_WIDTH_MEDIUM;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Info,
        });
    }

    fn open_status_dialog(&mut self) {
        let model = self.settings.model.clone();
        let provider = match model.split_once('/') {
            Some((provider, _)) => provider.to_string(),
            None => self.settings.provider.clone(),
        };
        let thinking = self.current_thinking();
        self.refresh_active_cost();
        let limit = self.active_context_limit;
        let cost = cost_for_usage(self.active_cost.clone(), &self.session_usage);
        let mut items = Vec::new();
        items.push(info_item("Model", model.clone()));
        items.push(info_item("Provider", provider));
        items.push(info_item("Thinking", thinking));
        items.push(info_item("Agent", self.agent_name.clone()));
        items.push(info_item(
            "Session",
            if self.session_id.is_empty() {
                "not started yet".to_string()
            } else {
                self.session_id.clone()
            },
        ));
        if !self.session_dir.as_os_str().is_empty() {
            items.push(info_item(
                "Session dir",
                self.session_dir.display().to_string(),
            ));
        }
        items.push(info_item(
            "Context",
            format!(
                "{} / {} tokens",
                format::compact_number(self.session_context_tokens),
                format::compact_number(limit)
            ),
        ));
        items.push(info_item("Cost", format::money(cost)));
        items.push(info_item(
            "Proxy",
            proxy_label(&self.proxy_catalog.selected),
        ));
        items.push(info_item("Traffic", self.netlimit.label()));
        items.push(info_item("Directory", self.root.display().to_string()));
        let mut state = DialogState::info("Status", items);
        state.width = DIALOG_WIDTH_MEDIUM;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Info,
        });
    }

    fn open_cost_dialog(&mut self) {
        let usage = self.session_usage;
        self.refresh_active_cost();
        let mut items = Vec::new();
        items.push(info_item(
            "Session tokens",
            format!(
                "input {} · output {} · cache read {} · cache write {}",
                usage.input, usage.output, usage.cache_read, usage.cache_write
            ),
        ));
        items.push(info_item(
            "Prompt cache",
            match self.cache_hit_percent {
                Some(pct) => format!("{pct:.1}% served from cache"),
                None => "no billed request yet".to_string(),
            },
        ));
        let active_cost = self.active_cost.clone();
        let cost = cost_for_usage(active_cost.clone(), &usage);
        items.push(info_item(
            "Estimated cost",
            if active_cost.is_some() {
                format::money(cost)
            } else {
                "unknown pricing for this model".to_string()
            },
        ));
        items.push(info_item(
            "Context",
            format!("{} tokens", self.session_context_tokens),
        ));
        let mut state = DialogState::info("Cost", items);
        state.width = DIALOG_WIDTH_MEDIUM;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Info,
        });
    }

    fn open_tools_dialog(&mut self) {
        let Some(agent) = &self.agent else {
            self.push_row(ChatRow::new(
                RowKind::Notice,
                "No active session; tools appear after the first prompt.",
            ));
            return;
        };
        let Ok(guard) = agent.try_lock() else {
            self.push_row(ChatRow::new(RowKind::Error, "Agent is busy; try again"));
            return;
        };
        let mut items = Vec::new();
        for tool in guard.config().tools.iter() {
            let desc = tool.description.lines().next().unwrap_or("").to_string();
            items.push(info_item_cat("Tools", tool.name.clone(), desc));
        }
        drop(guard);
        if items.is_empty() {
            items.push(info_item("No tools", "This agent exposes no tools"));
        }
        let mut state = DialogState::info("Tools", items);
        state.width = DIALOG_WIDTH_MEDIUM;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Info,
        });
    }

    fn open_snapshot_dialog(&mut self) {
        let Some(agent) = &self.agent else {
            self.push_row(ChatRow::new(RowKind::Notice, "No active session."));
            return;
        };
        let labels = agent
            .try_lock()
            .map_err(|_| "Agent is busy".to_string())
            .and_then(|guard| {
                let Some(store) = guard.session().snapshots() else {
                    return Ok(Vec::new());
                };
                store.turn_labels(64).map_err(|e| e.to_string())
            });
        match labels {
            Ok(rows) if rows.is_empty() => {
                self.push_row(ChatRow::new(
                    RowKind::Notice,
                    "No snapshot turns yet. Snapshots are saved after each completed request.",
                ));
            }
            Ok(rows) => {
                let items = rows
                    .into_iter()
                    .map(|(turn, label)| info_item(format!("Turn {turn}"), label))
                    .collect();
                let mut state = DialogState::info("Snapshots", items);
                state.width = DIALOG_WIDTH_MEDIUM;
                self.dialog = Some(ActiveDialog {
                    state,
                    action: DialogAction::Info,
                });
            }
            Err(e) => self.push_row(ChatRow::new(RowKind::Error, format!("snapshots: {e}"))),
        }
    }

    fn open_sessions_dialog(&mut self) {
        if self.running {
            self.push_row(ChatRow::new(
                RowKind::Error,
                "Stop the response before switching sessions.",
            ));
            return;
        }
        let sessions = feather_core::session_catalog::list_sessions(&self.home, &self.root)
            .unwrap_or_default();
        let now = history::now_ms();
        let mut items = Vec::new();
        items.push(DialogItem {
            id: "__new__".into(),
            title: "New session".into(),
            description: "Start a fresh conversation".into(),
            category: String::new(),
            search: "new fresh session".into(),
            footer: String::new(),
        });
        for info in &sessions {
            items.push(DialogItem {
                id: info.dir.to_string_lossy().into_owned(),
                title: history::session_title(info),
                description: String::new(),
                category: String::new(),
                search: format!("{} {}", info.id, info.first_prompt),
                footer: history::relative_time(info.modified_ms, now),
            });
        }
        let current = if self.session_dir.as_os_str().is_empty() {
            "__new__".to_string()
        } else {
            self.session_dir.to_string_lossy().into_owned()
        };
        let selected = items
            .iter()
            .position(|i| i.id == current)
            .unwrap_or_else(|| if sessions.is_empty() { 0 } else { 1 });
        let mut state = DialogState::select("Sessions", items);
        state.description = "Select a session to resume".into();
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_MEDIUM;
        state.current_id = Some(current);
        state.selected = selected;
        state.footer = vec![
            ("enter".into(), "open".into()),
            ("del".into(), "delete".into()),
            ("esc".into(), "close".into()),
        ];
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Sessions,
        });
    }

    fn open_models_dialog(&mut self) {
        if self.running {
            self.push_row(ChatRow::new(
                RowKind::Error,
                "Stop the response before changing the model.",
            ));
            return;
        }
        self.catalog = models::load();
        let auth = feather::oauth::AuthStore::load();
        let mut items = Vec::new();
        if let Some(cat) = &self.catalog {
            for (pid, p) in &cat.providers {
                if !self.provider_available(pid, p, &auth) {
                    continue;
                }
                for m in &p.models {
                    let full = format!("{pid}/{}", m.id);
                    let description = m.name.clone().unwrap_or_default();
                    let search = format!("{full} {description} {pid}");
                    items.push(DialogItem {
                        id: full,
                        title: m.id.clone(),
                        description,
                        category: pid.clone(),
                        search,
                        footer: String::new(),
                    });
                }
            }
        }
        if items.is_empty() {
            let mut state = DialogState::info(
                "Models",
                vec![info_item(
                    "No models configured",
                    "Add a provider in the feather configuration first",
                )],
            );
            state.description = "Select a model".into();
            state.width = DIALOG_WIDTH_MEDIUM;
            self.dialog = Some(ActiveDialog {
                state,
                action: DialogAction::Info,
            });
            return;
        }
        let selected = items
            .iter()
            .position(|i| i.id == self.settings.model)
            .unwrap_or(0);
        let mut state = DialogState::select("Models", items);
        state.description = "Select a model".into();
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_MEDIUM;
        state.current_id = Some(self.settings.model.clone());
        state.selected = selected;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Models,
        });
    }

    fn open_thinking_dialog(&mut self) {
        if self.running {
            self.push_row(ChatRow::new(
                RowKind::Error,
                "Stop the response before changing reasoning effort.",
            ));
            return;
        }
        let current = self.current_thinking();
        let levels = self.effort_levels();
        let mut selected = 0;
        let items = levels
            .into_iter()
            .enumerate()
            .map(|(index, level)| {
                if level == current {
                    selected = index;
                }
                let search = level.clone();
                DialogItem {
                    id: level.clone(),
                    title: level,
                    description: String::new(),
                    category: String::new(),
                    search,
                    footer: String::new(),
                }
            })
            .collect();
        let mut state = DialogState::select("Thinking", items);
        state.description = format!("Reasoning effort for {}", self.settings.model);
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_SMALL;
        state.current_id = Some(current);
        state.selected = selected;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Thinking,
        });
    }

    fn open_agent_dialog(&mut self) {
        let mut items = Vec::new();
        for (id, desc) in [
            ("build", "Default agent with full tool access"),
            ("plan", "Planning agent"),
        ] {
            let search = format!("{id} {desc}");
            items.push(DialogItem {
                id: id.into(),
                title: id.into(),
                description: desc.into(),
                category: String::new(),
                search,
                footer: String::new(),
            });
        }
        let selected = items
            .iter()
            .position(|i| i.id == self.agent_name)
            .unwrap_or(0);
        let mut state = DialogState::select("Agent", items);
        state.description = "Switch the active agent".into();
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_SMALL;
        state.current_id = Some(self.agent_name.clone());
        state.selected = selected;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Agent,
        });
    }

    fn open_skill_dialog(&mut self) {
        let mut items = Vec::new();
        for skill in &self.resources.skills {
            let search = format!("{} {}", skill.name, skill.description);
            items.push(DialogItem {
                id: skill.name.clone(),
                title: skill.name.clone(),
                description: skill.description.clone(),
                category: String::new(),
                search,
                footer: String::new(),
            });
        }
        if items.is_empty() {
            self.push_row(ChatRow::new(
                RowKind::Notice,
                "No skills found in this workspace.",
            ));
            return;
        }
        let mut state = DialogState::select("Skills", items);
        state.description = "Choose a skill to run".into();
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_MEDIUM;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Skill,
        });
    }

    fn open_rename_dialog(&mut self) {
        let mut state = DialogState::prompt("Rename session", "Session title");
        state.description = "Shown at the top of the session sidebar".into();
        state.width = DIALOG_WIDTH_SMALL;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Rename,
        });
    }

    fn open_rewind_dialog(&mut self) {
        if self.running {
            self.push_row(ChatRow::new(
                RowKind::Error,
                "Stop the response before rewinding.",
            ));
            return;
        }
        let Some(agent) = self.agent.clone() else {
            self.push_row(ChatRow::new(RowKind::Error, "No active session"));
            return;
        };
        let guard = match agent.try_lock() {
            Ok(g) => g,
            Err(_) => {
                self.push_row(ChatRow::new(RowKind::Error, "Agent is busy"));
                return;
            }
        };
        let Some(store) = guard.session().snapshots().cloned() else {
            drop(guard);
            self.push_row(ChatRow::new(
                RowKind::Notice,
                "No snapshot store for this session.",
            ));
            return;
        };
        let current_turn = store.current_turn().ok().map(|t| t.to_string());
        let labels = store.turn_labels(128);
        drop(guard);
        match labels {
            Ok(rows) if rows.is_empty() => {
                self.push_row(ChatRow::new(
                    RowKind::Notice,
                    "No snapshot turns yet. Snapshots are saved after each completed request.",
                ));
            }
            Ok(rows) => {
                let items = rows
                    .into_iter()
                    .map(|(turn, label)| {
                        let search = format!("{turn} {label}");
                        DialogItem {
                            id: turn.to_string(),
                            title: format!("Turn {turn}"),
                            description: label,
                            category: String::new(),
                            search,
                            footer: String::new(),
                        }
                    })
                    .collect();
                let mut state = DialogState::select("Rewind", items);
                state.description = "Restore the conversation to an earlier request".into();
                state.placeholder = "Search…".into();
                state.width = DIALOG_WIDTH_MEDIUM;
                state.current_id = current_turn;
                self.dialog = Some(ActiveDialog {
                    state,
                    action: DialogAction::Rewind,
                });
            }
            Err(e) => self.push_row(ChatRow::new(RowKind::Error, format!("snapshots: {e}"))),
        }
    }

    fn build_proxy_dialog(&self) -> DialogState {
        let mut items = Vec::new();
        items.push(DialogItem {
            id: "direct".into(),
            title: "Direct".into(),
            description: "Connect without a proxy".into(),
            category: String::new(),
            search: "direct off none".into(),
            footer: String::new(),
        });
        for entry in &self.proxy_catalog.entries {
            let route_id = entry.endpoint.route.to_string();
            let title = match &entry.endpoint.route {
                Route::Proxy { url } => url
                    .strip_prefix("http://")
                    .or_else(|| url.strip_prefix("socks5h://"))
                    .unwrap_or(url)
                    .to_string(),
                Route::Direct => "Direct".into(),
            };
            let proto = protocol_label(&entry.endpoint.protocol);
            let state_label = if entry.manual {
                "manual"
            } else if entry.active {
                "active"
            } else {
                "saved"
            };
            let description = format!("{proto} proxy · {state_label}");
            let footer = if entry.manual {
                "manual".to_string()
            } else if entry.active {
                "active".to_string()
            } else {
                String::new()
            };
            let search = format!("{route_id} {title} {proto}");
            items.push(DialogItem {
                id: route_id,
                title,
                description,
                category: String::new(),
                search,
                footer,
            });
        }
        items.push(DialogItem {
            id: "__scan__".into(),
            title: "Scan for local proxies".into(),
            description: "Probe loopback ports and merge findings".into(),
            category: String::new(),
            search: "scan discovery refresh".into(),
            footer: String::new(),
        });
        let selected_id = match &self.proxy_catalog.selected {
            Route::Direct => "direct".to_string(),
            other => other.to_string(),
        };
        let selected = items.iter().position(|i| i.id == selected_id).unwrap_or(0);
        let mut state = DialogState::select("Proxy", items);
        state.description = self
            .proxy_catalog
            .error
            .clone()
            .unwrap_or_else(|| "Select the route for provider requests".into());
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_SMALL;
        state.current_id = Some(selected_id);
        state.selected = selected;
        state.footer = vec![
            ("enter".into(), "select".into()),
            ("del".into(), "remove".into()),
            ("esc".into(), "close".into()),
        ];
        state
    }

    fn open_proxy_dialog(&mut self) {
        self.proxy_catalog = feather::proxy::load(&self.home);
        let state = self.build_proxy_dialog();
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Proxy,
        });
    }

    fn open_proxy_dialog_from_catalog(&mut self) {
        let state = self.build_proxy_dialog();
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::Proxy,
        });
    }

    fn start_proxy_scan(&self) {
        let home = self.home.clone();
        let ops = self.ops_tx.clone();
        std::thread::spawn(move || {
            let found = feather::proxy::discover_for(&home);
            let catalog = feather::proxy::merge_discovered(&home, found);
            let _ = ops.send(Op::ProxyScan(catalog));
        });
    }

    fn open_netlimit_dialog(&mut self) {
        self.netlimit = feather::netlimit::load(&self.home);
        let current = self.netlimit.bytes_per_second;
        let mut items = Vec::new();
        let mut current_id = None;
        for (label, value) in feather::netlimit::SUGGESTED {
            if feather::netlimit::parse(value).is_ok_and(|bps| bps == current) {
                current_id = Some(value.to_string());
            }
            let search = format!("{label} {value}");
            items.push(DialogItem {
                id: value.to_string(),
                title: label.to_string(),
                description: value.to_string(),
                category: String::new(),
                search,
                footer: String::new(),
            });
        }
        items.push(DialogItem {
            id: "__custom__".into(),
            title: "Custom…".into(),
            description: self.netlimit.value_text(),
            category: String::new(),
            search: "custom".into(),
            footer: String::new(),
        });
        let mut state = DialogState::select("Traffic limit", items);
        state.description = format!("Current: {}", self.netlimit.label());
        state.placeholder = "Search…".into();
        state.width = DIALOG_WIDTH_SMALL;
        state.current_id = current_id;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::NetLimit,
        });
    }

    fn open_netlimit_custom_dialog(&mut self) {
        let mut state = DialogState::prompt("Traffic limit", self.netlimit.value_text());
        state.description = format!(
            "Current: {}. Enter a rate (512 KB, 2 MB, 0 to disable).",
            self.netlimit.label()
        );
        state.width = DIALOG_WIDTH_SMALL;
        self.dialog = Some(ActiveDialog {
            state,
            action: DialogAction::NetLimitCustom,
        });
    }

    // -- dialog input ------------------------------------------------------

    fn dialog_enter(&mut self) {
        let Some(ActiveDialog { state, action }) = self.dialog.take() else {
            return;
        };
        let selected = {
            let filtered = state.filtered();
            if filtered.contains(&state.selected) {
                state.selected_item().cloned()
            } else {
                filtered
                    .first()
                    .and_then(|index| state.items.get(*index))
                    .cloned()
            }
        };
        let query = state.query.trim().to_string();
        match action {
            DialogAction::Info => {}
            DialogAction::Palette => {
                if let Some(item) = selected {
                    let name = item.id.clone();
                    match commands::find(&name) {
                        Some(command) if command.args.is_some() => {
                            let text = format!("/{} ", command.name);
                            self.prompt.editor.set(text.clone());
                            self.suppress_for = Some(text);
                            self.refresh_suggestions();
                        }
                        _ => self.execute_command_line(&format!("/{name}")),
                    }
                }
            }
            DialogAction::Models => {
                if let Some(item) = selected {
                    if let Some((pid, mid)) = item.id.split_once('/') {
                        let (pid, mid) = (pid.to_string(), mid.to_string());
                        self.select_model(&pid, &mid);
                    }
                }
            }
            DialogAction::Thinking => {
                if let Some(item) = selected {
                    let level = item.id;
                    self.set_thinking(&level);
                }
            }
            DialogAction::Sessions => {
                if let Some(item) = selected {
                    if item.id == "__new__" {
                        self.start_new_session();
                    } else {
                        self.switch_to_session(PathBuf::from(item.id));
                    }
                }
            }
            DialogAction::Rewind => {
                if let Some(item) = selected {
                    if let Ok(turn) = item.id.parse::<u64>() {
                        self.perform_rewind(turn);
                    }
                }
            }
            DialogAction::Proxy => {
                if let Some(item) = selected {
                    if item.id == "__scan__" {
                        self.start_proxy_scan();
                        let mut state = state;
                        state.description = "Scanning local proxy ports…".into();
                        self.dialog = Some(ActiveDialog {
                            state,
                            action: DialogAction::Proxy,
                        });
                    } else if item.id == "direct" {
                        match feather::proxy::save_selection(&self.home, Route::Direct) {
                            Ok(catalog) => {
                                self.proxy_catalog = catalog;
                                self.push_row(ChatRow::new(
                                    RowKind::Notice,
                                    proxy_label(&self.proxy_catalog.selected),
                                ));
                            }
                            Err(e) => {
                                let mut state = state;
                                state.description = e;
                                self.dialog = Some(ActiveDialog {
                                    state,
                                    action: DialogAction::Proxy,
                                });
                            }
                        }
                    } else {
                        let route = self
                            .proxy_catalog
                            .entries
                            .iter()
                            .find(|entry| entry.endpoint.route.to_string() == item.id)
                            .map(|entry| entry.endpoint.route.clone());
                        if let Some(route) = route {
                            match feather::proxy::save_selection(&self.home, route) {
                                Ok(catalog) => {
                                    self.proxy_catalog = catalog;
                                    self.push_row(ChatRow::new(
                                        RowKind::Notice,
                                        proxy_label(&self.proxy_catalog.selected),
                                    ));
                                }
                                Err(e) => {
                                    let mut state = state;
                                    state.description = e;
                                    self.dialog = Some(ActiveDialog {
                                        state,
                                        action: DialogAction::Proxy,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            DialogAction::NetLimit => {
                if let Some(item) = selected {
                    if item.id == "__custom__" {
                        self.open_netlimit_custom_dialog();
                    } else {
                        let result = feather::netlimit::parse(&item.id)
                            .and_then(|bps| feather::netlimit::save(&self.home, bps));
                        match result {
                            Ok(limit) => {
                                self.netlimit = limit;
                                let label = self.netlimit.label();
                                self.push_row(ChatRow::new(RowKind::Notice, label));
                            }
                            Err(e) => {
                                let mut state = state;
                                state.description = e;
                                self.dialog = Some(ActiveDialog {
                                    state,
                                    action: DialogAction::NetLimit,
                                });
                            }
                        }
                    }
                }
            }
            DialogAction::NetLimitCustom => {
                if query.is_empty() {
                    return;
                }
                let result = feather::netlimit::parse(&query)
                    .and_then(|bps| feather::netlimit::save(&self.home, bps));
                match result {
                    Ok(limit) => {
                        self.netlimit = limit;
                        let label = self.netlimit.label();
                        self.push_row(ChatRow::new(RowKind::Notice, label));
                    }
                    Err(e) => {
                        let mut state = state;
                        state.description = e;
                        self.dialog = Some(ActiveDialog {
                            state,
                            action: DialogAction::NetLimitCustom,
                        });
                    }
                }
            }
            DialogAction::Skill => {
                if let Some(item) = selected {
                    let text = format!("/skill:{} ", item.id);
                    self.prompt.editor.set(text.clone());
                    self.suppress_for = Some(text);
                    self.refresh_suggestions();
                }
            }
            DialogAction::Agent => {
                if let Some(item) = selected {
                    self.agent_name = item.id;
                    let name = self.agent_name.clone();
                    self.push_row(ChatRow::new(RowKind::Notice, format!("Agent: {name}")));
                }
            }
            DialogAction::Rename => {
                if !query.is_empty() {
                    self.rename_session(&query);
                }
            }
            DialogAction::ConfirmDelete { dir, title } => {
                match feather_core::session_catalog::delete_session(&self.home, &dir) {
                    Ok(()) => {
                        self.push_row(ChatRow::new(
                            RowKind::Notice,
                            format!("Deleted session \"{title}\""),
                        ));
                        self.open_sessions_dialog();
                    }
                    Err(e) => {
                        self.push_row(ChatRow::new(RowKind::Error, format!("delete session: {e}")))
                    }
                }
            }
        }
    }

    fn dialog_delete(&mut self) {
        let Some(active) = self.dialog.as_ref() else {
            return;
        };
        let selected = active.state.selected_item().cloned();
        let action = active.action.clone();
        match action {
            DialogAction::Sessions => {
                let Some(item) = selected else {
                    return;
                };
                if item.id == "__new__" {
                    return;
                }
                let dir = PathBuf::from(&item.id);
                if !self.session_dir.as_os_str().is_empty() && dir == self.session_dir {
                    if let Some(active) = self.dialog.as_mut() {
                        active.state.description =
                            "This session is open. Start a new session, then delete it from history."
                                .into();
                    }
                    return;
                }
                let title = item.title.clone();
                let mut state = DialogState::confirm(
                    "Delete session",
                    format!("Delete \"{title}\"? This cannot be undone."),
                    "delete",
                );
                state.width = DIALOG_WIDTH_SMALL;
                self.dialog = Some(ActiveDialog {
                    state,
                    action: DialogAction::ConfirmDelete { dir, title },
                });
            }
            DialogAction::Proxy => {
                let Some(item) = selected else {
                    return;
                };
                if item.id == "direct" || item.id == "__scan__" {
                    return;
                }
                let route = self
                    .proxy_catalog
                    .entries
                    .iter()
                    .find(|entry| entry.endpoint.route.to_string() == item.id)
                    .map(|entry| entry.endpoint.route.clone());
                if let Some(route) = route {
                    match feather::proxy::remove(&self.home, route) {
                        Ok(catalog) => {
                            self.proxy_catalog = catalog;
                            self.open_proxy_dialog_from_catalog();
                        }
                        Err(e) => {
                            if let Some(active) = self.dialog.as_mut() {
                                active.state.description = e;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn dialog_cancel(&mut self) {
        if let Some(active) = self.dialog.take() {
            if matches!(active.action, DialogAction::ConfirmDelete { .. }) {
                self.open_sessions_dialog();
            }
        }
    }

    fn handle_dialog_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Ctrl+C always reaches the app-level handler so a dialog can never
        // trap the user (an open palette/help must not swallow an interrupt).
        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            self.dialog_cancel();
            self.handle_ctrl_c();
            return;
        }
        let is_info = self
            .dialog
            .as_ref()
            .map(|a| a.state.kind == dialogs::DialogKind::Info)
            .unwrap_or(false);
        match key.code {
            KeyCode::Esc => self.dialog_cancel(),
            KeyCode::Up => {
                if let Some(active) = self.dialog.as_mut() {
                    if is_info {
                        active.state.scroll = active.state.scroll.saturating_sub(1);
                    } else {
                        active.state.move_selection(-1);
                    }
                }
            }
            KeyCode::Down => {
                if let Some(active) = self.dialog.as_mut() {
                    if is_info {
                        active.state.scroll = active.state.scroll.saturating_add(1);
                    } else {
                        active.state.move_selection(1);
                    }
                }
            }
            KeyCode::Tab => {
                if let Some(active) = self.dialog.as_mut() {
                    active.state.move_selection(1);
                }
            }
            KeyCode::BackTab => {
                if let Some(active) = self.dialog.as_mut() {
                    active.state.move_selection(-1);
                }
            }
            KeyCode::PageUp => {
                if let Some(active) = self.dialog.as_mut() {
                    if is_info {
                        active.state.scroll = active.state.scroll.saturating_sub(8);
                    } else {
                        active.state.move_selection(-8);
                    }
                }
            }
            KeyCode::PageDown => {
                if let Some(active) = self.dialog.as_mut() {
                    if is_info {
                        active.state.scroll = active.state.scroll.saturating_add(8);
                    } else {
                        active.state.move_selection(8);
                    }
                }
            }
            KeyCode::Enter => {
                if !ctrl && !alt {
                    self.dialog_enter();
                }
            }
            KeyCode::Backspace => {
                if let Some(active) = self.dialog.as_mut() {
                    dialogs::dialog_backspace(&mut active.state);
                }
            }
            KeyCode::Delete => self.dialog_delete(),
            KeyCode::Char(c) if !ctrl && !alt => {
                if let Some(active) = self.dialog.as_mut() {
                    dialogs::dialog_push_char(&mut active.state, c);
                }
            }
            _ => {}
        }
    }

    // -- suggestions -------------------------------------------------------

    fn refresh_suggestions(&mut self) {
        let text = self.prompt.editor.text.clone();
        if self.suppress_for.as_deref() == Some(text.as_str()) {
            self.prompt.suggestions.clear();
            self.prompt.selected_suggestion = None;
            return;
        }
        self.suppress_for = None;
        if self.prompt.mode == Mode::Shell || text.contains('\n') || !text.starts_with('/') {
            self.prompt.suggestions.clear();
            self.prompt.selected_suggestion = None;
            return;
        }
        let mut out: Vec<(String, String)> = Vec::new();
        let rest = &text[1..];
        let has_space = rest.chars().any(|c| c.is_whitespace());
        if !has_space {
            out.extend(commands::suggestions(&text, 8));
            let lower = text.to_lowercase();
            let needle = lower[1..].to_string();
            for (cmd, desc) in self
                .resources
                .slash_completions(self.settings.subagent.enabled)
            {
                let lc = cmd.to_lowercase();
                if (lc.starts_with(&lower) || (!needle.is_empty() && lc.contains(&needle)))
                    && !out.iter().any(|(label, _)| label == &cmd)
                {
                    out.push((cmd, desc));
                }
            }
        } else if let Some(arg) = text.strip_prefix("/model ") {
            let q = arg.trim().to_lowercase();
            if let Some(cat) = &self.catalog {
                for (pid, provider) in &cat.providers {
                    for model in &provider.models {
                        let full = format!("{pid}/{}", model.id);
                        if q.is_empty()
                            || full.to_lowercase().contains(&q)
                            || model.id.to_lowercase().contains(&q)
                        {
                            let desc = model.name.clone().unwrap_or_else(|| pid.clone());
                            out.push((format!("/model {full}"), desc));
                        }
                    }
                }
            }
        } else if let Some(arg) = text
            .strip_prefix("/think ")
            .or_else(|| text.strip_prefix("/thinking "))
        {
            let q = arg.trim().to_lowercase();
            for level in self.effort_levels() {
                if level.starts_with(&q) {
                    out.push((format!("/think {level}"), "reasoning effort".into()));
                }
            }
        }
        out.truncate(8);
        let previous = self.prompt.selected_suggestion.unwrap_or(0);
        self.prompt.suggestions = out;
        self.prompt.selected_suggestion = if self.prompt.suggestions.is_empty() {
            None
        } else {
            Some(previous.min(self.prompt.suggestions.len() - 1))
        };
    }

    fn after_edit(&mut self) {
        self.suppress_for = None;
        self.refresh_suggestions();
    }

    fn move_suggestion(&mut self, delta: i32) {
        let len = self.prompt.suggestions.len();
        if len == 0 {
            return;
        }
        let current = self.prompt.selected_suggestion.unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(len as i32) as usize;
        self.prompt.selected_suggestion = Some(next);
    }

    fn accept_suggestion(&mut self) {
        let Some(index) = self.prompt.selected_suggestion else {
            return;
        };
        let Some((label, _)) = self.prompt.suggestions.get(index).cloned() else {
            return;
        };
        let text = if label.starts_with("/model ") || label.starts_with("/think ") {
            label.clone()
        } else {
            let name = label.trim_start_matches('/');
            match commands::find(name) {
                Some(command) if command.args.is_some() => format!("{label} "),
                _ => label.clone(),
            }
        };
        self.prompt.editor.set(text.clone());
        self.suppress_for = Some(text);
        self.refresh_suggestions();
    }

    // -- key handling ------------------------------------------------------

    fn handle_escape(&mut self) {
        if self.prompt.mode == Mode::Shell {
            self.prompt.mode = Mode::Normal;
            self.prompt.esc_armed_until = None;
            self.refresh_suggestions();
            return;
        }
        if !self.prompt.suggestions.is_empty() {
            self.suppress_for = Some(self.prompt.editor.text.clone());
            self.refresh_suggestions();
            return;
        }
        if self.running {
            if let Some(until) = self.prompt.interrupt_armed_until {
                if Instant::now() < until {
                    self.abort_run();
                    return;
                }
            }
            self.prompt.interrupt_armed_until = Some(Instant::now() + Duration::from_secs(5));
        }
    }

    fn handle_ctrl_c(&mut self) {
        if !self.prompt.editor.is_empty() {
            self.prompt.editor.clear();
            self.suppress_for = None;
            self.refresh_suggestions();
            return;
        }
        if self.running {
            self.abort_run();
            return;
        }
        if self.prompt.mode == Mode::Shell {
            self.prompt.mode = Mode::Normal;
            self.refresh_suggestions();
            return;
        }
        self.exit = true;
    }

    fn insert_newline(&mut self) {
        self.prompt.editor.insert_char('\n');
        self.after_edit();
    }

    fn delete_word_back(&mut self) {
        self.prompt.editor.move_cursor(Dir::WordLeft);
        let start = self.prompt.editor.cursor;
        // Recompute from the end of the word we just left: move back to the old
        // offset by walking forward over the word.
        let old = self.prompt.editor.text.len().min(
            start
                + self.prompt.editor.text[start..]
                    .char_indices()
                    .take_while(|(_, ch)| !ch.is_whitespace())
                    .map(|(i, ch)| i + ch.len_utf8())
                    .last()
                    .unwrap_or(0),
        );
        let old = old.max(start);
        let count = self.prompt.editor.text[start..old].chars().count();
        self.prompt.editor.cursor = start;
        for _ in 0..count {
            self.prompt.editor.delete();
        }
        self.after_edit();
    }

    fn delete_word_forward(&mut self) {
        let old = self.prompt.editor.cursor;
        self.prompt.editor.move_cursor(Dir::WordRight);
        let new = self.prompt.editor.cursor;
        if new == old {
            return;
        }
        let count = self.prompt.editor.text[old..new].chars().count();
        self.prompt.editor.cursor = old;
        for _ in 0..count {
            self.prompt.editor.delete();
        }
        self.after_edit();
    }

    fn handle_escape_leader(&mut self) {
        self.leader_until = None;
    }

    fn handle_leader(&mut self, c: char) {
        match c {
            'n' => {
                if self.running {
                    self.push_row(ChatRow::new(
                        RowKind::Error,
                        "Stop the response before running this command.",
                    ));
                } else {
                    self.start_new_session();
                }
            }
            'l' => self.open_sessions_dialog(),
            'm' => self.open_models_dialog(),
            'b' => self.toggle_sidebar(),
            'c' => self.start_compact(),
            's' => self.open_status_dialog(),
            'a' => self.open_agent_dialog(),
            'q' => self.exit = true,
            _ => {}
        }
    }

    fn toggle_sidebar(&mut self) {
        let visible = self.sidebar_visible(self.last_term_width);
        self.sidebar_forced = Some(!visible);
    }

    fn page_scroll(&mut self, up: bool) {
        let page = self.last_viewport_h.saturating_sub(2).max(1);
        if up {
            self.scroll_from_bottom = (self.scroll_from_bottom + page).min(self.last_max_scroll);
        } else {
            self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(page);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        if self.dialog.is_some() {
            self.handle_dialog_key(key);
            return;
        }

        if let Some(until) = self.leader_until {
            if Instant::now() < until {
                if let KeyCode::Char(c) = key.code {
                    if !ctrl && !alt {
                        self.leader_until = None;
                        self.handle_leader(c.to_ascii_lowercase());
                        return;
                    }
                }
            }
            self.handle_escape_leader();
        }

        if ctrl && !alt {
            if let KeyCode::Char(c) = key.code {
                let lower = c.to_ascii_lowercase();
                match lower {
                    'x' => {
                        self.leader_until = Some(Instant::now() + Duration::from_secs(3));
                        return;
                    }
                    'c' => {
                        self.handle_ctrl_c();
                        return;
                    }
                    'd' => {
                        if self.prompt.editor.is_empty() && !self.running {
                            self.exit = true;
                        } else {
                            self.prompt.editor.delete();
                            self.after_edit();
                        }
                        return;
                    }
                    'p' => {
                        self.open_palette();
                        return;
                    }
                    'o' => {
                        self.open_sessions_dialog();
                        return;
                    }
                    'j' => {
                        self.insert_newline();
                        return;
                    }
                    'a' => {
                        self.prompt.editor.move_cursor(Dir::Home);
                        self.after_edit();
                        return;
                    }
                    'e' => {
                        self.prompt.editor.move_cursor(Dir::End);
                        self.after_edit();
                        return;
                    }
                    'b' => {
                        self.prompt.editor.move_cursor(Dir::Left);
                        self.after_edit();
                        return;
                    }
                    'f' => {
                        self.prompt.editor.move_cursor(Dir::Right);
                        self.after_edit();
                        return;
                    }
                    'z' => {
                        self.prompt.editor.undo();
                        self.after_edit();
                        return;
                    }
                    'y' => {
                        self.prompt.editor.redo();
                        self.after_edit();
                        return;
                    }
                    'k' => {
                        self.prompt.editor.kill_to_line_end();
                        self.after_edit();
                        return;
                    }
                    'u' => {
                        self.prompt.editor.kill_to_line_start();
                        self.after_edit();
                        return;
                    }
                    'w' | 'h' => {
                        self.delete_word_back();
                        return;
                    }
                    _ => {}
                }
            }
            match key.code {
                KeyCode::Left => {
                    self.prompt.editor.move_cursor(Dir::WordLeft);
                    self.after_edit();
                    return;
                }
                KeyCode::Right => {
                    self.prompt.editor.move_cursor(Dir::WordRight);
                    self.after_edit();
                    return;
                }
                KeyCode::Backspace => {
                    self.delete_word_back();
                    return;
                }
                _ => {}
            }
        }

        if alt {
            if let KeyCode::Char(c) = key.code {
                match c.to_ascii_lowercase() {
                    'b' => {
                        self.prompt.editor.move_cursor(Dir::WordLeft);
                        self.after_edit();
                        return;
                    }
                    'f' => {
                        self.prompt.editor.move_cursor(Dir::WordRight);
                        self.after_edit();
                        return;
                    }
                    'd' => {
                        self.delete_word_forward();
                        return;
                    }
                    _ => {}
                }
            }
            if matches!(key.code, KeyCode::Enter) {
                self.insert_newline();
                return;
            }
        }

        match key.code {
            KeyCode::Char(c) => {
                if ctrl || alt {
                    return;
                }
                if c == '!' && self.prompt.mode == Mode::Normal && self.prompt.editor.is_empty() {
                    self.prompt.mode = Mode::Shell;
                    self.prompt.placeholder_index = self.prompt.placeholder_index.wrapping_add(1);
                    self.prompt.esc_armed_until = None;
                    self.after_edit();
                    return;
                }
                self.prompt.editor.insert_char(c);
                self.after_edit();
            }
            KeyCode::Enter => {
                if shift || alt || ctrl {
                    self.insert_newline();
                } else if !self.prompt.suggestions.is_empty() {
                    self.accept_suggestion();
                } else if self.prompt.mode == Mode::Shell {
                    self.submit_shell();
                } else {
                    self.submit();
                }
            }
            KeyCode::Tab => {
                if !self.prompt.suggestions.is_empty() {
                    self.accept_suggestion();
                }
            }
            KeyCode::BackTab => self.move_suggestion(-1),
            KeyCode::Backspace => {
                self.prompt.editor.backspace();
                self.after_edit();
            }
            KeyCode::Delete => {
                self.prompt.editor.delete();
                self.after_edit();
            }
            KeyCode::Up => {
                if !self.prompt.suggestions.is_empty() {
                    self.move_suggestion(-1);
                } else {
                    self.prompt.editor.move_cursor(Dir::Up);
                    self.after_edit();
                }
            }
            KeyCode::Down => {
                if !self.prompt.suggestions.is_empty() {
                    self.move_suggestion(1);
                } else {
                    self.prompt.editor.move_cursor(Dir::Down);
                    self.after_edit();
                }
            }
            KeyCode::Left => {
                self.prompt.editor.move_cursor(Dir::Left);
                self.after_edit();
            }
            KeyCode::Right => {
                self.prompt.editor.move_cursor(Dir::Right);
                self.after_edit();
            }
            KeyCode::Home => {
                self.scroll_from_bottom = self.last_max_scroll;
            }
            KeyCode::End => {
                self.scroll_from_bottom = 0;
            }
            KeyCode::Esc => self.handle_escape(),
            KeyCode::PageUp => self.page_scroll(true),
            KeyCode::PageDown => self.page_scroll(false),
            KeyCode::F(1) => self.open_help_dialog(),
            _ => {}
        }
    }

    fn handle_paste(&mut self, text: String) {
        if let Some(active) = self.dialog.as_mut() {
            for ch in text.chars() {
                if ch == '\n' || ch == '\r' {
                    continue;
                }
                dialogs::dialog_push_char(&mut active.state, ch);
            }
            return;
        }
        self.prompt.editor.insert_str(&text);
        self.after_edit();
    }

    fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        if self.dialog.is_some() {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if self.session_view() {
                    self.scroll_from_bottom =
                        (self.scroll_from_bottom + 3).min(self.last_max_scroll);
                }
            }
            MouseEventKind::ScrollDown => {
                if self.session_view() {
                    self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(3);
                }
            }
            _ => {}
        }
    }

    fn handle_event(&mut self, ev: Event) {
        match ev {
            Event::Key(key) => self.handle_key(key),
            Event::Paste(text) => self.handle_paste(text),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Resize(_, _) => self.dirty = true,
            _ => {}
        }
    }

    // -- agent events ------------------------------------------------------

    fn ensure_streaming_row(&mut self) -> &mut ChatRow {
        let started = self.now_secs();
        let index = self
            .rows
            .iter()
            .rposition(|r| r.kind == RowKind::Assistant && r.streaming)
            .unwrap_or_else(|| {
                let mut row = ChatRow::new(RowKind::Assistant, "");
                row.streaming = true;
                row.started_at = Some(started);
                self.rows.push(row);
                self.rows.len() - 1
            });
        &mut self.rows[index]
    }

    fn on_agent_event(&mut self, ev: AgentEvent) {
        let now = Instant::now();
        let wall = self.now_secs();
        match ev {
            AgentEvent::AuditCommitted { raw_before } => {
                self.history.committed(raw_before, &self.rows);
            }
            AgentEvent::TurnStart(_) => {
                for row in &mut self.rows {
                    if row.kind == RowKind::Assistant {
                        row.streaming = false;
                    }
                }
                self.metrics.begin_turn(now);
                self.touch_rows();
            }
            AgentEvent::ResponseReset {
                attempt,
                max_attempts,
                delay_ms,
                reason,
            } => {
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .rev()
                    .find(|r| r.kind == RowKind::Assistant && r.streaming)
                {
                    row.text.clear();
                    row.thinking.clear();
                }
                self.metrics.begin_turn(now);
                self.push_row(ChatRow::new(
                    RowKind::Notice,
                    format!(
                        "Retry {}/{} in {}s · {reason}",
                        attempt.saturating_sub(1),
                        max_attempts.saturating_sub(1),
                        delay_ms / 1000
                    ),
                ));
            }
            AgentEvent::TextDelta(text) => {
                self.metrics.record_delta(text.chars().count(), now);
                self.ensure_streaming_row().text.push_str(&text);
                self.touch_rows();
            }
            AgentEvent::ThinkingDelta(text) => {
                self.metrics.record_delta(text.chars().count(), now);
                self.ensure_streaming_row().thinking.push_str(&text);
                self.touch_rows();
            }
            AgentEvent::AssistantMessage(message) => {
                if message.role == Role::User {
                    self.push_user_row_from_message(&message);
                    return;
                }
                let tokens = message.usage.map(|u| u.output);
                self.metrics.finish_turn(tokens, now);
                let text = message.text();
                let thinking = message.thinking();
                let elapsed = self.now_secs();
                let mut filled = false;
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .rev()
                    .find(|r| r.kind == RowKind::Assistant && r.streaming)
                {
                    row.text = text.clone();
                    row.thinking = thinking.clone();
                    row.streaming = false;
                    row.model = message.model.clone();
                    row.timestamp_ms = Some(message.timestamp);
                    row.stop_reason = message.stop_reason;
                    row.output_tokens = tokens;
                    if let Some(start) = row.started_at {
                        row.elapsed = Some((elapsed - start).max(0.0));
                    }
                    filled = true;
                }
                if !filled && (!text.is_empty() || !thinking.is_empty()) {
                    let mut row = ChatRow::new(RowKind::Assistant, text);
                    row.thinking = thinking;
                    row.model = message.model.clone();
                    row.timestamp_ms = Some(message.timestamp);
                    row.stop_reason = message.stop_reason;
                    row.output_tokens = tokens;
                    self.rows.push(row);
                }
                self.history.durable_tail_changed();
                self.touch_rows();
            }
            AgentEvent::ToolStart { call } => {
                for row in &mut self.rows {
                    if row.kind == RowKind::Assistant && !row.text.is_empty() {
                        row.streaming = false;
                    }
                }
                let mut row = ChatRow::new(RowKind::Tool, "");
                row.tool_name = call.name.clone();
                row.tool_args = types::tool_subject(&call.name, &call.arguments, None, None)
                    .unwrap_or_else(|| types::tool_summary(&call.arguments));
                row.tool_detail = types::tool_detail(&call.name, &call.arguments);
                row.tool_input = call.arguments.clone();
                row.expanded = self.expand_tools;
                row.tool_id = Some(call.id);
                row.started_at = Some(wall);
                row.streaming = true;
                self.rows.push(row);
                self.touch_rows();
            }
            AgentEvent::ToolProgress { call, text } => {
                let text = types::truncate_owned(text, 20_000);
                let mut changed = false;
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .rev()
                    .find(|r| r.tool_id.as_deref() == Some(call.id.as_str()))
                {
                    row.tool_output = Some(text);
                    changed = true;
                }
                if changed {
                    self.touch_rows();
                }
            }
            AgentEvent::ToolEnd {
                call,
                text,
                is_error,
                details,
            } => {
                let text = types::truncate_owned(text, 20_000);
                let resolved =
                    types::tool_subject(&call.name, &call.arguments, details.as_ref(), Some(&text));
                let mut found = false;
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .rev()
                    .find(|r| r.tool_id.as_deref() == Some(call.id.as_str()))
                {
                    row.tool_output = Some(text.clone());
                    row.tool_error = is_error;
                    row.tool_details = details.clone();
                    row.streaming = false;
                    if let Some(start) = row.started_at {
                        row.elapsed = Some((wall - start).max(0.0));
                    }
                    if let Some(subject) = &resolved {
                        row.tool_args = subject.clone();
                    }
                    found = true;
                }
                if !found {
                    let mut row = ChatRow::new(RowKind::Tool, "");
                    row.tool_name = call.name.clone();
                    row.tool_id = Some(call.id);
                    row.tool_args =
                        resolved.unwrap_or_else(|| types::tool_summary(&call.arguments));
                    row.tool_detail = types::tool_detail(&call.name, &call.arguments);
                    row.tool_input = call.arguments.clone();
                    row.tool_output = Some(text);
                    row.tool_error = is_error;
                    row.tool_details = details;
                    row.elapsed = Some(0.0);
                    self.rows.push(row);
                }
                if matches!(
                    call.name.as_str(),
                    "task_create"
                        | "task_update"
                        | "task_list"
                        | "TaskCreate"
                        | "TaskUpdate"
                        | "TaskList"
                ) {
                    self.todos_dirty = true;
                }
                self.history.durable_tail_changed();
                self.touch_rows();
            }
            AgentEvent::Notice(note) => self.push_row(ChatRow::new(RowKind::Notice, note)),
            AgentEvent::Error(error) => self.push_row(ChatRow::new(RowKind::Error, error)),
            AgentEvent::CompactionDone {
                tokens_before,
                tokens_after,
                chars_saved,
            } => {
                if chars_saved > 0 && tokens_after < tokens_before {
                    self.push_row(ChatRow::new(
                        RowKind::Notice,
                        format!(
                            "Context compacted · {tokens_before} → {tokens_after} estimated tokens · {chars_saved} characters saved"
                        ),
                    ));
                }
            }
            AgentEvent::TurnEnd(_) => {}
            AgentEvent::RunEnd(_) => {
                for row in &mut self.rows {
                    row.streaming = false;
                }
                self.touch_rows();
            }
        }
        self.prompt.running = self.running;
    }

    fn handle_run_done(&mut self, res: Result<feather_core::RunResult, String>) {
        for row in &mut self.rows {
            row.streaming = false;
        }
        self.running = false;
        self.prompt.running = false;
        self.prompt.interrupt_armed_until = None;
        self.metrics.finish_run(Instant::now());
        match res {
            Ok(result) => {
                self.history.durable_tail_changed();
                if let Some(last) = self.rows.last_mut() {
                    last.streaming = false;
                }
                self.refresh_session_stats();
                if matches!(result.stop_reason, StopReason::Error) {
                    if self.input_queue.pending() > 0 {
                        let count = self.input_queue.pending();
                        self.push_row(ChatRow::new(
                            RowKind::Notice,
                            format!(
                                "Kept {count} queued prompt(s). They will start automatically after your next successful turn — switch model or send a message to continue."
                            ),
                        ));
                    }
                } else if !matches!(result.stop_reason, StopReason::Aborted) {
                    if let Some(message) = self.input_queue.pop_follow_up() {
                        self.drive_message(message);
                    }
                }
            }
            Err(e) => {
                self.push_row(ChatRow::new(RowKind::Error, e));
                self.refresh_session_stats();
            }
        }
        self.touch_rows();
    }

    fn rebuild_transcript_now(&mut self) -> bool {
        let Some(agent) = self.agent.clone() else {
            return true;
        };
        let Ok(guard) = agent.try_lock() else {
            return false;
        };
        match History::from_session(guard.session()) {
            Ok((history, rows)) => {
                self.history = history;
                self.rows = rows;
                self.rebuild_pending = false;
                self.refresh_session_stats();
                self.touch_rows();
            }
            Err(error) => {
                self.rebuild_pending = false;
                self.push_row(ChatRow::new(
                    RowKind::Error,
                    format!("rebuild transcript: {error}"),
                ));
            }
        }
        true
    }

    // -- draining ----------------------------------------------------------

    fn drain_ops(&mut self) -> bool {
        let mut any = false;
        while let Ok(op) = self.ops_rx.try_recv() {
            any = true;
            match op {
                Op::Compact(result) => {
                    match result {
                        Ok(saved) => {
                            if saved == 0 {
                                self.push_row(ChatRow::new(
                                    RowKind::Notice,
                                    "Nothing to compact — the context already fits.",
                                ));
                            } else {
                                self.push_row(ChatRow::new(
                                    RowKind::Notice,
                                    format!("Compacted · {saved} characters saved"),
                                ));
                            }
                        }
                        Err(e) => {
                            self.push_row(ChatRow::new(RowKind::Error, format!("compact: {e}")))
                        }
                    }
                    self.refresh_session_stats();
                }
                Op::ProxyScan(catalog) => {
                    let error = catalog.error.clone();
                    self.proxy_catalog = catalog;
                    if let Some(error) = error {
                        self.push_row(ChatRow::new(RowKind::Error, format!("proxy: {error}")));
                    } else if matches!(
                        self.dialog.as_ref().map(|d| &d.action),
                        Some(DialogAction::Proxy)
                    ) {
                        self.open_proxy_dialog_from_catalog();
                    } else {
                        self.push_row(ChatRow::new(RowKind::Notice, "Proxy scan finished"));
                    }
                }
                Op::ShellDone {
                    key,
                    text,
                    is_error,
                    elapsed,
                } => {
                    let text = types::truncate_owned(text, 20_000);
                    let mut changed = false;
                    if let Some(row) = self.rows.iter_mut().find(|r| r.ui_key == key) {
                        row.tool_output = Some(text);
                        row.tool_error = is_error;
                        row.streaming = false;
                        row.elapsed = Some(elapsed);
                        changed = true;
                    }
                    if changed {
                        self.touch_rows();
                    }
                }
            }
        }
        any
    }

    fn drain_ui_events(&mut self) -> bool {
        let mut any = false;
        let mut count = 0;
        loop {
            match self.ev_rx.try_recv() {
                Ok(UiEvent::Agent(agent_ev)) => self.on_agent_event(agent_ev),
                Ok(UiEvent::EventsLost(n)) => {
                    if !self.rebuild_transcript_now() {
                        self.rebuild_pending = true;
                    }
                    self.push_row(ChatRow::new(
                        RowKind::Notice,
                        format!(
                            "The event stream fell behind and {n} updates were dropped; the transcript above was rebuilt from the session audit."
                        ),
                    ));
                }
                Ok(UiEvent::RunDone(res)) => self.handle_run_done(res),
                Err(_) => break,
            }
            any = true;
            count += 1;
            if count >= 4096 {
                break;
            }
        }
        if any {
            self.prompt.running = self.running;
            self.dirty = true;
        }
        if self.rebuild_pending {
            if self.rebuild_transcript_now() {
                any = true;
                self.dirty = true;
            }
        }
        any
    }

    fn poll_history(&mut self) -> bool {
        let mut changed = false;
        if self.history.poll(&mut self.rows) {
            changed = true;
        }
        if let Some(error) = self.history.error.take() {
            self.push_row(ChatRow::new(RowKind::Error, error));
            changed = true;
        }
        if self.last_max_scroll > 0
            && self.scroll_from_bottom >= self.last_max_scroll.saturating_sub(4)
            && self.history.remaining() > 0
            && !self.history.loading()
            && !self.rows.is_empty()
        {
            self.history.request_older();
        }
        if changed {
            self.touch_rows();
        }
        changed
    }

    // -- layout data -------------------------------------------------------

    fn location_label(&self) -> String {
        self.location_cache.clone()
    }

    fn prompt_meta(&self) -> PromptMeta {
        let (provider, model) = match self.settings.model.split_once('/') {
            Some((provider, model)) => (provider.to_string(), model.to_string()),
            None => (self.settings.provider.clone(), self.settings.model.clone()),
        };
        let thinking = self.current_thinking();
        let variant = if thinking == "off" {
            None
        } else {
            Some(thinking)
        };
        PromptMeta {
            agent: self.agent_name.clone(),
            auto: false,
            model,
            provider,
            variant,
            limit: None,
        }
    }

    fn sidebar_visible(&self, total_width: u16) -> bool {
        if !self.session_view() {
            return false;
        }
        match self.sidebar_forced {
            Some(false) => false,
            Some(true) => total_width >= 80,
            None => total_width > 120,
        }
    }

    fn sidebar_data(&mut self) -> SidebarData {
        self.refresh_active_cost();
        let limit = self.active_context_limit;
        let cost_usd = cost_for_usage(self.active_cost.clone(), &self.session_usage);
        let title = if let Some(title) = &self.session_title_override {
            title.clone()
        } else {
            let first = self
                .rows
                .iter()
                .find(|r| r.kind == RowKind::User)
                .map(|r| r.text.as_str())
                .unwrap_or_default();
            let title = first_line_chars(first, 60);
            if !title.is_empty() {
                title
            } else if !self.session_id.is_empty() {
                format!("Session {}", history::short_id(&self.session_id))
            } else {
                "New session".into()
            }
        };
        if self.todos_dirty {
            self.todos_snapshot = self
                .tasks
                .as_ref()
                .map(|store| {
                    store
                        .list()
                        .into_iter()
                        .map(|task| TodoItem {
                            content: if task.title.is_empty() {
                                task.description
                            } else {
                                task.title
                            },
                            status: match task.status.as_str() {
                                "in_progress" => TodoStatus::InProgress,
                                "done" | "completed" => TodoStatus::Completed,
                                "cancelled" => TodoStatus::Cancelled,
                                _ => TodoStatus::Pending,
                            },
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.todos_dirty = false;
        }
        let todos = self.todos_snapshot.clone();
        SidebarData {
            title,
            context_tokens: self.session_context_tokens,
            context_limit: limit,
            context_percent: None,
            cost_usd,
            cache_hit_percent: self.cache_hit_percent,
            todos,
            cwd: Some(self.root.display().to_string()),
            home: Some(os_home().display().to_string()),
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }
    }

    // -- rendering ---------------------------------------------------------

    fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.last_term_width = area.width;
        let theme = self.theme;
        ui::fill(buf, area, theme.bg_base);
        if area.width == 0 || area.height == 0 {
            return;
        }
        self.prompt.running = self.running;
        self.prompt.location = Some(self.location_label());
        let meta = self.prompt_meta();

        if self.session_view() {
            let sidebar_visible = self.sidebar_visible(area.width);
            let sb_w = if sidebar_visible {
                sidebar::SIDEBAR_WIDTH.min(area.width.saturating_sub(20))
            } else {
                0
            };
            let content = Rect::new(area.x, area.y, area.width.saturating_sub(sb_w), area.height);
            let prompt_w = content.width;
            let layout = prompt_view::layout_height(&self.prompt, &meta, prompt_w, area.height);
            let prompt_h = layout.height.min(content.height);
            let prompt_area = Rect::new(
                content.x,
                content.y + content.height.saturating_sub(prompt_h),
                prompt_w,
                prompt_h,
            );
            let pad = if content.width < 44 { 1u16 } else { 2u16 };
            let inner_w = content.width.saturating_sub(pad.saturating_mul(2));
            let trans_top = content.y;
            let trans_bottom = prompt_area.y.saturating_sub(1).max(trans_top);
            let trans_h = trans_bottom.saturating_sub(trans_top);
            let trans_area = Rect::new(content.x + pad, trans_top, inner_w, trans_h);
            let mut max_scroll = 0usize;
            if trans_area.width > 0 && trans_area.height > 0 {
                let trans_w = trans_area.width as usize;
                let opts = ViewOptions {
                    thinking_visible: self.show_thinking,
                    group_exploration: self.group_exploration,
                    verbosity: self.verbosity,
                    show_timestamps: self.show_timestamps,
                    animations: true,
                    width: trans_w,
                };
                let expanded = |_: u64| -> Option<bool> { None };
                let at_bottom = self.scroll_from_bottom == 0;
                {
                    let transcript = self.transcript_cache.update(&self.rows, &opts, &expanded);
                    max_scroll = transcript
                        .rows
                        .len()
                        .saturating_sub(trans_area.height as usize);
                    if self.scroll_from_bottom > max_scroll {
                        self.scroll_from_bottom = max_scroll;
                    }
                    let scroll = max_scroll.saturating_sub(self.scroll_from_bottom);
                    self.first_visible_key = transcript
                        .anchors
                        .iter()
                        .find(|(_, start, count)| start + count > scroll)
                        .map(|(key, _, _)| *key);
                    transcript::draw_transcript(buf, trans_area, transcript, scroll, &self.theme);
                }
                self.at_bottom = at_bottom;
                let scrolling_down = self.scroll_from_bottom < self.last_scroll_from_bottom;
                self.last_scroll_from_bottom = self.scroll_from_bottom;
                // Offloading parity with the GUI frame loop: once the live tail
                // grows past the page budget (and we sit at the bottom), rebase
                // the durable suffix onto the bounded redb page; then release
                // fully older pages above the viewport while paging down.
                if self.history.bound_live_tail(&mut self.rows, at_bottom) {
                    self.dirty = true;
                }
                if !self.history.loading() && (scrolling_down || at_bottom) {
                    let evicted =
                        self.history
                            .evict_above(&mut self.rows, self.first_visible_key, at_bottom);
                    if evicted > 0 {
                        self.dirty = true;
                    }
                }
                self.last_viewport_h = trans_area.height as usize;
                self.last_max_scroll = max_scroll;
            } else {
                self.last_viewport_h = 1;
                self.last_max_scroll = 0;
            }
            if self.scroll_from_bottom > 0 && max_scroll > 0 && prompt_area.y > content.y {
                let text = "Jump to latest ↓";
                let tw = format::width(text) as u16;
                if content.width > tw + pad.saturating_add(1) {
                    let x = content.x + content.width - tw - pad;
                    let y = prompt_area.y - 1;
                    ui::put(
                        buf,
                        content,
                        x as i32,
                        y as i32,
                        text,
                        Some(theme.text_muted),
                        None,
                        false,
                        theme.text_base,
                        theme.bg_base,
                    );
                }
            }
            prompt_view::draw_prompt(buf, prompt_area, &self.prompt, &meta, &theme);
            if sidebar_visible && sb_w > 0 {
                let sb_area = Rect::new(
                    content.x + content.width,
                    area.y,
                    area.width - content.width,
                    area.height,
                );
                let data = self.sidebar_data();
                sidebar::draw_sidebar(buf, sb_area, &data, &theme);
            }
        } else {
            self.render_home(area, buf, &meta);
        }

        if let Some(active) = self.dialog.as_mut() {
            dialogs::draw_dialog(buf, area, &mut active.state, &self.theme);
        }
    }

    fn render_home(&mut self, area: Rect, buf: &mut Buffer, meta: &PromptMeta) {
        let theme = self.theme;
        let pad = if area.width < 44 { 1u16 } else { 2u16 };
        let inner_w = area.width.saturating_sub(pad.saturating_mul(2));
        let column_w = inner_w.min(75).max(1);
        let col_x = area.x + pad + inner_w.saturating_sub(column_w) / 2;
        let layout = prompt_view::layout_height(&self.prompt, meta, column_w, area.height);
        let prompt_h = layout.height.min(area.height);
        let kind = logo::variant(area.width, area.height);
        let logo_h = logo::logo_height(kind);
        let spacer = if logo_h > 0 { 1u16 } else { 0 };
        let total = logo_h + spacer + prompt_h;
        let top = area.y + area.height.saturating_sub(total) / 2;
        if logo_h > 0 && top + logo_h <= area.bottom() {
            let logo_w = logo_columns(kind);
            let lx = col_x + column_w.saturating_sub(logo_w) / 2;
            logo::draw_logo(buf, area, lx as i32, top as i32, &theme);
        }
        let prompt_y = (top + logo_h + spacer).min(area.y + area.height.saturating_sub(prompt_h));
        let prompt_area = Rect::new(col_x, prompt_y, column_w, prompt_h);
        prompt_view::draw_prompt(buf, prompt_area, &self.prompt, meta, &theme);
        if area.height >= 14 && area.width >= 44 {
            let version = format!("Feather {}", env!("CARGO_PKG_VERSION"));
            let vw = format::width(&version) as u16;
            let fy = area.y + area.height.saturating_sub(2);
            let fx = area.x + area.width.saturating_sub(pad + vw);
            ui::put(
                buf,
                area,
                fx as i32,
                fy as i32,
                &version,
                Some(theme.text_muted),
                None,
                false,
                theme.text_base,
                theme.bg_base,
            );
        }
    }

    /// Render one frame into a fixed-size buffer and return ANSI-colored text
    /// Set the prompt text (used by `--prompt` for scripted previews/tests).
    pub fn set_prompt_text(&mut self, text: &str) {
        self.prompt.editor.set(text.to_string());
        self.suppress_for = None;
        self.refresh_suggestions();
    }

    /// Submit the prompt currently in the editor, as pressing Enter would.
    pub fn submit_now(&mut self) {
        if self.prompt.mode == Mode::Shell {
            self.submit_shell();
        } else {
            self.submit();
        }
    }

    /// Pump background work until no run is active (or the deadline passes),
    /// rendering nothing. Returns true when the run finished cleanly.
    pub fn wait_until_idle(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.drain_ops();
            self.drain_ui_events();
            self.poll_history();
            if !self.running && self.ops_rx.is_empty() && self.ev_rx.is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return !self.running;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// Render one frame into a fixed-size buffer and return ANSI-colored text
    /// (used by `--snapshot` to preview the UI without a terminal).
    pub fn snapshot_ansi(&mut self, width: u16, height: u16) -> String {
        self.last_draw = Instant::now() - Duration::from_secs(2);
        self.refresh_suggestions();
        self.drain_ops();
        self.drain_ui_events();
        self.poll_history();
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        self.render(area, &mut buf);
        let mut out = String::new();
        let mut prev: Option<ratatui::style::Color> = None;
        for y in 0..height {
            // Wide symbols cover the following cell(s); skip them exactly like
            // ratatui's `Buffer::diff` so a real terminal and this snapshot agree.
            let mut covered = 0usize;
            for x in 0..width {
                let Some(cell) = buf.cell((x, y)) else {
                    continue;
                };
                if covered > 0 {
                    covered -= 1;
                    continue;
                }
                covered = unicode_width::UnicodeWidthStr::width(cell.symbol()).saturating_sub(1);
                if cell.skip {
                    continue;
                }
                let fg = if let ratatui::style::Color::Rgb(r, g, b) = cell.fg {
                    Some((r, g, b))
                } else {
                    None
                };
                let bg = if let ratatui::style::Color::Rgb(r, g, b) = cell.bg {
                    Some((r, g, b))
                } else {
                    None
                };
                let _ = (&mut prev, fg, bg);
                let mut sgr = String::from("\x1b[0");
                if cell.modifier.contains(ratatui::style::Modifier::BOLD) {
                    sgr.push_str(";1");
                }
                if cell.modifier.contains(ratatui::style::Modifier::DIM) {
                    sgr.push_str(";2");
                }
                if cell.modifier.contains(ratatui::style::Modifier::ITALIC) {
                    sgr.push_str(";3");
                }
                if cell.modifier.contains(ratatui::style::Modifier::UNDERLINED) {
                    sgr.push_str(";4");
                }
                if cell.modifier.contains(ratatui::style::Modifier::REVERSED) {
                    sgr.push_str(";7");
                }
                if let Some((r, g, b)) = fg {
                    sgr.push_str(&format!(";38;2;{r};{g};{b}"));
                }
                if let Some((r, g, b)) = bg {
                    sgr.push_str(&format!(";48;2;{r};{g};{b}"));
                }
                sgr.push('m');
                out.push_str(&sgr);
                out.push_str(cell.symbol());
            }
            out.push_str("\x1b[0m\n");
        }
        out
    }

    /// Resume the stored session in `dir` immediately, so a scripted prompt
    /// or the interactive loop runs against the loaded transcript rather than
    /// reloading (and discarding) rows after the fact.
    pub fn set_session_dir(&mut self, dir: PathBuf) {
        self.switch_to_session(dir);
    }

    // -- main loop ---------------------------------------------------------

    pub fn run(&mut self, terminal: &mut ratatui::DefaultTerminal) -> anyhow::Result<()> {
        self.last_draw = Instant::now() - Duration::from_secs(2);
        self.refresh_suggestions();
        while !self.exit {
            let mut changed = false;
            if self.drain_ops() {
                changed = true;
            }
            if self.drain_ui_events() {
                changed = true;
            }
            if self.poll_history() {
                changed = true;
            }
            if changed {
                self.dirty = true;
            }
            // Only animate while a run is live or an armed "press again"
            // prompt is counting down; an idle TUI sleeps until input arrives.
            let armed = |deadline: &Option<Instant>| deadline.is_some();
            let live = self.running
                || self.rows.iter().any(|r| r.streaming)
                || armed(&self.prompt.interrupt_armed_until)
                || armed(&self.prompt.esc_armed_until)
                || self.history.loading();
            let since = self.last_draw.elapsed();
            if self.dirty || (live && since >= Duration::from_millis(70)) {
                terminal.draw(|frame| {
                    let area = frame.area();
                    let buf = frame.buffer_mut();
                    self.render(area, buf);
                })?;
                self.last_draw = Instant::now();
                self.dirty = false;
            }
            let wait = if self.dirty {
                Duration::ZERO
            } else if live {
                Duration::from_millis(50)
            } else {
                Duration::from_millis(500)
            };
            if event::poll(wait)? {
                let ev = event::read()?;
                self.handle_event(ev);
                self.dirty = true;
            }
        }
        Ok(())
    }
}

fn os_home() -> std::path::PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default()
}

fn location_label(root: &std::path::Path, home: &std::path::Path) -> String {
    let root_s = root.to_string_lossy();
    let home_s = home.to_string_lossy();
    let label = if home_s.is_empty() {
        root_s.replace('\\', "/")
    } else {
        format::format_path(&root_s, None, Some(&home_s))
    };
    if label.is_empty() {
        root_s.to_string()
    } else {
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn ctrl_c_escapes_an_open_dialog_and_exits_when_idle() {
        let mut app = App::new().expect("app");
        app.open_help_dialog();
        assert!(app.dialog.is_some(), "help dialog should be open");
        app.handle_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.dialog.is_none(), "ctrl+c must close the dialog");
        assert!(app.exit, "ctrl+c with an empty prompt must exit");
    }

    #[test]
    fn ctrl_c_inside_dialog_clears_typed_text_first() {
        let mut app = App::new().expect("app");
        app.set_prompt_text("/par");
        app.open_help_dialog();
        app.handle_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.dialog.is_none(), "dialog closes on ctrl+c");
        assert!(
            !app.exit,
            "first ctrl+c clears the editor instead of exiting"
        );
        assert!(app.prompt.editor.is_empty(), "editor text cleared");
    }
}
