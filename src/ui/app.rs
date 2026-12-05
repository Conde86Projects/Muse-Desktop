//! Interface desktop nativa em `eframe`/`egui` para `muse-cowork-rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::mcp::screen_server::SafetyLevel;
use crate::protocol::worktree;
use crate::protocol::muse_rpc::{
    ApprovalChoice, MuseHost, PollResult, SandboxMode, SerializedPoller, SessionInfo,
    UiEvent, UserInputQuestion, MAX_OUTPUT_LENGTH_BYTES,
};

// Monocromatico claro: tela branca, barra lateral off-white, tinta quase preta.
// Cor so para significado (estado, erro, aviso), em tons escuros que passam 4.5:1 no branco.
const BG_ROOT: egui::Color32 = egui::Color32::from_rgb(0xff, 0xff, 0xff);
const BG_PANEL: egui::Color32 = egui::Color32::from_rgb(0xf7, 0xf6, 0xf3);
const BG_ELEVATED: egui::Color32 = egui::Color32::from_rgb(0xff, 0xff, 0xff);
/// Borda de campos e botoes: 3:1 ou mais contra os paineis (a subtle e so decorativa).
const BORDER_CONTROL: egui::Color32 = egui::Color32::from_rgb(0x8c, 0x8c, 0x88);
const BORDER_SUBTLE: egui::Color32 = egui::Color32::from_rgb(0xe5, 0xe4, 0xe0);
const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(0x11, 0x11, 0x11);
const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(0x6b, 0x6b, 0x67);
/// Tinta principal: botoes primarios (texto branco) e titulos.
const ACCENT_INK: egui::Color32 = egui::Color32::from_rgb(0x11, 0x11, 0x11);
const ACCENT_EMERALD: egui::Color32 = egui::Color32::from_rgb(0x34, 0x65, 0x38);
const DANGER_RED: egui::Color32 = egui::Color32::from_rgb(0x9f, 0x2f, 0x2d);
const WARN_AMBER: egui::Color32 = egui::Color32::from_rgb(0x95, 0x64, 0x00);

const APPROVAL_SUMMARY_MAX_CHARS: usize = 200;
const TOOL_OUTPUT_PREVIEW_CHARS: usize = 600;

/// Configuracao persistida em JSON na pasta de configuracao do SO.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub projects: Vec<String>,
    pub muse_binary: String,
    pub computer_use_level: SafetyLevel,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            muse_binary: default_muse_binary().to_string(),
            computer_use_level: SafetyLevel::ObserveOnly,
        }
    }
}

fn default_muse_binary() -> &'static str {
    #[cfg(windows)]
    {
        "muse.exe"
    }
    #[cfg(not(windows))]
    {
        "muse"
    }
}

fn app_data_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("muse-cowork-rs")
}

fn config_file_path() -> PathBuf {
    app_data_dir().join("config.json")
}

pub fn level_state_file_path() -> PathBuf {
    app_data_dir().join("computer_use_level.txt")
}

/// "Observar e agir" nunca volta sozinho: exige a confirmacao de novo a cada execucao.
fn safe_start_level(saved: SafetyLevel) -> SafetyLevel {
    match saved {
        SafetyLevel::ObserveAndAct => SafetyLevel::ObserveOnly,
        other => other,
    }
}

fn load_config() -> AppConfig {
    let path = config_file_path();
    let mut cfg: AppConfig = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    cfg.computer_use_level = safe_start_level(cfg.computer_use_level);
    cfg
}

fn save_config(cfg: &AppConfig) {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(path, text);
    }
}

fn write_level_file(path: &Path, level: SafetyLevel) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("criar pasta de estado: {e}"))?;
    }
    std::fs::write(path, level.as_str()).map_err(|e| format!("gravar level-file: {e}"))
}

/// Branch criado junto com o worktree `name`.
fn worktree_branch(name: &str) -> String {
    format!("muse/{name}")
}

/// Remove o worktree `root` do projeto (e seu branch). O nome da pasta define o branch.
fn remove_session_worktree(project: &Path, root: &str) -> Result<(), String> {
    let path = Path::new(root);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "caminho de worktree invalido".to_string())?;
    worktree::remove(project, path, &worktree_branch(name))
}

/// Trunca resumo de approval em no maximo `max_chars` caracteres.
/// Converte `session/read.history.items` em entradas de chat (melhor esforco:
/// so mensagens de usuario/assistente com texto).
pub fn history_entries(read: &serde_json::Value) -> Vec<ChatEntry> {
    let items = read
        .pointer("/history/items")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in items {
        let kind = item.get("kind").and_then(serde_json::Value::as_str).unwrap_or("");
        let text = item
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                item.get("content").and_then(serde_json::Value::as_array).map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
                        .collect::<Vec<_>>()
                        .join("")
                })
            })
            .unwrap_or_default();
        if text.is_empty() {
            continue;
        }
        let item_id = item
            .get("itemId")
            .or_else(|| item.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        match kind {
            "userMessage" => out.push(ChatEntry::User { text }),
            "agentMessage" => out.push(ChatEntry::Assistant { item_id, text }),
            _ => {}
        }
    }
    out
}

pub fn truncate_summary(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push_str("...");
    out
}

/// Formata o rotulo do botao de escolha de aprovacao com escopo visivel.
pub fn format_approval_choice_label(choice: &ApprovalChoice) -> String {
    match choice.scope.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(scope) => format!("{} [{scope}]", choice.label),
        None => choice.label.clone(),
    }
}

/// Entrada no historico de chat de uma sessao.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEntry {
    User {
        text: String,
    },
    Assistant {
        item_id: String,
        text: String,
    },
    Thinking {
        item_id: String,
        text: String,
        open: bool,
    },
    Tool {
        item_id: String,
        text: String,
        output_ref: Option<String>,
        loaded_bytes: u64,
        has_more: bool,
    },
    SystemNotice {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalCard {
    pub session_id: String,
    pub approval_id: String,
    pub requirement_id: Value,
    pub tool_name: String,
    pub summary: String,
    pub choices: Vec<ApprovalChoice>,
    pub error: Option<String>,
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputPromptCard {
    pub session_id: String,
    pub input_id: String,
    pub tool_name: String,
    pub questions: Vec<UserInputQuestion>,
    pub selected_single: HashMap<String, String>,
    pub selected_multi: HashMap<String, HashSet<String>>,
    pub free_text: HashMap<String, String>,
    pub error: Option<String>,
    pub busy: bool,
}

/// Estado puro e testavel do chat (reducer separado do desenho `egui`).
#[derive(Debug, Default, Clone)]
pub struct ChatState {
    pub entries_by_session: HashMap<String, Vec<ChatEntry>>,
    pub approvals: Vec<ApprovalCard>,
    pub input_prompts: Vec<InputPromptCard>,
    pub running_sessions: HashSet<String>,
    /// Envios (`turn/start`) em voo por sessao: contam como "rodando" ate o host confirmar.
    pub pending_starts: HashMap<String, HashSet<u64>>,
    next_send_id: u64,
    pub stopping_sessions: HashSet<String>,
    pub last_host_exit: Option<Vec<String>>,
}

impl ChatState {
    pub fn push_user_message(&mut self, session_id: &str, text: String) {
        self.entries_by_session
            .entry(session_id.to_string())
            .or_default()
            .push(ChatEntry::User { text });
    }

    pub fn append_tool_chunk(
        &mut self,
        session_id: &str,
        item_id: &str,
        chunk: &str,
        next_offset: u64,
        has_more: bool,
    ) {
        if let Some(entries) = self.entries_by_session.get_mut(session_id) {
            if let Some(ChatEntry::Tool {
                text,
                loaded_bytes,
                has_more: more,
                ..
            }) = entries
                .iter_mut()
                .rev()
                .find(|e| matches!(e, ChatEntry::Tool { item_id: id, .. } if id == item_id))
            {
                // item/readOutput devolve a saida desde o byte 0: o primeiro bloco
                // substitui o que ja veio por item/delta (evita duplicar o prefixo).
                if *loaded_bytes == 0 {
                    text.clear();
                }
                text.push_str(chunk);
                *loaded_bytes = next_offset;
                *more = has_more;
            }
        }
    }

    /// Aplica um `UiEvent` produzido pelo pump MSP.
    pub fn apply(&mut self, event: UiEvent) {
        match event {
            UiEvent::Text {
                session,
                item,
                delta,
            } => {
                let entries = self.entries_by_session.entry(session).or_default();
                if let Some(ChatEntry::Assistant { text, .. }) = entries
                    .iter_mut()
                    .rev()
                    .find(|e| matches!(e, ChatEntry::Assistant { item_id, .. } if item_id == &item))
                {
                    text.push_str(&delta);
                } else {
                    entries.push(ChatEntry::Assistant {
                        item_id: item,
                        text: delta,
                    });
                }
            }
            UiEvent::Thinking {
                session,
                item,
                delta,
            } => {
                let entries = self.entries_by_session.entry(session).or_default();
                if let Some(ChatEntry::Thinking { text, .. }) = entries
                    .iter_mut()
                    .rev()
                    .find(|e| matches!(e, ChatEntry::Thinking { item_id, .. } if item_id == &item))
                {
                    text.push_str(&delta);
                } else {
                    entries.push(ChatEntry::Thinking {
                        item_id: item,
                        text: delta,
                        open: true,
                    });
                }
            }
            UiEvent::ToolOutput {
                session,
                item,
                delta,
                output_ref,
            } => {
                let entries = self.entries_by_session.entry(session).or_default();
                if let Some(ChatEntry::Tool {
                    text,
                    output_ref: oref,
                    has_more,
                    ..
                }) = entries
                    .iter_mut()
                    .rev()
                    .find(|e| matches!(e, ChatEntry::Tool { item_id, .. } if item_id == &item))
                {
                    text.push_str(&delta);
                    if output_ref.is_some() {
                        *oref = output_ref;
                        *has_more = true;
                    }
                } else {
                    let has_more = output_ref.is_some();
                    entries.push(ChatEntry::Tool {
                        item_id: item,
                        text: delta,
                        output_ref,
                        loaded_bytes: 0,
                        has_more,
                    });
                }
            }
            UiEvent::ItemDone {
                session,
                item,
                output_ref,
                ..
            } => {
                if let Some(entries) = self.entries_by_session.get_mut(&session) {
                    for entry in entries.iter_mut() {
                        match entry {
                            ChatEntry::Thinking { item_id, open, .. } if item_id == &item => {
                                *open = false;
                            }
                            ChatEntry::Tool {
                                item_id,
                                output_ref: oref,
                                has_more,
                                ..
                            } if item_id == &item && output_ref.is_some() => {
                                *oref = output_ref.clone();
                                *has_more = true;
                            }
                            _ => {}
                        }
                    }
                }
            }
            UiEvent::ApprovalRequest {
                session,
                approval_id,
                requirement_id,
                tool_name,
                summary,
                choices,
                ..
            } => {
                let truncated = truncate_summary(&summary, APPROVAL_SUMMARY_MAX_CHARS);
                if let Some(existing) = self
                    .approvals
                    .iter_mut()
                    .find(|a| a.session_id == session && a.approval_id == approval_id)
                {
                    existing.requirement_id = requirement_id;
                    if !tool_name.is_empty() {
                        existing.tool_name = tool_name;
                    }
                    if !truncated.is_empty() {
                        existing.summary = truncated;
                    }
                    // approval/updated pode vir so com o novo requirementId.
                    if !choices.is_empty() {
                        existing.choices = choices;
                    }
                    existing.busy = false;
                } else {
                    self.approvals.push(ApprovalCard {
                        session_id: session,
                        approval_id,
                        requirement_id,
                        tool_name,
                        summary: truncated,
                        choices,
                        error: None,
                        busy: false,
                    });
                }
            }
            UiEvent::ApprovalResolved {
                session,
                approval_id,
                ..
            } => {
                self.approvals
                    .retain(|a| !(a.session_id == session && a.approval_id == approval_id));
            }
            UiEvent::InputRequest {
                session,
                input_id,
                tool_name,
                questions,
            } => {
                if !self
                    .input_prompts
                    .iter()
                    .any(|p| p.session_id == session && p.input_id == input_id)
                {
                    self.input_prompts.push(InputPromptCard {
                        session_id: session,
                        input_id,
                        tool_name,
                        questions,
                        selected_single: HashMap::new(),
                        selected_multi: HashMap::new(),
                        free_text: HashMap::new(),
                        error: None,
                        busy: false,
                    });
                }
            }
            UiEvent::Status {
                session,
                running,
                terminal,
            } => {
                if running {
                    self.running_sessions.insert(session);
                } else {
                    self.running_sessions.remove(&session);
                    if terminal.is_some() {
                        self.stopping_sessions.remove(&session);
                    }
                }
            }
            UiEvent::HostExited { stderr_tail } => {
                self.running_sessions.clear();
                self.pending_starts.clear();
                self.stopping_sessions.clear();
                self.last_host_exit = Some(stderr_tail.clone());
                let msg = if stderr_tail.is_empty() {
                    "Host `muse serve` encerrou.".to_string()
                } else {
                    format!(
                        "Host `muse serve` encerrou.\n{}",
                        stderr_tail.join("\n")
                    )
                };
                for entries in self.entries_by_session.values_mut() {
                    entries.push(ChatEntry::SystemNotice { text: msg.clone() });
                }
            }
        }
    }

    pub fn any_running(&self) -> bool {
        !self.running_sessions.is_empty() || !self.pending_starts.is_empty()
    }

    pub fn is_running(&self, session: &str) -> bool {
        self.running_sessions.contains(session) || self.pending_starts.contains_key(session)
    }

    /// Registra um `turn/start` em voo; conta como "rodando" ate o RPC responder.
    pub fn start_begin(&mut self, session: &str) -> u64 {
        self.next_send_id += 1;
        let id = self.next_send_id;
        self.pending_starts.entry(session.to_string()).or_default().insert(id);
        id
    }

    /// O RPC de `turn/start` respondeu (o estado real passa a vir dos eventos do host).
    pub fn start_done(&mut self, session: &str, id: u64) {
        if let Some(ids) = self.pending_starts.get_mut(session) {
            ids.remove(&id);
            if ids.is_empty() {
                self.pending_starts.remove(session);
            }
        }
        // Sem turno rodando nem envio em voo, um "Parando..." nao tem mais o que esperar.
        if !self.is_running(session) {
            self.stopping_sessions.remove(session);
        }
    }

    /// Um `turn/start` falhou: desfaz so a sua parte do estado otimista.
    pub fn start_failed(&mut self, session: &str, id: u64) {
        self.start_done(session, id);
    }
}

/// Mensagens retornadas das tarefas tokio assincronas para a thread da UI.
enum AsyncMsg {
    HostConnected {
        workspace: String,
        host: Arc<MuseHost>,
        poller: SerializedPoller,
        sessions: Vec<SessionInfo>,
    },
    HostError(String),
    HostStopped,
    SessionCreated {
        session: SessionInfo,
        moved_root: Option<String>,
    },
    PollCompleted(PollResult),
    SendError(String),
    WorktreeRemoved {
        session_id: String,
        result: Result<(), String>,
    },
    TurnStartOk {
        session_id: String,
        id: u64,
    },
    TurnStartFailed {
        session_id: String,
        id: u64,
        error: String,
    },
    InterruptFailed {
        session_id: String,
        error: String,
    },
    SessionHistory {
        session_id: String,
        entries: Vec<ChatEntry>,
    },
    ApprovalFinished {
        session_id: String,
        approval_id: String,
        result: Result<bool, String>,
    },
    InputAnswerFinished {
        session_id: String,
        input_id: String,
        result: Result<(), String>,
    },
    ToolOutputLoaded {
        session_id: String,
        item_id: String,
        result: Result<(String, u64, bool), String>,
    },
    StatusNotice(String),
}

/// Aplicacao principal `eframe::App`.
pub struct MuseCoworkApp {
    rt: Arc<Runtime>,
    config: AppConfig,
    level_file: PathBuf,
    act_confirmed_this_session: bool,
    pending_act_dialog: bool,

    selected_project: Option<String>,
    new_project_input: String,
    isolate_worktree: bool,
    approval_mode: String,
    sandbox_mode: SandboxMode,

    host: Option<Arc<MuseHost>>,
    host_workspace: Option<String>,
    poller: Option<SerializedPoller>,
    sessions: Vec<SessionInfo>,
    active_session_id: Option<String>,
    session_moved_roots: HashMap<String, String>,

    chat: ChatState,
    composer_text: String,
    banner_error: Option<String>,
    status_line: String,

    tx: mpsc::UnboundedSender<AsyncMsg>,
    rx: mpsc::UnboundedReceiver<AsyncMsg>,
    last_poll_kick: Instant,
}

impl MuseCoworkApp {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: Arc<Runtime>) -> Self {
        apply_high_contrast_dark_theme(&cc.egui_ctx);

        let config = load_config();
        let level_file = level_state_file_path();
        let _ = write_level_file(&level_file, config.computer_use_level);
        let selected_project = config.projects.first().cloned();
        let (tx, rx) = mpsc::unbounded_channel();

        Self {
            rt,
            config,
            level_file,
            act_confirmed_this_session: false,
            pending_act_dialog: false,
            selected_project,
            new_project_input: String::new(),
            isolate_worktree: false,
            approval_mode: "workspace".to_string(),
            sandbox_mode: SandboxMode::Workspace,
            host: None,
            host_workspace: None,
            poller: None,
            sessions: Vec::new(),
            active_session_id: None,
            session_moved_roots: HashMap::new(),
            chat: ChatState::default(),
            composer_text: String::new(),
            banner_error: None,
            status_line: "Desconectado".to_string(),
            tx,
            rx,
            last_poll_kick: Instant::now() - Duration::from_secs(10),
        }
    }

    fn drain_async_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                AsyncMsg::HostConnected {
                    workspace,
                    host,
                    poller,
                    sessions,
                } => {
                    self.status_line = format!(
                        "Conectado: {} {} ({workspace})",
                        host.info.server_name, host.info.server_version
                    );
                    self.host = Some(host);
                    self.host_workspace = Some(workspace);
                    self.poller = Some(poller);
                    self.sessions = sessions;
                    self.banner_error = None;
                    // Uma sessao do host anterior nao vale neste host.
                    let still_valid = self.active_session_id.as_ref().is_some_and(|id| {
                        self.sessions.iter().any(|s| &s.session_id == id)
                    });
                    if !still_valid {
                        self.active_session_id =
                            self.sessions.first().map(|s| s.session_id.clone());
                    }
                    self.chat.pending_starts.clear();
                    self.chat.running_sessions = self
                        .sessions
                        .iter()
                        .filter(|s| s.running)
                        .map(|s| s.session_id.clone())
                        .collect();
                    if let Some(id) = self.active_session_id.clone() {
                        self.load_session(id);
                    }
                    self.kick_poll();
                }
                AsyncMsg::HostError(e) => {
                    self.banner_error = Some(e);
                    self.status_line = "Erro no host".to_string();
                }
                AsyncMsg::HostStopped => {
                    self.host = None;
                    self.poller = None;
                    self.host_workspace = None;
                    self.chat.running_sessions.clear();
                    self.chat.pending_starts.clear();
                    self.chat.stopping_sessions.clear();
                    self.status_line = "Host encerrado".to_string();
                }
                AsyncMsg::SessionCreated {
                    session,
                    moved_root,
                } => {
                    let sid = session.session_id.clone();
                    if let Some(root) = moved_root {
                        self.session_moved_roots.insert(sid.clone(), root);
                    }
                    self.sessions.insert(0, session);
                    self.active_session_id = Some(sid);
                    self.banner_error = None;
                    self.kick_poll();
                }
                AsyncMsg::PollCompleted(poll) => {
                    for ev in poll.events {
                        self.chat.apply(ev.event);
                    }
                    if poll.truncated {
                        self.status_line =
                            "Aviso: buffer de eventos truncado (>2000 eventos).".to_string();
                    }
                    // Sincroniza flag running na lista lateral
                    for s in &mut self.sessions {
                        s.running = self.chat.is_running(&s.session_id);
                    }
                    if self.host.as_ref().is_some_and(|h| !h.is_alive()) {
                        self.status_line = "Host desconectado (EOF)".to_string();
                    }
                }
                AsyncMsg::SendError(e) => {
                    self.banner_error = Some(e);
                }
                AsyncMsg::WorktreeRemoved { session_id, result } => match result {
                    Ok(()) => {
                        self.session_moved_roots.remove(&session_id);
                        self.sessions.retain(|s| s.session_id != session_id);
                        if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                            self.active_session_id = None;
                        }
                        self.status_line = "Worktree removido".to_string();
                    }
                    Err(e) => self.banner_error = Some(format!("Nao removeu o worktree: {e}")),
                },
                AsyncMsg::TurnStartOk { session_id, id } => {
                    self.chat.start_done(&session_id, id);
                    self.kick_poll();
                }
                AsyncMsg::TurnStartFailed {
                    session_id,
                    id,
                    error,
                } => {
                    self.chat.start_failed(&session_id, id);
                    self.banner_error = Some(error);
                }
                AsyncMsg::InterruptFailed { session_id, error } => {
                    self.chat.stopping_sessions.remove(&session_id);
                    self.banner_error = Some(error);
                }
                AsyncMsg::SessionHistory {
                    session_id,
                    entries,
                } => {
                    let slot = self.chat.entries_by_session.entry(session_id).or_default();
                    if slot.is_empty() {
                        *slot = entries;
                    }
                }
                AsyncMsg::ApprovalFinished {
                    session_id,
                    approval_id,
                    result,
                } => match result {
                    Ok(terminal) => {
                        if terminal {
                            self.chat.approvals.retain(|a| {
                                !(a.session_id == session_id && a.approval_id == approval_id)
                            });
                        } else if let Some(card) = self.chat.approvals.iter_mut().find(|a| {
                            a.session_id == session_id && a.approval_id == approval_id
                        }) {
                            card.busy = false;
                            card.error = None;
                        }
                        self.kick_poll();
                    }
                    Err(err) => {
                        if let Some(card) = self.chat.approvals.iter_mut().find(|a| {
                            a.session_id == session_id && a.approval_id == approval_id
                        }) {
                            card.busy = false;
                            card.error = Some(err);
                        }
                    }
                },
                AsyncMsg::InputAnswerFinished {
                    session_id,
                    input_id,
                    result,
                } => match result {
                    Ok(()) => {
                        self.chat.input_prompts.retain(|p| {
                            !(p.session_id == session_id && p.input_id == input_id)
                        });
                        self.kick_poll();
                    }
                    Err(err) => {
                        if let Some(card) = self
                            .chat
                            .input_prompts
                            .iter_mut()
                            .find(|p| p.session_id == session_id && p.input_id == input_id)
                        {
                            card.busy = false;
                            card.error = Some(err);
                        }
                    }
                },
                AsyncMsg::ToolOutputLoaded {
                    session_id,
                    item_id,
                    result,
                } => match result {
                    Ok((chunk, next_offset, has_more)) => {
                        self.chat
                            .append_tool_chunk(&session_id, &item_id, &chunk, next_offset, has_more);
                    }
                    Err(err) => {
                        self.banner_error = Some(format!("Erro ao carregar saida: {err}"));
                    }
                },
                AsyncMsg::StatusNotice(msg) => {
                    self.status_line = msg;
                }
            }
        }
    }

    fn kick_poll(&mut self) {
        self.last_poll_kick = Instant::now();
        let Some(poller) = self.poller.clone() else {
            return;
        };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let _ = poller
                .drain_with(|poll| {
                    let _ = tx.send(AsyncMsg::PollCompleted(poll.clone()));
                    Ok(())
                })
                .await;
        });
    }

    fn connect_host(&mut self, workspace: String) {
        let binary = self.config.muse_binary.trim().to_string();
        let sandbox = self.sandbox_mode;
        let tx = self.tx.clone();
        let old_host = self.host.take();
        self.poller = None;
        self.status_line = format!("Conectando a '{binary}' em {workspace}...");

        self.rt.spawn(async move {
            if let Some(old) = old_host {
                old.stop(Duration::from_secs(2)).await;
            }
            match MuseHost::spawn(&binary, Path::new(&workspace), sandbox).await {
                Ok(host) => {
                    let host = Arc::new(host);
                    let poller = SerializedPoller::with_cursor(host.events.clone(), 0);
                    let sessions = host
                        .list_sessions(None)
                        .await
                        .map(|(s, _)| s)
                        .unwrap_or_default();
                    let _ = tx.send(AsyncMsg::HostConnected {
                        workspace,
                        host,
                        poller,
                        sessions,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AsyncMsg::HostError(e));
                }
            }
        });
    }

    fn start_new_session(&mut self) {
        let Some(host) = self.host.clone() else {
            self.banner_error = Some("Conecte ao host `muse` antes de criar uma sessao.".to_string());
            return;
        };
        let Some(base_workspace) = self.selected_project.clone() else {
            self.banner_error = Some("Selecione ou adicione um projeto primeiro.".to_string());
            return;
        };

        let use_worktree = self.isolate_worktree;
        let approval_mode = self.approval_mode.clone();
        let level_file = self.level_file.clone();
        let tx = self.tx.clone();

        self.rt.spawn(async move {
            let project_root = PathBuf::from(&base_workspace);
            let (session_root, moved_root) = if use_worktree {
                let short_id = &uuid::Uuid::new_v4().to_string()[..8];
                let wt_name = format!("wt-{short_id}");
                let branch = worktree_branch(&wt_name);
                let base_path = project_root.clone();
                let res = tokio::task::spawn_blocking(move || {
                    worktree::create(&base_path, &wt_name, &branch, "HEAD")
                })
                .await;
                match res {
                    Ok(Ok(wt_path)) => {
                        let s = wt_path.to_string_lossy().to_string();
                        (s.clone(), Some(s))
                    }
                    Ok(Err(e)) => {
                        let _ = tx.send(AsyncMsg::SendError(format!("Erro ao criar worktree: {e}")));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(AsyncMsg::SendError(format!("Tarefa de worktree falhou: {e}")));
                        return;
                    }
                }
            } else {
                (base_workspace, None)
            };

            // Sempre registra: com o nivel `Off` o servidor lista zero ferramentas, e assim
            // trocar o nivel na barra superior vale tambem para sessoes ja abertas.
            let mcp_servers = match std::env::current_exe() {
                Ok(exe) => Some(json!({
                    "muse-cowork-screen": {
                        "transport": "stdio",
                        "command": exe.to_string_lossy().to_string(),
                        "args": [
                            "--mcp-screen",
                            "--level-file",
                            level_file.to_string_lossy().to_string()
                        ]
                    }
                })),
                Err(e) => {
                    let _ = tx.send(AsyncMsg::SendError(format!(
                        "Nao foi possivel localizar executavel atual para MCP: {e}"
                    )));
                    None
                }
            };

            match host
                .start_session(&session_root, Some(&approval_mode), mcp_servers)
                .await
            {
                Ok(session) => {
                    let _ = tx.send(AsyncMsg::SessionCreated {
                        session,
                        moved_root,
                    });
                }
                Err(e) => {
                    // A sessao nao nasceu: nao deixa o worktree (e o branch) orfaos.
                    if let Some(root) = moved_root {
                        let _ = tokio::task::spawn_blocking(move || {
                            remove_session_worktree(&project_root, &root)
                        })
                        .await;
                    }
                    let _ = tx.send(AsyncMsg::SendError(format!("session/start falhou: {e}")));
                }
            }
        });
    }

    /// Remove o worktree da sessao ativa (git recusa se houver alteracoes nao salvas).
    fn remove_active_worktree(&mut self) {
        let (Some(sid), Some(project)) = (self.active_session_id.clone(), self.host_workspace.clone())
        else {
            return;
        };
        let Some(root) = self.session_moved_roots.get(&sid).cloned() else {
            return;
        };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                remove_session_worktree(Path::new(&project), &root)
            })
            .await
            .unwrap_or_else(|e| Err(format!("tarefa de worktree falhou: {e}")));
            let _ = tx.send(AsyncMsg::WorktreeRemoved { session_id: sid, result });
        });
    }

    fn send_composer(&mut self) {
        let text = self.composer_text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(session_id) = self.active_session_id.clone() else {
            return;
        };
        let Some(host) = self.host.clone() else {
            self.banner_error = Some("Host desconectado.".to_string());
            return;
        };
        let moved_root = self.session_moved_roots.get(&session_id).cloned();
        self.composer_text.clear();
        self.chat.push_user_message(&session_id, text.clone());
        // Marca como rodando ja: o Parar funciona antes do primeiro poll drenar turn/started.
        let send_id = self.chat.start_begin(&session_id);

        let tx = self.tx.clone();
        self.rt.spawn(async move {
            match host
                .send_input(&session_id, &text, moved_root.as_deref())
                .await
            {
                Ok(_) => {
                    let _ = tx.send(AsyncMsg::TurnStartOk {
                        session_id,
                        id: send_id,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AsyncMsg::TurnStartFailed {
                        session_id,
                        id: send_id,
                        error: format!("turn/start falhou: {e}"),
                    });
                }
            }
        });
        self.kick_poll();
    }

    /// Retoma a sessao no host e carrega o historico (so se o chat local estiver vazio).
    fn load_session(&mut self, session_id: String) {
        let Some(host) = self.host.clone() else {
            return;
        };
        // O resume sempre vai (o host pode ter reiniciado); o historico so se o chat estiver vazio.
        let has_history = self
            .chat
            .entries_by_session
            .get(&session_id)
            .is_some_and(|e| !e.is_empty());
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            if let Err(e) = host.resume_session(&session_id).await {
                let _ = tx.send(AsyncMsg::SendError(format!("session/resume falhou: {e}")));
                return;
            }
            if has_history {
                return;
            }
            match host.read_session(&session_id, false).await {
                Ok(read) => {
                    let entries = history_entries(&read);
                    let _ = tx.send(AsyncMsg::SessionHistory { session_id, entries });
                }
                Err(e) => {
                    let _ = tx.send(AsyncMsg::SendError(format!("session/read falhou: {e}")));
                }
            }
        });
    }

    fn trigger_interrupt(&mut self) {
        let Some(session_id) = self.active_session_id.clone() else {
            return;
        };
        let Some(host) = self.host.clone() else {
            return;
        };
        if !self.chat.is_running(&session_id) {
            return;
        }
        self.chat.stopping_sessions.insert(session_id.clone());
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            if let Err(e) = host.interrupt(&session_id, None).await {
                let _ = tx.send(AsyncMsg::InterruptFailed {
                    session_id,
                    error: format!("turn/interrupt falhou: {e}"),
                });
            }
        });
        self.kick_poll();
    }

    fn kill_host(&mut self) {
        let Some(host) = self.host.take() else {
            return;
        };
        self.poller = None;
        self.status_line = "Encerrando host...".to_string();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            host.stop(Duration::from_secs(3)).await;
            let _ = tx.send(AsyncMsg::HostStopped);
        });
    }

    fn apply_computer_use_level(&mut self, level: SafetyLevel) {
        self.config.computer_use_level = level;
        save_config(&self.config);
        if let Err(e) = write_level_file(&self.level_file, level) {
            self.banner_error = Some(e);
        } else {
            self.status_line = format!("Computer Use: {}", level.label_pt());
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Muse Cowork")
                            .strong()
                            .size(16.0)
                            .color(ACCENT_INK),
                    );
                    ui.separator();

                    // Nivel de Computer Use
                    ui.label(egui::RichText::new("Computer Use:").color(TEXT_MUTED));
                    let current_level = self.config.computer_use_level;
                    egui::ComboBox::from_id_salt("computer_use_level_combo")
                        .selected_text(current_level.label_pt())
                        .show_ui(ui, |ui| {
                            for candidate in [
                                SafetyLevel::Off,
                                SafetyLevel::ObserveOnly,
                                SafetyLevel::ObserveAndAct,
                            ] {
                                if ui
                                    .selectable_label(
                                        current_level == candidate,
                                        candidate.label_pt(),
                                    )
                                    .clicked()
                                    && candidate != current_level
                                {
                                    if candidate == SafetyLevel::ObserveAndAct
                                        && !self.act_confirmed_this_session
                                    {
                                        self.pending_act_dialog = true;
                                    } else {
                                        self.apply_computer_use_level(candidate);
                                    }
                                }
                            }
                        });

                    ui.separator();

                    // Modo de aprovacao
                    ui.label(egui::RichText::new("Aprovacao:").color(TEXT_MUTED));
                    let prev_mode = self.approval_mode.clone();
                    egui::ComboBox::from_id_salt("approval_mode_combo")
                        .selected_text(&self.approval_mode)
                        .show_ui(ui, |ui| {
                            for m in ["ask", "workspace", "yolo"] {
                                ui.selectable_value(&mut self.approval_mode, m.to_string(), m);
                            }
                        });
                    if self.approval_mode != prev_mode {
                        if let (Some(host), Some(sid)) =
                            (self.host.clone(), self.active_session_id.clone())
                        {
                            let mode = self.approval_mode.clone();
                            let tx = self.tx.clone();
                            self.rt.spawn(async move {
                                if let Err(e) = host.set_approval_mode(&sid, &mode).await {
                                    let _ = tx.send(AsyncMsg::SendError(format!(
                                        "setApprovalMode falhou: {e}"
                                    )));
                                } else {
                                    let _ = tx.send(AsyncMsg::StatusNotice(format!(
                                        "Modo de aprovacao alterado para '{mode}'"
                                    )));
                                }
                            });
                        }
                    }

                    ui.separator();

                    // Indicador de host
                    let connected = self.host.as_ref().is_some_and(|h| h.is_alive());
                    let dot_color = if connected {
                        ACCENT_EMERALD
                    } else {
                        DANGER_RED
                    };
                    let host_label = if connected {
                        "Host conectado"
                    } else {
                        "Host desconectado"
                    };
                    ui.colored_label(dot_color, format!("● {host_label}"));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let kill_btn = egui::Button::new(
                            egui::RichText::new("Matar host").color(TEXT_PRIMARY),
                        )
                        .fill(BG_ELEVATED)
                        .stroke(egui::Stroke::new(1.0_f32, WARN_AMBER));
                        if ui.add_enabled(self.host.is_some(), kill_btn).clicked() {
                            self.kill_host();
                        }

                        let active_stopping = self
                            .active_session_id
                            .as_ref()
                            .is_some_and(|sid| self.chat.stopping_sessions.contains(sid));
                        let stop_text = if active_stopping {
                            "Parando..."
                        } else {
                            "Parar (Esc)"
                        };
                        let stop_btn = egui::Button::new(
                            egui::RichText::new(stop_text)
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .fill(DANGER_RED);
                        if ui
                            .add_enabled(self.active_session_id.is_some() && connected, stop_btn)
                            .clicked()
                        {
                            self.trigger_interrupt();
                        }
                    });
                });
            });
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .default_width(270.0)
            .min_width(220.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::same(10))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("Binario muse").strong().color(ACCENT_INK));
                let bin_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.config.muse_binary)
                        .hint_text("muse ou caminho completo"),
                );
                if bin_resp.lost_focus() {
                    save_config(&self.config);
                }

                ui.add_space(8.0);
                ui.label(egui::RichText::new("Projetos").strong().color(ACCENT_INK));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_project_input)
                            .desired_width(160.0)
                            .hint_text("Caminho da pasta..."),
                    );
                    if ui.button("Adicionar").clicked() {
                        let p = self.new_project_input.trim().to_string();
                        if !p.is_empty() && !self.config.projects.contains(&p) {
                            self.config.projects.push(p.clone());
                            self.selected_project = Some(p);
                            self.new_project_input.clear();
                            save_config(&self.config);
                        }
                    }
                });

                ui.add_space(4.0);
                let projects = self.config.projects.clone();
                for proj in projects {
                    let selected = self.selected_project.as_deref() == Some(proj.as_str());
                    if ui.selectable_label(selected, &proj).clicked() {
                        self.selected_project = Some(proj.clone());
                    }
                }

                ui.add_space(6.0);
                if let Some(proj) = self.selected_project.clone() {
                    let connect_label = if self.host_workspace.as_deref() == Some(proj.as_str())
                        && self.host.as_ref().is_some_and(|h| h.is_alive())
                    {
                        "Reconectar host"
                    } else {
                        "Conectar host"
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(connect_label).color(BG_ROOT).strong(),
                            )
                            .fill(ACCENT_INK),
                        )
                        .clicked()
                    {
                        self.connect_host(proj);
                    }
                }

                ui.separator();

                ui.checkbox(&mut self.isolate_worktree, "Isolar em git worktree");
                if ui
                    .add_enabled(
                        self.host.is_some() && self.selected_project.is_some(),
                        egui::Button::new(
                            egui::RichText::new("+ Nova sessao").color(BG_ROOT).strong(),
                        )
                        .fill(ACCENT_EMERALD),
                    )
                    .clicked()
                {
                    self.start_new_session();
                }

                ui.add_space(8.0);
                ui.label(egui::RichText::new("Sessoes").strong().color(ACCENT_INK));
                let has_worktree = self
                    .active_session_id
                    .as_ref()
                    .is_some_and(|id| {
                        self.session_moved_roots.contains_key(id) && !self.chat.is_running(id)
                    });
                if has_worktree && ui.button("Remover worktree da sessao").clicked() {
                    self.remove_active_worktree();
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let sessions = self.sessions.clone();
                    for s in sessions {
                        let is_active =
                            self.active_session_id.as_deref() == Some(s.session_id.as_str());
                        let prefix = if s.running { "● " } else { "○ " };
                        let label = format!("{prefix}{}", s.title);
                        if ui.selectable_label(is_active, label).clicked() {
                            self.active_session_id = Some(s.session_id.clone());
                            self.load_session(s.session_id.clone());
                        }
                    }
                });
            });
    }

    fn render_center(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG_ROOT).inner_margin(egui::Margin::same(12)))
            .show(ctx, |ui| {
                if let Some(err) = self.banner_error.clone() {
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(0x3b, 0x16, 0x1a))
                        .stroke(egui::Stroke::new(1.0_f32, DANGER_RED))
                        .inner_margin(egui::Margin::same(8))
                        .corner_radius(4.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.colored_label(DANGER_RED, err);
                                if ui.small_button("Fechar").clicked() {
                                    self.banner_error = None;
                                }
                            });
                        });
                    ui.add_space(6.0);
                }

                ui.label(egui::RichText::new(&self.status_line).small().color(TEXT_MUTED));
                ui.add_space(6.0);

                // Area de mensagens + cards
                let active_sid = self.active_session_id.clone();
                let available_h = (ui.available_height() - 105.0).max(120.0);

                egui::ScrollArea::vertical()
                    .max_height(available_h)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if let Some(sid) = active_sid.as_deref() {
                            let entries = self
                                .chat
                                .entries_by_session
                                .get(sid)
                                .cloned()
                                .unwrap_or_default();
                            for (idx, entry) in entries.iter().enumerate() {
                                match entry {
                                    ChatEntry::User { text } => {
                                        egui::Frame::new()
                                            .fill(BG_ELEVATED)
                                            .stroke(egui::Stroke::new(1.0_f32, ACCENT_INK))
                                            .corner_radius(4.0)
                                            .inner_margin(egui::Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    egui::RichText::new("Voce")
                                                        .small()
                                                        .strong()
                                                        .color(ACCENT_INK),
                                                );
                                                ui.label(text);
                                            });
                                    }
                                    ChatEntry::Assistant { text, .. } => {
                                        egui::Frame::new()
                                            .fill(BG_PANEL)
                                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(4.0)
                                            .inner_margin(egui::Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    egui::RichText::new("Muse")
                                                        .small()
                                                        .strong()
                                                        .color(ACCENT_EMERALD),
                                                );
                                                ui.label(text);
                                            });
                                    }
                                    ChatEntry::Thinking {
                                        item_id,
                                        text,
                                        open,
                                    } => {
                                        egui::CollapsingHeader::new(
                                            egui::RichText::new("Raciocinio").color(TEXT_MUTED),
                                        )
                                        // O id muda quando o item fecha: o estado reinicia (fechado)
                                        // e depois o usuario abre/fecha livremente.
                                        .id_salt(format!("thinking_{item_id}_{idx}_{open}"))
                                        .default_open(*open)
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new(text)
                                                    .monospace()
                                                    .color(TEXT_MUTED),
                                            );
                                        });
                                    }
                                    ChatEntry::Tool {
                                        item_id,
                                        text,
                                        output_ref,
                                        loaded_bytes,
                                        has_more,
                                    } => {
                                        egui::Frame::new()
                                            .fill(BG_PANEL)
                                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(4.0)
                                            .inner_margin(egui::Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "Saida da ferramenta ({item_id})"
                                                    ))
                                                    .small()
                                                    .color(WARN_AMBER),
                                                );
                                                let preview = if *loaded_bytes > 0 {
                                                    text.clone()
                                                } else {
                                                    truncate_summary(
                                                        text,
                                                        TOOL_OUTPUT_PREVIEW_CHARS,
                                                    )
                                                };
                                                ui.label(egui::RichText::new(preview).monospace());
                                                if let Some(oref) = output_ref {
                                                    if *has_more && ui.button("Carregar mais").clicked() {
                                                        if let Some(host) = self.host.clone() {
                                                            let sid_owned = sid.to_string();
                                                            let iid = item_id.clone();
                                                            let oref_owned = oref.clone();
                                                            let offset = *loaded_bytes;
                                                            let tx = self.tx.clone();
                                                            self.rt.spawn(async move {
                                                                let res = host
                                                                    .read_item_output(
                                                                        &sid_owned,
                                                                        &iid,
                                                                        &oref_owned,
                                                                        Some(offset),
                                                                        Some(MAX_OUTPUT_LENGTH_BYTES),
                                                                    )
                                                                    .await
                                                                    .map(|v| {
                                                                        let data = v
                                                                            .get("data")
                                                                            .or_else(|| v.get("content"))
                                                                            .and_then(Value::as_str)
                                                                            .unwrap_or("")
                                                                            .to_string();
                                                                        let next = v
                                                                            .get("nextOffsetBytes")
                                                                            .and_then(Value::as_u64)
                                                                            .unwrap_or(offset + data.len() as u64);
                                                                        let eof = v
                                                                            .get("eof")
                                                                            .and_then(Value::as_bool)
                                                                            .unwrap_or(data.is_empty());
                                                                        (data, next, !eof)
                                                                    });
                                                                let _ = tx.send(AsyncMsg::ToolOutputLoaded {
                                                                    session_id: sid_owned,
                                                                    item_id: iid,
                                                                    result: res,
                                                                });
                                                            });
                                                        }
                                                    }
                                                }
                                            });
                                    }
                                    ChatEntry::SystemNotice { text } => {
                                        ui.colored_label(WARN_AMBER, text);
                                    }
                                }
                                ui.add_space(6.0);
                            }

                            // Cards de aprovacao da sessao ativa
                            self.render_approval_cards(ui, sid);

                            // Cards de userInput da sessao ativa
                            self.render_input_cards(ui, sid);
                        } else {
                            ui.label(
                                egui::RichText::new(
                                    "Adicione um projeto na barra lateral, conecte o host `muse` e inicie uma sessao.",
                                )
                                .color(TEXT_MUTED),
                            );
                        }
                    });

                ui.add_space(8.0);

                // Composer multilinha (Enter envia, Shift+Enter quebra linha)
                let has_session =
                    self.active_session_id.is_some() && self.host.as_ref().is_some_and(|h| h.is_alive());
                let send_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);

                ui.horizontal(|ui| {
                    let edit = ui.add_enabled(
                        has_session,
                        egui::TextEdit::multiline(&mut self.composer_text)
                            .desired_rows(3)
                            .desired_width(ui.available_width() - 90.0)
                            .hint_text("Digite sua mensagem (Enter envia, Shift+Enter quebra linha)..."),
                    );
                    if edit.has_focus() && send_pressed {
                        self.composer_text = self.composer_text.trim_end_matches('\n').to_string();
                        self.send_composer();
                    }
                    if ui
                        .add_enabled(
                            has_session && !self.composer_text.trim().is_empty(),
                            egui::Button::new(
                                egui::RichText::new("Enviar").color(BG_ROOT).strong(),
                            )
                            .fill(ACCENT_INK),
                        )
                        .clicked()
                    {
                        self.send_composer();
                    }
                });
            });
    }

    fn render_approval_cards(&mut self, ui: &mut egui::Ui, active_sid: &str) {
        let mut clicked: Option<(String, String, String, Value)> = None;
        for card in self
            .chat
            .approvals
            .iter_mut()
            .filter(|c| c.session_id == active_sid)
        {
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .stroke(egui::Stroke::new(1.5_f32, WARN_AMBER))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("Aprovacao necessaria: {}", card.tool_name))
                            .strong()
                            .color(WARN_AMBER),
                    );
                    if !card.summary.is_empty() {
                        ui.label(egui::RichText::new(&card.summary).monospace());
                    }
                    if let Some(err) = &card.error {
                        ui.colored_label(DANGER_RED, err);
                    }
                    ui.horizontal_wrapped(|ui| {
                        for choice in &card.choices {
                            let label = format_approval_choice_label(choice);
                            if ui
                                .add_enabled(!card.busy, egui::Button::new(label))
                                .clicked()
                            {
                                card.busy = true;
                                card.error = None;
                                clicked = Some((
                                    card.session_id.clone(),
                                    card.approval_id.clone(),
                                    choice.choice_id.clone(),
                                    card.requirement_id.clone(),
                                ));
                            }
                        }
                    });
                });
            ui.add_space(6.0);
        }

        if let (Some((sid, aid, cid, req_id)), Some(host)) = (clicked, self.host.clone()) {
            let tx = self.tx.clone();
            self.rt.spawn(async move {
                let res = host.approve(&sid, &aid, &cid, Some(req_id)).await;
                let _ = tx.send(AsyncMsg::ApprovalFinished {
                    session_id: sid,
                    approval_id: aid,
                    result: res,
                });
            });
        }
    }

    fn render_input_cards(&mut self, ui: &mut egui::Ui, active_sid: &str) {
        let mut submit: Option<(String, String, Value)> = None;
        for card in self
            .chat
            .input_prompts
            .iter_mut()
            .filter(|c| c.session_id == active_sid)
        {
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .stroke(egui::Stroke::new(1.5_f32, ACCENT_INK))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("Pergunta do agente ({})", card.tool_name))
                            .strong()
                            .color(ACCENT_INK),
                    );
                    for q in &card.questions {
                        if let Some(h) = &q.header {
                            ui.label(egui::RichText::new(h).strong());
                        }
                        ui.label(&q.question);
                        if !q.options.is_empty() {
                            if q.mode == "multiple" {
                                let set = card.selected_multi.entry(q.id.clone()).or_default();
                                for opt in &q.options {
                                    let mut checked = set.contains(&opt.label);
                                    if ui.checkbox(&mut checked, &opt.label).changed() {
                                        if checked {
                                            set.insert(opt.label.clone());
                                        } else {
                                            set.remove(&opt.label);
                                        }
                                    }
                                }
                            } else {
                                let sel = card.selected_single.entry(q.id.clone()).or_default();
                                for opt in &q.options {
                                    ui.radio_value(sel, opt.label.clone(), &opt.label);
                                }
                            }
                        }
                        let ft = card.free_text.entry(q.id.clone()).or_default();
                        ui.add(
                            egui::TextEdit::singleline(ft).hint_text("Resposta livre (opcional)"),
                        );
                        ui.add_space(4.0);
                    }
                    if let Some(err) = &card.error {
                        ui.colored_label(DANGER_RED, err);
                    }
                    if ui
                        .add_enabled(!card.busy, egui::Button::new("Enviar resposta"))
                        .clicked()
                    {
                        card.busy = true;
                        card.error = None;
                        let answers: Vec<Value> = card
                            .questions
                            .iter()
                            .map(|q| {
                                let mut obj = json!({"questionId": q.id});
                                if let Some(ft) =
                                    card.free_text.get(&q.id).filter(|s| !s.trim().is_empty())
                                {
                                    obj["freeText"] = json!(ft.trim());
                                } else if q.mode == "multiple" {
                                    let labels: Vec<String> = card
                                        .selected_multi
                                        .get(&q.id)
                                        .map(|s| s.iter().cloned().collect())
                                        .unwrap_or_default();
                                    obj["selectedLabels"] = json!(labels);
                                } else if let Some(sel) =
                                    card.selected_single.get(&q.id).filter(|s| !s.is_empty())
                                {
                                    obj["selectedLabel"] = json!(sel);
                                }
                                obj
                            })
                            .collect();
                        submit = Some((
                            card.session_id.clone(),
                            card.input_id.clone(),
                            Value::Array(answers),
                        ));
                    }
                });
            ui.add_space(6.0);
        }

        if let (Some((sid, iid, answers)), Some(host)) = (submit, self.host.clone()) {
            let tx = self.tx.clone();
            self.rt.spawn(async move {
                let res = host.answer_input(&sid, &iid, answers).await.map(|_| ());
                let _ = tx.send(AsyncMsg::InputAnswerFinished {
                    session_id: sid,
                    input_id: iid,
                    result: res,
                });
            });
        }
    }

    fn render_act_confirmation_dialog(&mut self, ctx: &egui::Context) {
        if !self.pending_act_dialog {
            return;
        }
        egui::Window::new("Confirmar modo Observar e Agir")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(
                    "O modo 'Observar e agir' permite que o agente controle mouse e teclado na sua tela via servidor MCP.",
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Confirmar e ativar")
                                    .color(BG_ROOT)
                                    .strong(),
                            )
                            .fill(WARN_AMBER),
                        )
                        .clicked()
                    {
                        self.act_confirmed_this_session = true;
                        self.pending_act_dialog = false;
                        self.apply_computer_use_level(SafetyLevel::ObserveAndAct);
                    }
                    if ui.button("Cancelar").clicked() {
                        self.pending_act_dialog = false;
                    }
                });
            });
    }
}

impl eframe::App for MuseCoworkApp {
    /// Ao fechar, o servidor de tela nao pode ficar com permissao aberta no arquivo.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = write_level_file(&self.level_file, SafetyLevel::Off);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_async_messages();

        // Atalho global Esc -> turn/interrupt
        if !self.pending_act_dialog && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.trigger_interrupt();
        }

        // Polling periodico serializado: 150ms rodando, 1000ms ocioso
        let interval = if self.chat.any_running() {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(1000)
        };
        if self.poller.is_some() && self.last_poll_kick.elapsed() >= interval {
            self.kick_poll();
        }
        ctx.request_repaint_after(interval);

        self.render_top_bar(ctx);
        self.render_sidebar(ctx);
        self.render_center(ctx);
        self.render_act_confirmation_dialog(ctx);
    }
}

fn apply_high_contrast_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = BG_PANEL;
    visuals.window_fill = BG_ROOT;
    visuals.extreme_bg_color = BG_ROOT;
    visuals.faint_bg_color = BG_PANEL;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.hyperlink_color = ACCENT_INK;
    visuals.selection.bg_fill = egui::Color32::from_rgb(0xe3, 0xe2, 0xde);
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT_INK);
    visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER_CONTROL);
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(0xef, 0xee, 0xea);
    visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0xef, 0xee, 0xea);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT_INK);
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(0xe3, 0xe2, 0xde);
    visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(0xe3, 0xe2, 0xde);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT_INK);
    visuals.window_corner_radius = egui::CornerRadius::same(8);
    for w in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        w.corner_radius = egui::CornerRadius::same(6);
    }
    visuals.window_shadow = egui::Shadow::NONE;
    visuals.popup_shadow = egui::Shadow::NONE;
    ctx.set_visuals(visuals);
    // Escala propria: o padrao do egui tem texto "small" de 9 px, pequeno demais para ler.
    ctx.style_mut(|style| {
        use egui::{FontFamily::{Monospace, Proportional}, FontId, TextStyle};
        style.text_styles = [
            (TextStyle::Heading, FontId::new(18.0, Proportional)),
            (TextStyle::Body, FontId::new(14.0, Proportional)),
            (TextStyle::Button, FontId::new(14.0, Proportional)),
            (TextStyle::Small, FontId::new(12.0, Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, Monospace)),
        ]
        .into();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_update_without_choices_keeps_buttons() {
        let mut s = ChatState::default();
        let ev = |req: &str, choices: Vec<ApprovalChoice>, upd| UiEvent::ApprovalRequest {
            session: "s1".into(),
            approval_id: "a1".into(),
            requirement_id: json!(req),
            tool_name: "shell".into(),
            summary: "x".into(),
            choices,
            updated: upd,
        };
        let c = ApprovalChoice { choice_id: "allow".into(), label: "P".into(), decision: None, scope: None };
        s.apply(ev("r1", vec![c], false));
        s.apply(ev("r2", vec![], true));
        assert_eq!(s.approvals[0].choices.len(), 1);
    }

    #[test]
    fn history_entries_maps_messages() {
        let read = json!({"history":{"items":[
            {"kind":"userMessage","text":"oi"},
            {"kind":"agentMessage","itemId":"i1","content":[{"text":"ola"}]},
            {"kind":"tool","text":"x"}]}});
        assert_eq!(history_entries(&read).len(), 2);
    }

    #[test]
    fn tool_chunk_replaces_delta_prefix() {
        let mut s = ChatState::default();
        s.entries_by_session.insert("s".into(), vec![ChatEntry::Tool {
            item_id: "i".into(), text: "abc".into(), output_ref: Some("o".into()), loaded_bytes: 0, has_more: true }]);
        s.append_tool_chunk("s", "i", "abcdef", 6, false);
        match &s.entries_by_session["s"][0] { ChatEntry::Tool { text, .. } => assert_eq!(text, "abcdef"), _ => panic!() }
    }

    #[test]
    fn failed_start_only_undoes_its_own_part() {
        let mut s = ChatState::default();
        s.running_sessions.insert("s1".into());
        let old = s.start_begin("s1");
        let newer = s.start_begin("s1");
        s.stopping_sessions.insert("s1".into());
        s.start_failed("s1", old);
        assert!(s.is_running("s1") && s.stopping_sessions.contains("s1"));
        s.start_done("s1", newer);
        assert!(s.pending_starts.is_empty());
        // sessao ociosa: falha limpa o "parando"
        let mut t = ChatState::default();
        let id = t.start_begin("s2");
        t.stopping_sessions.insert("s2".into());
        t.start_failed("s2", id);
        assert!(!t.is_running("s2") && t.stopping_sessions.is_empty());
    }

    #[test]
    fn saved_act_level_does_not_survive_restart() {
        assert_eq!(safe_start_level(SafetyLevel::ObserveAndAct), SafetyLevel::ObserveOnly);
        assert_eq!(safe_start_level(SafetyLevel::Off), SafetyLevel::Off);
        assert_eq!(safe_start_level(SafetyLevel::ObserveOnly), SafetyLevel::ObserveOnly);
    }

    #[test]
    fn session_worktree_removal_deletes_folder_and_its_branch() {
        let repo = std::env::temp_dir().join(format!("muse-app-wt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(ok.status.success());
            String::from_utf8_lossy(&ok.stdout).to_string()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "i"]);
        let name = "wt-test";
        let wt = worktree::create(&repo, name, &worktree_branch(name), "HEAD").unwrap();
        remove_session_worktree(&repo, &wt.to_string_lossy()).unwrap();
        assert!(!wt.exists());
        assert!(git(&["branch", "--list", &worktree_branch(name)]).trim().is_empty());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn truncate_summary_respects_limit() {
        assert_eq!(truncate_summary("curto", 200), "curto");
        let long = "x".repeat(250);
        let out = truncate_summary(&long, 200);
        assert_eq!(out.chars().count(), 200);
        assert!(out.ends_with("..."));
    }

    #[test]
    fn format_approval_choice_includes_scope_when_present() {
        let with_scope = ApprovalChoice {
            choice_id: "c1".to_string(),
            label: "Permitir".to_string(),
            decision: Some("allow".to_string()),
            scope: Some("session".to_string()),
        };
        assert_eq!(format_approval_choice_label(&with_scope), "Permitir [session]");

        let no_scope = ApprovalChoice {
            choice_id: "c2".to_string(),
            label: "Negar".to_string(),
            decision: Some("deny".to_string()),
            scope: None,
        };
        assert_eq!(format_approval_choice_label(&no_scope), "Negar");
    }

    #[test]
    fn chat_state_reduces_streaming_thinking_approvals_and_status() {
        let mut state = ChatState::default();
        state.apply(UiEvent::Status {
            session: "s1".to_string(),
            running: true,
            terminal: None,
        });
        assert!(state.any_running());

        state.apply(UiEvent::Thinking {
            session: "s1".to_string(),
            item: "t1".to_string(),
            delta: "analisando...".to_string(),
        });
        state.apply(UiEvent::ItemDone {
            session: "s1".to_string(),
            item: "t1".to_string(),
            kind: "thinking".to_string(),
            output_ref: None,
        });
        state.apply(UiEvent::Text {
            session: "s1".to_string(),
            item: "m1".to_string(),
            delta: "Ola ".to_string(),
        });
        state.apply(UiEvent::Text {
            session: "s1".to_string(),
            item: "m1".to_string(),
            delta: "mundo".to_string(),
        });

        let entries = state.entries_by_session.get("s1").unwrap();
        assert_eq!(entries.len(), 2);
        assert!(matches!(entries[0], ChatEntry::Thinking { open: false, .. }));
        assert_eq!(
            entries[1],
            ChatEntry::Assistant {
                item_id: "m1".to_string(),
                text: "Ola mundo".to_string(),
            }
        );

        // Approval request + update + resolved
        state.apply(UiEvent::ApprovalRequest {
            session: "s1".to_string(),
            approval_id: "a1".to_string(),
            requirement_id: json!("r1"),
            tool_name: "shell".to_string(),
            summary: "cargo test".to_string(),
            choices: vec![ApprovalChoice {
                choice_id: "allow".to_string(),
                label: "Permitir".to_string(),
                decision: None,
                scope: Some("once".to_string()),
            }],
            updated: false,
        });
        assert_eq!(state.approvals.len(), 1);
        state.apply(UiEvent::ApprovalRequest {
            session: "s1".to_string(),
            approval_id: "a1".to_string(),
            requirement_id: json!("r2"),
            tool_name: String::new(),
            summary: String::new(),
            choices: vec![],
            updated: true,
        });
        assert_eq!(state.approvals[0].requirement_id, json!("r2"));
        assert_eq!(state.approvals[0].tool_name, "shell");

        state.apply(UiEvent::ApprovalResolved {
            session: "s1".to_string(),
            approval_id: "a1".to_string(),
            decision: Some("allow".to_string()),
        });
        assert!(state.approvals.is_empty());

        state.apply(UiEvent::Status {
            session: "s1".to_string(),
            running: false,
            terminal: Some("completed".to_string()),
        });
        assert!(!state.any_running());
    }
}
