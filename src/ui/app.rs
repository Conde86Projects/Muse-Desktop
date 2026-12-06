//! Interface desktop nativa em `eframe`/`egui` para `muse-cowork-rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use serde_json::{json, Value};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

pub use super::config::{acquire_instance_lock, level_state_file_path, AppConfig};
use super::config::{
    load_config, remove_stale_level_files, save_config, spawn_level_heartbeat, write_level_file,
};
use crate::mcp::screen_server::{activity_file_path, click_file_path, SafetyLevel};
use crate::protocol::muse_rpc::{
    ApprovalChoice, MuseHost, PollResult, SandboxMode, SerializedPoller, SessionInfo, UiEvent,
    UserInputQuestion, MAX_OUTPUT_LENGTH_BYTES,
};
use crate::protocol::worktree;

// Fundos monocromaticos, claro ou escuro. A unica cor de destaque para acoes e o azul
// do Muse (#3B82F6, sempre com letra branca por cima). Cor so para significado (estado, erro,
// aviso), em tons que passam 4.5:1 sobre o fundo do tema. O tema vive num atomico
// para as funcoes de cor nao precisarem de contexto.
static DARK_THEME: AtomicBool = AtomicBool::new(false);

fn pick(light: (u8, u8, u8), dark: (u8, u8, u8)) -> egui::Color32 {
    let (r, g, b) = if DARK_THEME.load(Ordering::Relaxed) {
        dark
    } else {
        light
    };
    egui::Color32::from_rgb(r, g, b)
}

fn bg_root() -> egui::Color32 {
    pick((0xff, 0xff, 0xff), (0x0b, 0x0b, 0x0c))
}
fn bg_panel() -> egui::Color32 {
    pick((0xf7, 0xf6, 0xf3), (0x13, 0x13, 0x14))
}
fn bg_elevated() -> egui::Color32 {
    pick((0xff, 0xff, 0xff), (0x1a, 0x1a, 0x1c))
}
/// Borda de campos e botoes: suave, para o campo nao gritar contra o fundo.
/// A borda forte deixava os inputs com cara de moldura cinza no tema escuro.
fn border_control() -> egui::Color32 {
    pick((0xc8, 0xc8, 0xc2), (0x3f, 0x3f, 0x43))
}
fn border_subtle() -> egui::Color32 {
    pick((0xe5, 0xe4, 0xe0), (0x2a, 0x2a, 0x2d))
}
fn text_primary() -> egui::Color32 {
    pick((0x11, 0x11, 0x11), (0xee, 0xee, 0xef))
}
fn text_muted() -> egui::Color32 {
    pick((0x6b, 0x6b, 0x67), (0xa1, 0xa1, 0xa6))
}
/// Tinta principal: botoes primarios (texto na cor do fundo) e titulos.
fn accent_ink() -> egui::Color32 {
    pick((0x11, 0x11, 0x11), (0xee, 0xee, 0xef))
}
/// Azul do Muse, a unica cor de destaque para acoes. E o mesmo azul da seta do
/// overlay do agente (59, 130, 246). O mesmo azul nos dois temas, sempre com
/// letra branca por cima, como o Adrian pediu.
fn accent_blue() -> egui::Color32 {
    pick((0x3b, 0x82, 0xf6), (0x3b, 0x82, 0xf6))
}
/// Texto sobre o azul do Muse: sempre branco.
fn on_accent() -> egui::Color32 {
    egui::Color32::WHITE
}

/// Variantes de botao do sistema de design (skill ui_design_system). Toda tela
/// usa uma destas tres funcoes em vez de montar o botao na mao, para que todos
/// os botoes tenham a mesma altura, o mesmo raio e o mesmo respiro.
fn primary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(on_accent()).strong())
        .fill(accent_blue())
        .corner_radius(egui::CornerRadius::same(8))
}
fn secondary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(text_primary()))
        .corner_radius(egui::CornerRadius::same(8))
}
fn ghost_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(accent_blue()))
        .frame(false)
        .corner_radius(egui::CornerRadius::same(8))
}
fn accent_emerald() -> egui::Color32 {
    pick((0x34, 0x65, 0x38), (0x6f, 0xcf, 0x8a))
}
fn danger_red() -> egui::Color32 {
    pick((0x9f, 0x2f, 0x2d), (0xf2, 0x8b, 0x82))
}
fn warn_amber() -> egui::Color32 {
    pick((0x95, 0x64, 0x00), (0xe3, 0xb3, 0x41))
}
fn danger_tint() -> egui::Color32 {
    pick((0xfd, 0xeb, 0xec), (0x2a, 0x15, 0x17))
}
fn hover_fill() -> egui::Color32 {
    pick((0xef, 0xee, 0xea), (0x24, 0x24, 0x27))
}
fn press_fill() -> egui::Color32 {
    pick((0xe3, 0xe2, 0xde), (0x2e, 0x2e, 0x32))
}

/// Largura maxima do conteudo central (conversa e campo de mensagem).
const CONTENT_MAX_W: f32 = 560.0;

const APPROVAL_SUMMARY_MAX_CHARS: usize = 200;
const TOOL_OUTPUT_PREVIEW_CHARS: usize = 600;

/// Servidor MCP de Computer Use deste app, no formato de `config.mcpServers` do host. Vale na
/// criacao e na retomada da sessao: o caminho do arquivo de nivel muda a cada janela.
fn screen_mcp_servers(level_file: &Path) -> Result<Value, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Não foi possível localizar o executável atual para o MCP: {e}"))?;
    Ok(json!({
        "muse-cowork-screen": {
            "transport": "stdio",
            "command": exe.to_string_lossy().to_string(),
            "args": ["--mcp-screen", "--level-file", level_file.to_string_lossy().to_string()]
        }
    }))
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
        let kind = item
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let text = item
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                item.get("content")
                    .and_then(serde_json::Value::as_array)
                    .map(|parts| {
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
                    format!("Host `muse serve` encerrou.\n{}", stderr_tail.join("\n"))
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
        self.pending_starts
            .entry(session.to_string())
            .or_default()
            .insert(id);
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

/// Uma linha do catalogo de modelos do host (`model/list`).
#[derive(Debug, Clone, PartialEq)]
struct ModelChoice {
    model_id: String,
    label: String,
    provider_id: Option<String>,
    profile_id: Option<String>,
    active: bool,
}

const MODELS_ERROR_PREFIX: &str = "Não consegui listar os modelos";

/// Le `models[]` de `model/list`; linhas sem `modelId` sao ignoradas.
fn parse_models(res: &Value) -> Vec<ModelChoice> {
    let text = |m: &Value, keys: &[&str]| {
        keys.iter()
            .filter_map(|k| m.get(*k).and_then(Value::as_str))
            .find(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    res.get("models")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|m| {
                    let model_id = text(m, &["modelId", "model_id", "id"])?;
                    Some(ModelChoice {
                        label: text(m, &["displayLabel", "display_label", "label"])
                            .unwrap_or_else(|| model_id.clone()),
                        provider_id: text(m, &["providerId", "provider_id"]),
                        profile_id: text(m, &["profileId", "profile_id"]),
                        active: m.get("isActive").and_then(Value::as_bool).unwrap_or(false),
                        model_id,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Anexo do campo de mensagem: imagem vai como parte `image` do turno; outros arquivos
/// viram uma linha com o caminho, porque o host so aceita texto, imagem e skill.
#[derive(Debug, Clone)]
struct Attachment {
    name: String,
    kind: AttachKind,
}

#[derive(Debug, Clone)]
enum AttachKind {
    Image { media_type: String, base64: String },
    Path(String),
}

/// Transforma o erro cru do host em uma frase com causa e proximo passo. A primeira linha e a
/// mensagem; depois de `\n` vem o detalhe tecnico, que o aviso mostra em letra menor.
fn friendly_error(action: &str, raw: &str) -> String {
    if raw.contains("approval_mode_ceiling") || raw.contains("approval mode ceiling") {
        return format!(
            "O host não permite esse modo de aprovação neste ambiente. Escolha outro modo.\nDetalhe: {raw}"
        );
    }
    let cause = if raw.contains("timed out") {
        "o host demorou demais para responder"
    } else if raw.contains("write failed") || raw.contains("dropped") || raw.contains("EOF") {
        "o host não está respondendo"
    } else {
        ""
    };
    if cause.is_empty() {
        format!(
            "Não consegui {action}. Tente de novo; se continuar, reconecte o host.\nDetalhe: {raw}"
        )
    } else {
        format!(
            "Não consegui {action}: {cause}. Tente de novo ou reconecte o host.\nDetalhe: {raw}"
        )
    }
}

/// Modo a mostrar quando a troca de aprovacao falhou: volta ao anterior, salvo se o
/// usuario ja escolheu outro modo enquanto o host respondia.
fn reverted_approval_mode(current: &str, attempted: &str, prev: &str) -> String {
    if current == attempted {
        prev.to_string()
    } else {
        current.to_string()
    }
}

/// Acrescenta `note` ao fim da primeira linha (a mensagem), antes do detalhe tecnico.
fn with_note(error: &str, note: &str) -> String {
    match error.split_once('\n') {
        Some((head, detail)) => format!("{head} {note}\n{detail}"),
        None => format!("{error} {note}"),
    }
}

/// Busca o catalogo de modelos quando a sessao ativa mudou, e tenta de novo depois de uma
/// falha so quando o prazo do `retry_at` passar (evita repetir a cada quadro).
fn should_fetch_models(
    models_for: Option<&str>,
    active: &str,
    retry_at: Option<Instant>,
    now: Instant,
) -> bool {
    models_for != Some(active) && retry_at.is_none_or(|t| now >= t)
}

/// Rascunho do campo de mensagem por sessao: troca de sessao guarda o atual e carrega o outro.
type Drafts = HashMap<String, (String, Vec<Attachment>)>;

fn swap_draft(
    drafts: &mut Drafts,
    from: Option<&str>,
    to: Option<&str>,
    composer: &mut String,
    attachments: &mut Vec<Attachment>,
) {
    if let Some(from) = from {
        let current = (std::mem::take(composer), std::mem::take(attachments));
        if current.0.is_empty() && current.1.is_empty() {
            drafts.remove(from);
        } else {
            drafts.insert(from.to_string(), current);
        }
    }
    if let Some((text, atts)) = to.and_then(|t| drafts.remove(t)) {
        *composer = text;
        *attachments = atts;
    }
}

/// O que o usuario enviou, guardado ate o host confirmar o turno: se o envio falhar,
/// volta para o campo de mensagem em vez de se perder.
struct SentDraft {
    text: String,
    attachments: Vec<Attachment>,
}

/// Devolve o rascunho ao campo so se o usuario ainda nao escreveu outra coisa.
fn restore_draft(
    composer: &mut String,
    attachments: &mut Vec<Attachment>,
    draft: SentDraft,
) -> bool {
    if !composer.trim().is_empty() || !attachments.is_empty() {
        return false;
    }
    *composer = draft.text;
    *attachments = draft.attachments;
    true
}

/// Texto que aparece no chat: a mensagem inteira mais a lista de anexos.
fn user_bubble_text(original: &str, attachment_names: &[&str]) -> String {
    if attachment_names.is_empty() {
        original.to_string()
    } else {
        format!("{original}\n[anexos: {}]", attachment_names.join(", "))
    }
}

fn load_attachment(path: &Path) -> Result<Attachment, String> {
    use base64::Engine;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("arquivo")
        .to_string();
    let media_type = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    };
    let Some(media_type) = media_type else {
        return Ok(Attachment {
            name,
            kind: AttachKind::Path(path.display().to_string()),
        });
    };
    // O tamanho vem dos metadados: ler primeiro um arquivo enorme travaria a janela.
    let size = std::fs::metadata(path)
        .map_err(|e| format!("Não li {name}: {e}"))?
        .len();
    if size == 0 || size > crate::protocol::muse_rpc::MAX_TURN_IMAGE_BYTES as u64 {
        return Err(format!("{name}: a imagem precisa ter até 5 MB."));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Não li {name}: {e}"))?;
    Ok(Attachment {
        name,
        kind: AttachKind::Image {
            media_type: media_type.to_string(),
            base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        },
    })
}

/// Mensagens retornadas das tarefas tokio assincronas para a thread da UI.
enum AsyncMsg {
    AttachmentsLoaded(Vec<Result<Attachment, String>>),
    ModelsLoaded {
        session_id: String,
        result: Result<Vec<ModelChoice>, String>,
    },
    ModelSet {
        session_id: String,
        model_id: String,
        result: Result<(), String>,
    },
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
    ApprovalModeFailed {
        attempted: String,
        prev_mode: String,
        error: String,
    },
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
    /// Atualizado pela tarefa de fundo: o agente usou a tela ha pouco.
    agent_active: Arc<AtomicBool>,
    /// Degrade azul nas bordas do monitor enquanto o agente usa a tela.
    agent_overlay: super::overlay::AgentOverlay,
    /// Reconexao automatica: tentativas seguidas e quando tentar de novo.
    retries: u32,
    retry_at: Option<Instant>,
    /// Desde quando o host atual esta de pe; so depois de `STABLE_HOST` o contador de falhas zera.
    connected_at: Option<Instant>,
    act_confirmed_this_session: bool,
    pending_act_dialog: bool,
    settings_open: bool,
    pending_kill_dialog: bool,
    /// Liga a conexao automatica; apos uma falha so volta quando o usuario muda algo.
    auto_connect: bool,
    connecting: bool,
    models: Vec<ModelChoice>,
    models_for: Option<String>,
    attachments: Vec<Attachment>,
    sent_drafts: HashMap<u64, SentDraft>,
    drafts: Drafts,
    draft_for: Option<String>,
    models_retry_at: Option<Instant>,
    picking_files: bool,

    selected_project: Option<String>,
    new_project_input: String,
    isolate_worktree: bool,
    approval_mode: String,
    session_filter: String,
    /// Ctrl+K pediu foco na busca de sessões; consumido em `render_sidebar_body`.
    focus_session_search: bool,
    /// Formulário de adição de MCP próprio em Configurações.
    mcp_new_name: String,
    mcp_new_command: String,
    mcp_new_args: String,
    mcp_form_error: Option<String>,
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
        let config = load_config();
        apply_theme(&cc.egui_ctx, config.dark_theme);
        let level_file = level_state_file_path();
        remove_stale_level_files();
        let _ = write_level_file(&level_file, config.computer_use_level);
        let agent_overlay = super::overlay::AgentOverlay::spawn(click_file_path(&level_file));
        let agent_active = Arc::new(AtomicBool::new(false));
        spawn_level_heartbeat(
            &rt,
            cc.egui_ctx.clone(),
            level_file.clone(),
            agent_active.clone(),
        );
        let selected_project = config.projects.first().cloned();
        let (tx, rx) = mpsc::unbounded_channel();

        Self {
            rt,
            config,
            level_file,
            agent_active,
            agent_overlay,
            retries: 0,
            retry_at: None,
            connected_at: None,
            act_confirmed_this_session: false,
            pending_act_dialog: false,
            settings_open: false,
            pending_kill_dialog: false,
            auto_connect: true,
            connecting: false,
            models: Vec::new(),
            models_for: None,
            attachments: Vec::new(),
            sent_drafts: HashMap::new(),
            drafts: HashMap::new(),
            draft_for: None,
            models_retry_at: None,
            picking_files: false,
            selected_project,
            new_project_input: String::new(),
            isolate_worktree: false,
            approval_mode: "workspace".to_string(),
            session_filter: String::new(),
            focus_session_search: false,
            mcp_new_name: String::new(),
            mcp_new_command: String::new(),
            mcp_new_args: String::new(),
            mcp_form_error: None,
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
                AsyncMsg::AttachmentsLoaded(items) => {
                    self.picking_files = false;
                    for item in items {
                        if self.attachments.len() >= crate::protocol::muse_rpc::MAX_TURN_IMAGES {
                            self.banner_error =
                                Some("Máximo de 7 anexos por mensagem.".to_string());
                            break;
                        }
                        match item {
                            Ok(a) => self.attachments.push(a),
                            Err(e) => self.banner_error = Some(e),
                        }
                    }
                }
                AsyncMsg::ModelsLoaded { session_id, result } => {
                    if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                        match result {
                            Ok(models) => {
                                self.models = models;
                                self.models_retry_at = None;
                                if self.status_line.starts_with(MODELS_ERROR_PREFIX) {
                                    self.status_line.clear();
                                }
                            }
                            Err(e) => {
                                self.models.clear();
                                self.status_line = format!("{MODELS_ERROR_PREFIX}: {e}");
                                // Tenta de novo em 3 s: uma falha logo apos conectar e comum.
                                self.models_for = None;
                                self.models_retry_at =
                                    Some(Instant::now() + Duration::from_secs(3));
                            }
                        }
                    }
                }
                AsyncMsg::ModelSet {
                    session_id,
                    model_id,
                    result,
                } => match result {
                    Ok(()) => {
                        if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                            for m in &mut self.models {
                                m.active = m.model_id == model_id;
                            }
                        }
                    }
                    Err(e) => {
                        self.banner_error = Some(friendly_error("trocar o modelo", &e));
                        self.models_for = None; // recarrega o estado real do host
                    }
                },
                AsyncMsg::HostConnected {
                    workspace,
                    host,
                    poller,
                    sessions,
                } => {
                    self.connecting = false;
                    self.retry_at = None;
                    self.connected_at = Some(Instant::now());
                    self.status_line = format!(
                        "Conectado: {} {} ({workspace})",
                        host.info.server_name, host.info.server_version
                    );
                    self.host = Some(host);
                    self.host_workspace = Some(workspace);
                    self.poller = Some(poller);
                    self.sessions = sessions;
                    self.models.clear();
                    self.models_for = None;
                    self.banner_error = None;
                    // Uma sessao do host anterior nao vale neste host.
                    let still_valid = self
                        .active_session_id
                        .as_ref()
                        .is_some_and(|id| self.sessions.iter().any(|s| &s.session_id == id));
                    if !still_valid {
                        self.active_session_id =
                            self.sessions.first().map(|s| s.session_id.clone());
                    }
                    self.chat.pending_starts.clear();
                    self.sent_drafts.clear();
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
                    self.connecting = false;
                    self.banner_error = Some(e);
                    self.status_line = "Erro no host".to_string();
                    self.schedule_reconnect();
                }
                AsyncMsg::HostStopped => {
                    self.host = None;
                    self.poller = None;
                    self.host_workspace = None;
                    self.models.clear();
                    self.models_for = None;
                    self.chat.running_sessions.clear();
                    self.chat.pending_starts.clear();
                    self.sent_drafts.clear();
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
                AsyncMsg::ApprovalModeFailed {
                    attempted,
                    prev_mode,
                    error,
                } => {
                    self.approval_mode =
                        reverted_approval_mode(&self.approval_mode, &attempted, &prev_mode);
                    self.banner_error = Some(error);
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
                    Err(e) => self.banner_error = Some(format!("Não removeu o worktree: {e}")),
                },
                AsyncMsg::TurnStartOk { session_id, id } => {
                    self.sent_drafts.remove(&id);
                    self.chat.start_done(&session_id, id);
                    self.kick_poll();
                }
                AsyncMsg::TurnStartFailed {
                    session_id,
                    id,
                    error,
                } => {
                    self.chat.start_failed(&session_id, id);
                    let back = self.active_session_id.as_deref() == Some(session_id.as_str())
                        && self.sent_drafts.remove(&id).is_some_and(|d| {
                            restore_draft(&mut self.composer_text, &mut self.attachments, d)
                        });
                    self.sent_drafts.remove(&id);
                    self.banner_error = Some(if back {
                        with_note(&error, "Sua mensagem voltou para o campo.")
                    } else {
                        error
                    });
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
                } => {
                    match result {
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
                    }
                }
                AsyncMsg::InputAnswerFinished {
                    session_id,
                    input_id,
                    result,
                } => match result {
                    Ok(()) => {
                        self.chat
                            .input_prompts
                            .retain(|p| !(p.session_id == session_id && p.input_id == input_id));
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
                        self.chat.append_tool_chunk(
                            &session_id,
                            &item_id,
                            &chunk,
                            next_offset,
                            has_more,
                        );
                    }
                    Err(err) => {
                        self.banner_error =
                            Some(friendly_error("carregar a saída da ferramenta", &err));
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
        self.connecting = true;
        self.banner_error = None;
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

    /// Servidores MCP da sessão: o de tela embutido + os próprios habilitados
    /// (`AppConfig::custom_mcp_servers_json`), num único objeto. Se o de tela
    /// falhar, devolve só os próprios — a sessão não falha por causa da tela.
    /// Devolve `None` se não houver nenhum servidor.
    fn session_mcp_servers(&self) -> Option<Value> {
        let mut merged = serde_json::Map::new();
        if let Ok(screen) = screen_mcp_servers(&self.level_file) {
            if let Some(obj) = screen.as_object() {
                merged.extend(obj.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
        let custom = self.config.custom_mcp_servers_json();
        if let Some(obj) = custom.as_object() {
            merged.extend(obj.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        if merged.is_empty() {
            None
        } else {
            Some(Value::Object(merged))
        }
    }

    fn start_new_session(&mut self) {
        let Some(host) = self.host.clone() else {
            self.banner_error =
                Some("Conecte ao host `muse` antes de criar uma sessão.".to_string());
            return;
        };
        let Some(base_workspace) = self.selected_project.clone() else {
            self.banner_error = Some("Selecione ou adicione um projeto primeiro.".to_string());
            return;
        };

        let use_worktree = self.isolate_worktree;
        let approval_mode = self.approval_mode.clone();
        // Sempre registra: com o nível `Off` o servidor lista zero ferramentas, e assim
        // trocar o nível na barra superior vale também para sessões já abertas.
        // Calculado aqui (não na tarefa): `session_mcp_servers` lê `self.config`.
        let mcp_servers = self.session_mcp_servers();
        let tx = self.tx.clone();

        self.rt.spawn(async move {
            let project_root = PathBuf::from(&base_workspace);
            let (session_root, moved_root) = if use_worktree {
                let full_id = uuid::Uuid::now_v7().simple().to_string();
                let short_id = &full_id[full_id.len() - 8..]; // o inicio do v7 e a hora; o fim e aleatorio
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
                        let _ =
                            tx.send(AsyncMsg::SendError(format!("Erro ao criar worktree: {e}")));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(AsyncMsg::SendError(format!(
                            "Tarefa de worktree falhou: {e}"
                        )));
                        return;
                    }
                }
            } else {
                (base_workspace, None)
            };

            // O merge (tela + MCPs próprios) já foi feito em `session_mcp_servers`.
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
                    let _ = tx.send(AsyncMsg::SendError(friendly_error("criar a sessão", &e)));
                }
            }
        });
    }

    /// Remove o worktree da sessao ativa (git recusa se houver alteracoes nao salvas).
    fn remove_active_worktree(&mut self) {
        let (Some(sid), Some(project)) =
            (self.active_session_id.clone(), self.host_workspace.clone())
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
            let _ = tx.send(AsyncMsg::WorktreeRemoved {
                session_id: sid,
                result,
            });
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
        // Imagens viram partes do turno; outros arquivos entram como linhas de caminho no texto.
        let attachments = std::mem::take(&mut self.attachments);
        let original = text.clone();
        let mut text = text;
        let mut images: Vec<(String, String)> = Vec::new();
        for a in &attachments {
            match &a.kind {
                AttachKind::Image { media_type, base64 } => {
                    images.push((media_type.clone(), base64.clone()));
                }
                AttachKind::Path(p) => text.push_str(&format!("\n[arquivo anexado: {p}]")),
            }
        }
        let names: Vec<&str> = attachments.iter().map(|a| a.name.as_str()).collect();
        self.chat
            .push_user_message(&session_id, user_bubble_text(&original, &names));
        // Marca como rodando ja: o Parar funciona antes do primeiro poll drenar turn/started.
        let send_id = self.chat.start_begin(&session_id);
        self.sent_drafts.insert(
            send_id,
            SentDraft {
                text: original,
                attachments,
            },
        );

        let tx = self.tx.clone();
        self.rt.spawn(async move {
            match host
                .send_input(&session_id, &text, &images, moved_root.as_deref())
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
                        error: friendly_error("enviar a mensagem", &e),
                    });
                }
            }
        });
        self.kick_poll();
    }

    /// Busca o catalogo de modelos quando a sessao ativa muda (uma vez por sessao).
    fn refresh_models(&mut self) {
        let Some(sid) = self.active_session_id.clone() else {
            return;
        };
        if !should_fetch_models(
            self.models_for.as_deref(),
            &sid,
            self.models_retry_at,
            Instant::now(),
        ) {
            return;
        }
        let Some(host) = self.host.clone().filter(|h| h.is_alive()) else {
            return;
        };
        self.models_for = Some(sid.clone());
        self.models.clear();
        let tx = self.tx.clone();
        let mcp = self.session_mcp_servers();
        self.rt.spawn(async move {
            // O host so responde `model/list` de sessao carregada; retomar antes evita o erro
            // `sessionNotLoaded` ao abrir uma sessao antiga logo apos conectar.
            let _ = host.resume_session(&sid, mcp).await;
            let result = host
                .request("model/list", json!({ "sessionId": sid }))
                .await
                .map(|v| parse_models(&v));
            let _ = tx.send(AsyncMsg::ModelsLoaded {
                session_id: sid,
                result,
            });
        });
    }

    fn pick_model(&mut self, choice: ModelChoice) {
        let (Some(host), Some(sid)) = (self.host.clone(), self.active_session_id.clone()) else {
            return;
        };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let mut model = json!({ "modelId": choice.model_id });
            if let Some(p) = &choice.provider_id {
                model["providerId"] = json!(p);
            }
            if let Some(p) = &choice.profile_id {
                model["profileId"] = json!(p);
            }
            let result = host
                .request(
                    "session/setModel",
                    json!({
                        "commandId": crate::protocol::muse_rpc::new_command_id(),
                        "sessionId": sid,
                        "model": model,
                    }),
                )
                .await
                .map(|_| ());
            let _ = tx.send(AsyncMsg::ModelSet {
                session_id: sid,
                model_id: choice.model_id,
                result,
            });
        });
    }

    /// Abre o seletor de arquivos do sistema sem travar a janela; os escolhidos chegam em
    /// `AttachmentsLoaded` (maximo de 7 anexos).
    fn pick_attachments(&mut self) {
        if self.picking_files {
            return;
        }
        self.picking_files = true;
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Anexar arquivos")
                .add_filter("Imagens", &["png", "jpg", "jpeg", "gif", "webp"])
                .add_filter("Todos os arquivos", &["*"])
                .pick_files()
                .await
                .unwrap_or_default();
            let loaded = picked.iter().map(|h| load_attachment(h.path())).collect();
            let _ = tx.send(AsyncMsg::AttachmentsLoaded(loaded));
        });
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
        let mcp = self.session_mcp_servers();
        self.rt.spawn(async move {
            if let Err(e) = host.resume_session(&session_id, mcp).await {
                let _ = tx.send(AsyncMsg::SendError(friendly_error("retomar a sessão", &e)));
                return;
            }
            if has_history {
                return;
            }
            match host.read_session(&session_id, false).await {
                Ok(read) => {
                    let entries = history_entries(&read);
                    let _ = tx.send(AsyncMsg::SessionHistory {
                        session_id,
                        entries,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AsyncMsg::SendError(friendly_error(
                        "carregar o histórico da sessão",
                        &e,
                    )));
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
                    error: friendly_error("interromper o turno", &e),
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

    /// Agenda a proxima tentativa com espera crescente; passou do limite, desiste ate o usuario agir.
    fn schedule_reconnect(&mut self) {
        if let Some(wait) = reconnect_delay(self.retries) {
            self.retry_at = Some(Instant::now() + wait);
            self.retries += 1;
            self.status_line = format!(
                "Reconectando em {} s (tentativa {} de {MAX_RECONNECTS})",
                wait.as_secs(),
                self.retries
            );
        } else {
            self.status_line =
                "Não consegui reconectar; use Testar e conectar em Configurações".to_string();
        }
    }

    fn persist_config(&mut self) {
        if let Err(e) = save_config(&self.config) {
            self.banner_error = Some(format!("Não consegui salvar as configurações: {e}"));
        }
    }

    fn apply_computer_use_level(&mut self, level: SafetyLevel) {
        self.config.computer_use_level = level;
        self.persist_config();
        if let Err(e) = write_level_file(&self.level_file, level) {
            self.banner_error = Some(e);
        } else {
            self.status_line = format!("Computer Use: {}", level.label_pt());
        }
    }

    /// Ajustes tecnicos (binario, nivel de Computer Use, aprovacao, tema, host) ficam aqui,
    /// fora da tela principal.
    fn render_settings(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut open = true;
        egui::Window::new("Configurações")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(420.0)
            .show(ctx, |ui| {
                // O espacamento entre itens (8) soma com cada add_space: 16 aqui
                // da 24 reais entre secoes e 4 da 12 reais entre grupos de controles.
                ui.spacing_mut().item_spacing.y = 8.0;

                section_label(ui, "Aparência");
                let mut dark = self.config.dark_theme;
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut dark, false, "Claro");
                    ui.selectable_value(&mut dark, true, "Escuro");
                });
                if dark != self.config.dark_theme {
                    self.config.dark_theme = dark;
                    apply_theme(ctx, dark);
                    self.persist_config();
                }

                ui.add_space(16.0);
                section_label(ui, "Computer Use");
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
                                .selectable_label(current_level == candidate, candidate.label_pt())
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

                ui.add_space(16.0);
                section_label(ui, "MCPs");
                // Servidor embutido: o de Computer Use, sempre presente.
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("muse-cowork-screen").strong());
                    ui.label(
                        egui::RichText::new("Embutido — Computer Use")
                            .small()
                            .color(text_muted()),
                    );
                });
                ui.label(
                    egui::RichText::new(format!(
                        "Nível: {}",
                        self.config.computer_use_level.label_pt()
                    ))
                    .small()
                    .color(text_muted()),
                );
                // Servidores próprios: checkbox de habilitado, nome, comando +
                // args em texto pequeno e Remover. As mudanças são aplicadas
                // depois do laço, para não mutar a lista durante a iteração.
                ui.add_space(4.0);
                let mut toggle: Option<(usize, bool)> = None;
                let mut remove_mcp: Option<usize> = None;
                for (idx, server) in self.config.mcp_servers.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let mut enabled = server.enabled;
                        if ui.checkbox(&mut enabled, "").changed() {
                            toggle = Some((idx, enabled));
                        }
                        ui.label(egui::RichText::new(&server.name).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(ghost_button("Remover")).clicked() {
                                remove_mcp = Some(idx);
                            }
                        });
                    });
                    let detail = if server.args.is_empty() {
                        server.command.clone()
                    } else {
                        format!("{} {}", server.command, server.args.join(" "))
                    };
                    ui.label(egui::RichText::new(detail).small().color(text_muted()));
                    ui.add_space(4.0);
                }
                if let Some((idx, enabled)) = toggle {
                    if let Some(server) = self.config.mcp_servers.get_mut(idx) {
                        server.enabled = enabled;
                    }
                    self.persist_config();
                }
                if let Some(idx) = remove_mcp {
                    self.config.mcp_servers.remove(idx);
                    self.persist_config();
                }
                ui.add_space(4.0);
                ui.add_sized(
                    egui::vec2(ui.available_width(), 36.0),
                    egui::TextEdit::singleline(&mut self.mcp_new_name)
                        .hint_text("Nome do servidor")
                        .margin(egui::Margin::symmetric(12, 9)),
                );
                ui.add_space(4.0);
                ui.add_sized(
                    egui::vec2(ui.available_width(), 36.0),
                    egui::TextEdit::singleline(&mut self.mcp_new_command)
                        .hint_text("Comando (ex.: npx)")
                        .margin(egui::Margin::symmetric(12, 9)),
                );
                ui.add_space(4.0);
                ui.add_sized(
                    egui::vec2(ui.available_width(), 36.0),
                    egui::TextEdit::singleline(&mut self.mcp_new_args)
                        .hint_text("Argumentos, separados por espaço")
                        .margin(egui::Margin::symmetric(12, 9)),
                );
                ui.add_space(4.0);
                if ui.add(secondary_button("Adicionar servidor")).clicked() {
                    let name = self.mcp_new_name.trim().to_string();
                    let command = self.mcp_new_command.trim().to_string();
                    let args: Vec<String> = self
                        .mcp_new_args
                        .split_whitespace()
                        .map(str::to_string)
                        .collect();
                    if name.is_empty() {
                        self.mcp_form_error = Some("Dê um nome ao servidor.".to_string());
                    } else if command.is_empty() {
                        self.mcp_form_error = Some("Informe o comando do servidor.".to_string());
                    } else {
                        match self.config.add_mcp_server(&name, &command, args) {
                            Ok(()) => {
                                self.mcp_new_name.clear();
                                self.mcp_new_command.clear();
                                self.mcp_new_args.clear();
                                self.mcp_form_error = None;
                                self.persist_config();
                            }
                            Err(e) => self.mcp_form_error = Some(e),
                        }
                    }
                }
                if let Some(err) = &self.mcp_form_error {
                    ui.label(egui::RichText::new(err).small().color(danger_red()));
                }

                ui.add_space(16.0);
                section_label(ui, "Aprovação de ferramentas");
                let prev_mode = self.approval_mode.clone();
                egui::ComboBox::from_id_salt("approval_mode_combo")
                    .selected_text(approval_label(&self.approval_mode))
                    .show_ui(ui, |ui| {
                        for m in ["ask", "workspace", "yolo"] {
                            ui.selectable_value(
                                &mut self.approval_mode,
                                m.to_string(),
                                approval_label(m),
                            );
                        }
                    });
                if self.approval_mode != prev_mode {
                    if let (Some(host), Some(sid)) =
                        (self.host.clone(), self.active_session_id.clone())
                    {
                        let mode = self.approval_mode.clone();
                        let prev = prev_mode.clone();
                        let tx = self.tx.clone();
                        self.rt.spawn(async move {
                            if let Err(e) = host.set_approval_mode(&sid, &mode).await {
                                let _ = tx.send(AsyncMsg::ApprovalModeFailed {
                                    attempted: mode,
                                    prev_mode: prev,
                                    error: friendly_error("mudar o modo de aprovação", &e),
                                });
                            } else {
                                let _ = tx.send(AsyncMsg::StatusNotice(format!(
                                    "Modo de aprovação alterado para '{}'",
                                    approval_label(&mode)
                                )));
                            }
                        });
                    }
                }

                ui.add_space(16.0);
                section_label(ui, "Programa muse");
                let bin_resp = ui.add_sized(
                    egui::vec2(ui.available_width(), 36.0),
                    egui::TextEdit::singleline(&mut self.config.muse_binary)
                        .hint_text("muse ou caminho completo")
                        .margin(egui::Margin::symmetric(12, 9)),
                );
                if bin_resp.lost_focus() {
                    self.persist_config();
                }
                ui.horizontal(|ui| {
                    let can_test = self.selected_project.is_some() && !self.connecting;
                    if ui
                        .add_enabled(can_test, primary_button("Testar e conectar"))
                        .clicked()
                    {
                        self.persist_config();
                        if let Some(proj) = self.selected_project.clone() {
                            self.connect_host(proj);
                        }
                    }
                    if self.selected_project.is_none() {
                        ui.label(
                            egui::RichText::new("Adicione um projeto para testar.")
                                .small()
                                .color(text_muted()),
                        );
                    }
                });
                if !connected_for_test(self) {
                    if let Some(err) = &self.banner_error {
                        ui.label(
                            egui::RichText::new(err.lines().next().unwrap_or(""))
                                .small()
                                .color(danger_red()),
                        );
                    }
                }
                ui.add_space(4.0);
                ui.checkbox(
                    &mut self.isolate_worktree,
                    "Isolar cada sessão em git worktree",
                );

                ui.add_space(16.0);
                section_label(ui, "Projetos");
                let mut remove: Option<String> = None;
                for proj in self.config.projects.clone() {
                    // Linha do projeto: so o nome da pasta a esquerda, com o
                    // caminho completo no hover, e o Remover a direita. Antes o
                    // caminho inteiro ia por baixo do botao e quebrava a linha.
                    let row_w = ui.available_width();
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2((row_w - 104.0).max(80.0), 36.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.label(egui::RichText::new(project_name(&proj)))
                                    .on_hover_text(&proj);
                            },
                        );
                        if ui.add(secondary_button("Remover")).clicked() {
                            remove = Some(proj.clone());
                        }
                    });
                }
                if let Some(p) = remove {
                    self.config.projects.retain(|x| x != &p);
                    if self.selected_project.as_deref() == Some(p.as_str()) {
                        self.selected_project = self.config.projects.first().cloned();
                    }
                    self.persist_config();
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        egui::vec2(280.0, 36.0),
                        egui::TextEdit::singleline(&mut self.new_project_input)
                            .hint_text("Caminho da pasta...")
                            .margin(egui::Margin::symmetric(12, 9)),
                    );
                    if ui.add(secondary_button("Adicionar")).clicked() {
                        let p = self.new_project_input.trim().to_string();
                        if !p.is_empty() && !self.config.projects.contains(&p) {
                            self.config.projects.push(p.clone());
                            self.selected_project = Some(p);
                            self.auto_connect = true;
                            self.new_project_input.clear();
                            self.persist_config();
                        }
                    }
                });

                ui.add_space(16.0);
                section_label(ui, "Host");
                let connected = self.host.as_ref().is_some_and(|h| h.is_alive());
                ui.horizontal(|ui| {
                    status_dot(ui, connected);
                    ui.label(if connected {
                        "Conectado"
                    } else {
                        "Desconectado"
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let kill_btn = secondary_button("Encerrar host");
                        if ui.add_enabled(self.host.is_some(), kill_btn).clicked() {
                            if self.chat.any_running() {
                                self.pending_kill_dialog = true;
                            } else {
                                self.kill_host();
                            }
                        }
                    });
                });
            });
        self.settings_open = open;
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .default_width(240.0)
            .min_width(240.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(bg_panel())
                    .inner_margin(egui::Margin::symmetric(12, 16)),
            )
            .show(ctx, |ui| {
                let connected = self.host.as_ref().is_some_and(|h| h.is_alive());

                // Rodape fixo: configuracoes e estado do host.
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        status_dot(ui, connected);
                        ui.label(
                            egui::RichText::new(if connected {
                                "Conectado"
                            } else if self.connecting {
                                "Conectando…"
                            } else {
                                "Desconectado"
                            })
                            .small()
                            .color(text_muted()),
                        );
                    });
                    if ui
                        .add(
                            ghost_button("Configurações")
                                .min_size(egui::vec2(ui.available_width(), 36.0)),
                        )
                        .clicked()
                    {
                        self.settings_open = true;
                    }
                    ui.add_space(4.0);
                    ui.separator();

                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        self.render_sidebar_body(ui, connected);
                    });
                });
            });
    }

    fn render_sidebar_body(&mut self, ui: &mut egui::Ui, connected: bool) {
        // Marca
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 8.0, accent_ink());
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "M",
                egui::FontId::proportional(15.0),
                bg_root(),
            );
            ui.label(egui::RichText::new("Muse").size(18.0).strong());
        });
        ui.add_space(16.0);

        // Projeto + acao principal
        let width = ui.available_width();
        if self.config.projects.is_empty() {
            ui.label(egui::RichText::new("Nenhum projeto ainda.").color(text_muted()));
            if ui
                .add(secondary_button("Adicionar projeto").min_size(egui::vec2(width, 36.0)))
                .clicked()
            {
                self.settings_open = true;
            }
        } else {
            let selected_text = self
                .selected_project
                .as_deref()
                .map(project_name)
                .unwrap_or_else(|| "Escolher projeto".to_string());
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("project_combo")
                    .selected_text(selected_text)
                    .width(width - 44.0)
                    .show_ui(ui, |ui| {
                        for proj in self.config.projects.clone() {
                            let sel = self.selected_project.as_deref() == Some(proj.as_str());
                            if ui.selectable_label(sel, project_name(&proj)).clicked() {
                                self.selected_project = Some(proj);
                                self.auto_connect = true;
                            }
                        }
                    });
                // "+" sempre visível: abre Configurações para adicionar projeto.
                if ui
                    .add(secondary_button("+").min_size(egui::vec2(36.0, 36.0)))
                    .on_hover_text("Adicionar projeto")
                    .clicked()
                {
                    self.settings_open = true;
                }
            });
            // Linha compacta: caminho do projeto selecionado, truncado, com o
            // caminho completo no hover; Remover à direita (mesma lógica de
            // Configurações › Projetos).
            if let Some(proj) = self.selected_project.clone() {
                let mut remove_selected = false;
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2((width - 84.0).max(60.0), 36.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.label(
                                egui::RichText::new(truncate_summary(&proj, 30))
                                    .small()
                                    .color(text_muted()),
                            )
                            .on_hover_text(&proj);
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ghost_button("Remover")).clicked() {
                            remove_selected = true;
                        }
                    });
                });
                if remove_selected {
                    self.config.projects.retain(|x| x != &proj);
                    if self.selected_project.as_deref() == Some(proj.as_str()) {
                        self.selected_project = self.config.projects.first().cloned();
                    }
                    self.persist_config();
                }
            }
            ui.add_space(8.0);

            let same_workspace = self.selected_project.is_some()
                && self.host_workspace == self.selected_project
                && connected;
            // Sem botao de conectar: o app conecta sozinho; falhas se resolvem em Configuracoes.
            if same_workspace {
                // Botao principal sempre cheio, como no app de referencia.
                let btn = primary_button("+ Nova sessão").min_size(egui::vec2(width, 36.0));
                if ui.add(btn).clicked() {
                    self.start_new_session();
                }
            } else if self.connecting {
                ui.label(
                    egui::RichText::new("Conectando ao Muse…")
                        .small()
                        .color(warn_amber()),
                );
            } else {
                ui.label(
                    egui::RichText::new("Sem conexão. Veja Configurações › Programa muse.")
                        .small()
                        .color(danger_red()),
                );
            }
        }

        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Sessões").strong().size(15.0));
            ui.label(
                egui::RichText::new(self.sessions.len().to_string())
                    .small()
                    .color(text_muted()),
            );
        });
        ui.add_space(4.0);
        // Busca: filtra a lista pelo titulo. Campo de busca com a mesma
        // altura dos botoes (36), com o texto centralizado na vertical.
        // Sem a margem vertical simetrica o texto ficava grudado no topo.
        // O id estavel ("session_search") e o que o Ctrl+K usa para pedir o foco.
        let search_resp = ui.add_sized(
            egui::vec2(ui.available_width(), 36.0),
            egui::TextEdit::singleline(&mut self.session_filter)
                .hint_text("Buscar nas sessões")
                .font(egui::TextStyle::Body)
                .id_salt("session_search")
                .margin(egui::Margin::symmetric(12, 9)),
        );
        if self.focus_session_search {
            ui.memory_mut(|mem| mem.request_focus(search_resp.id));
            self.focus_session_search = false;
        }
        ui.add_space(4.0);

        let has_worktree = self.active_session_id.as_ref().is_some_and(|id| {
            self.session_moved_roots.contains_key(id) && !self.chat.is_running(id)
        });
        if has_worktree
            && ui
                .add(secondary_button("Remover worktree da sessão"))
                .clicked()
        {
            self.remove_active_worktree();
        }
        let sessions = &self.sessions;
        let query = self.session_filter.trim().to_lowercase();
        let groups = group_sessions(sessions, &query, chrono::Local::now().fixed_offset());
        let active = self.active_session_id.clone();
        let mut open_session: Option<String> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if sessions.is_empty() {
                    ui.label(
                        egui::RichText::new("Nenhuma sessão.")
                            .small()
                            .color(text_muted()),
                    );
                } else if groups.is_empty() {
                    ui.label(
                        egui::RichText::new("Nada encontrado.")
                            .small()
                            .color(text_muted()),
                    );
                }
                for g in &groups {
                    let total: usize = g.projects.iter().map(|(_, l)| l.len()).sum();
                    // Hoje aberto, os outros recolhidos; numa busca tudo abre para mostrar os achados.
                    egui::CollapsingHeader::new(
                        egui::RichText::new(format!("{}  {total}", g.bucket.label()))
                            .strong()
                            .small(),
                    )
                    .id_salt(("day_group", g.bucket.label()))
                    .default_open(g.bucket == DayBucket::Today)
                    .open(if query.is_empty() { None } else { Some(true) })
                    .show(ui, |ui| {
                        let several = g.projects.len() > 1;
                        for (project, list) in &g.projects {
                            if several {
                                ui.label(egui::RichText::new(project).small().color(text_muted()));
                            }
                            for s in list {
                                let is_active = active.as_deref() == Some(s.session_id.as_str());
                                let label = if s.running {
                                    format!("{}  (em andamento)", s.title)
                                } else {
                                    s.title.clone()
                                };
                                // Item de sessao com 40 px de altura (skill ui_design_system).
                                let resp = ui.add_sized(
                                    [ui.available_width(), 40.0],
                                    egui::SelectableLabel::new(
                                        is_active,
                                        egui::RichText::new(label).small(),
                                    ),
                                );
                                if resp.clicked() {
                                    open_session = Some(s.session_id.clone());
                                }
                            }
                        }
                    });
                }
            });
        if let Some(id) = open_session {
            // Guarda so a sessao nova, a anterior e as que rodam; o resto recarrega ao voltar.
            let previous = self.active_session_id.clone();
            let running = self.chat.running_sessions.clone();
            self.chat.entries_by_session.retain(|sid, _| {
                *sid == id || previous.as_ref() == Some(sid) || running.contains(sid)
            });
            self.active_session_id = Some(id.clone());
            self.load_session(id);
        }
    }

    /// Titulo e subtitulo da barra superior: a sessao ativa e o projeto dela;
    /// sem sessao, a marca e o projeto selecionado.
    fn top_bar_title(&self) -> (String, String) {
        let project = self
            .selected_project
            .as_deref()
            .map(project_name)
            .unwrap_or_else(|| "Nenhum projeto selecionado".to_string());
        match &self.active_session_id {
            Some(sid) => {
                let session = self.sessions.iter().find(|s| &s.session_id == sid);
                let title = session
                    .map(|s| truncate_summary(&s.title, 60))
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| "Sessão".to_string());
                let subtitle = session
                    .and_then(|s| s.workspace_root.as_deref())
                    .map(project_name)
                    .unwrap_or(project);
                (title, subtitle)
            }
            None => ("Muse".to_string(), project),
        }
    }

    fn render_center(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(bg_root())
                    // Sem margem lateral nem no topo: a barra superior ocupa a
                    // largura toda da area central e a coluna de 560 px centra
                    // o conteudo sozinha. Sobra 16 embaixo, para a linha de
                    // status nao encostar na borda da janela.
                    .inner_margin(egui::Margin { left: 0, right: 0, top: 0, bottom: 16 }),
            )
            .show(ctx, |ui| {
                // Barra superior (skill ui_design_system): 56 px, margem lateral
                // 16, titulo 20 + subtitulo 13, com a linha divisoria do proprio
                // painel. O grupo de acoes a direita traz so o indicador de
                // MCPs (status, nao clicavel): 1 do Computer Use embutido +
                // os proprios habilitados. Quando existir uma acao principal
                // na area central, ela vai ali, com 16 px entre os grupos e
                // 8 px dentro do grupo.
                let (top_title, top_subtitle) = self.top_bar_title();
                egui::TopBottomPanel::top("topbar")
                    .exact_height(56.0)
                    .frame(
                        egui::Frame::new()
                            .fill(bg_root())
                            .inner_margin(egui::Margin::symmetric(16, 0)),
                    )
                    .show_inside(ui, |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), ui.available_height()),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.vertical(|ui| {
                                    // Sem espacamento entre itens aqui: o subtitulo
                                    // fica exatamente 4 px abaixo do titulo.
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.label(egui::RichText::new(top_title).size(20.0).strong());
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(top_subtitle)
                                            .size(13.0)
                                            .color(text_muted()),
                                    );
                                });
                                // Indicador discreto de MCPs, so status.
                                let custom_enabled = self
                                    .config
                                    .mcp_servers
                                    .iter()
                                    .filter(|s| s.enabled)
                                    .count();
                                let total = 1 + custom_enabled;
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format!("MCP: {total}"))
                                                .small()
                                                .color(text_muted()),
                                        )
                                        .on_hover_text(format!(
                                            "Computer Use + {custom_enabled} servidores próprios habilitados"
                                        ));
                                    },
                                );
                            },
                        );
                    });

                // Coluna central de largura fixa, como nos apps de chat. Nao da para usar a
                // margem do Frame: ela e i8 e satura em 127 px.
                let (offset, width) = content_column(ui.available_width());
                let rect = ui.available_rect_before_wrap();
                let column = egui::Rect::from_min_size(
                    egui::pos2(rect.left() + offset, rect.top()),
                    egui::vec2(width, rect.height()),
                );
                let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(column));
                if let Some(err) = self.banner_error.clone() {
                    egui::Frame::new()
                        .fill(danger_tint())
                        .stroke(egui::Stroke::new(1.0_f32, danger_red()))
                        .inner_margin(egui::Margin::same(8))
                        .corner_radius(8.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (head, detail) = match err.split_once('\n') {
                                    Some((h, d)) => (h.to_string(), Some(d.to_string())),
                                    None => (err.clone(), None),
                                };
                                ui.vertical(|ui| {
                                    ui.set_max_width((ui.available_width() - 80.0).max(120.0));
                                    ui.colored_label(danger_red(), head);
                                    if let Some(d) = detail {
                                        ui.label(egui::RichText::new(d).small().color(text_muted()));
                                    }
                                });
                                if ui.add(secondary_button("Fechar")).clicked() {
                                    self.banner_error = None;
                                }
                            });
                        });
                    ui.add_space(8.0);
                }

                // Area de mensagens + cards
                let active_sid = self.active_session_id.clone();
                // Reserva para o rodape (divisoria + composer + linha de status):
                // sem ela a linha de status cai para fora do painel quando a
                // conversa enche a area. Numero medido a mao, nao e token da
                // escala; conferir no Windows com uma conversa longa.
                let available_h = (ui.available_height() - 168.0).max(120.0);

                // Com sessao a area ocupa a altura toda e o campo de mensagem fica embaixo; so a
                // tela de boas-vindas (sem sessao) encolhe para o campo ficar no meio.
                egui::ScrollArea::vertical()
                    .max_height(available_h)
                    .auto_shrink([true, active_sid.is_none()])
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
                                            .fill(bg_elevated())
                                            .stroke(egui::Stroke::new(1.0_f32, accent_ink()))
                                            .corner_radius(8.0)
                                            .inner_margin(egui::Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    egui::RichText::new("Você")
                                                        .small()
                                                        .strong()
                                                        .color(accent_ink()),
                                                );
                                                ui.label(text);
                                            });
                                    }
                                    ChatEntry::Assistant { text, .. } => {
                                        egui::Frame::new()
                                            .fill(bg_panel())
                                            .stroke(egui::Stroke::new(1.0_f32, border_subtle()))
                                            .corner_radius(8.0)
                                            .inner_margin(egui::Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    egui::RichText::new("Muse")
                                                        .small()
                                                        .strong()
                                                        .color(accent_emerald()),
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
                                            egui::RichText::new("Raciocínio").color(text_muted()),
                                        )
                                        // O id muda quando o item fecha: o estado reinicia (fechado)
                                        // e depois o usuario abre/fecha livremente.
                                        .id_salt(format!("thinking_{item_id}_{idx}_{open}"))
                                        .default_open(*open)
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new(text)
                                                    .monospace()
                                                    .color(text_muted()),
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
                                            .fill(bg_panel())
                                            .stroke(egui::Stroke::new(1.0_f32, border_subtle()))
                                            .corner_radius(8.0)
                                            .inner_margin(egui::Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    egui::RichText::new("Saída da ferramenta")
                                                        .small()
                                                        .color(warn_amber()),
                                                )
                                                .on_hover_text(format!("id: {item_id}"));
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
                                                    if *has_more && ui.add(ghost_button("Carregar mais")).clicked() {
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
                                        ui.colored_label(warn_amber(), text);
                                    }
                                }
                                ui.add_space(8.0);
                            }

                            // Cards de aprovacao da sessao ativa
                            self.render_approval_cards(ui, sid);

                            // Cards de userInput da sessao ativa
                            self.render_input_cards(ui, sid);
                        } else {
                            ui.add_space((available_h * 0.28).max(24.0));
                            ui.vertical_centered(|ui| {
                                // Sem espacamento entre itens aqui: os espacos
                                // sao exatamente os da escala (16, 4 e 16).
                                ui.spacing_mut().item_spacing.y = 0.0;
                                let (rect, _) = ui
                                    .allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());
                                ui.painter().rect_filled(rect, 8.0, accent_ink());
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "M",
                                    egui::FontId::proportional(28.0),
                                    bg_root(),
                                );
                                ui.add_space(16.0);
                                // Heroi virou titulo 20 + subtitulo 13 (decisao
                                // registrada): mesma hierarquia do resto do app.
                                ui.label(egui::RichText::new("Feito para pensar.").size(20.0).strong());
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new("Pensado para ajudar.")
                                        .size(13.0)
                                        .color(text_muted()),
                                );
                                ui.add_space(16.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Escolha um projeto na barra lateral, conecte e inicie uma sessão.",
                                    )
                                    .color(text_muted()),
                                );
                            });
                        }
                    });

                // Divisoria entre a area de trabalho e o rodape (composer +
                // linha de status), em vez do espaco solto de antes.
                ui.separator();

                // Composer multilinha (Enter envia, Shift+Enter quebra linha)
                let active_sid = self.active_session_id.clone();
                let has_session =
                    active_sid.is_some() && self.host.as_ref().is_some_and(|h| h.is_alive());
                let running = active_sid.as_deref().is_some_and(|s| self.chat.is_running(s));
                let stopping = active_sid
                    .as_ref()
                    .is_some_and(|sid| self.chat.stopping_sessions.contains(sid));
                let send_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                let mut chosen_model: Option<ModelChoice> = None;
                let mut remove_attachment: Option<usize> = None;
                let mut want_attach = false;

                egui::Frame::new()
                    .fill(bg_elevated())
                    .stroke(egui::Stroke::new(1.0_f32, border_control()))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        if !self.attachments.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                for (i, a) in self.attachments.iter().enumerate() {
                                    let label = format!("{}  ×", a.name);
                                    let kind = match a.kind {
                                        AttachKind::Image { .. } => "Imagem enviada junto com a mensagem.",
                                        AttachKind::Path(_) => {
                                            "Documento: o agente recebe o caminho do arquivo, não o conteúdo."
                                        }
                                    };
                                    if ui
                                        .add(secondary_button(&label))
                                        .on_hover_text(format!("{kind}\nClique para remover."))
                                        .clicked()
                                    {
                                        remove_attachment = Some(i);
                                    }
                                }
                            });
                            ui.add_space(4.0);
                        }
                        let edit = ui.add_enabled(
                            has_session,
                            egui::TextEdit::multiline(&mut self.composer_text)
                                .frame(false)
                                .desired_rows(2)
                                .desired_width(f32::INFINITY)
                                .hint_text(if has_session {
                                    "Digite sua mensagem (Enter envia, Shift+Enter quebra linha)"
                                } else {
                                    "Conecte o host e crie uma sessão para escrever"
                                }),
                        );
                        if edit.has_focus() && send_pressed {
                            self.composer_text =
                                self.composer_text.trim_end_matches('\n').to_string();
                            self.send_composer();
                        }
                        ui.add_space(8.0);
                        // Linha de altura fixa e itens centralizados: nada fica fora da linha.
                        // Respiro da escala (16, 11), gap de 8.
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), 36.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                            // Meio da linha: o seletor de modelo e posto nele por retangulo, porque o
                            // ComboBox ignora o alinhamento do layout e cola no topo.
                            let row_cy = ui.max_rect().center().y;
                            let row_space = ui.spacing_mut();
                            row_space.button_padding = egui::vec2(16.0, 11.0);
                            row_space.item_spacing = egui::vec2(8.0, 8.0);
                            row_space.icon_spacing = 8.0;
                            // Esquerda: anexar como botao de icone (clipe).
                            let attach_enabled =
                                has_session && !running && !self.picking_files;
                            let attach = ui
                                .add_enabled(
                                    attach_enabled,
                                    ghost_button("")
                                        .min_size(egui::vec2(32.0, 32.0)),
                                )
                                .on_hover_text("Anexar imagem ou documento");
                            paint_paperclip(
                                ui.painter(),
                                attach.rect.center(),
                                if attach_enabled {
                                    text_primary()
                                } else {
                                    ui.visuals().weak_text_color()
                                },
                            );
                            if attach.clicked() {
                                want_attach = true;
                            }
                            // Direita: chip do modelo e botao redondo de enviar/parar.
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if running {
                                    let stop = icon_action_button(ui, !stopping, true, danger_red())
                                        .on_hover_text("Parar (Esc)");
                                    if stopping {
                                        ui.label(
                                            egui::RichText::new("Parando…")
                                                .small()
                                                .color(text_muted()),
                                        );
                                    } else if stop.clicked() {
                                        self.trigger_interrupt();
                                    }
                                } else {
                                    let can_send = has_session
                                        && !self.composer_text.trim().is_empty();
                                    let send =
                                        icon_action_button(ui, can_send, false, accent_blue())
                                            .on_hover_text("Enviar");
                                    if can_send && send.clicked() {
                                        self.send_composer();
                                    }
                                }
                                let current = self
                                    .models
                                    .iter()
                                    .find(|m| m.active)
                                    .map(|m| m.label.clone())
                                    .unwrap_or_else(|| "Modelo".to_string());
                                // O chip abraca o rotulo: mede o texto e soma seta + respiro.
                                let label_size = ui.ctx().fonts(|fonts| {
                                    fonts
                                        .layout_no_wrap(
                                            current.clone(),
                                            egui::TextStyle::Small.resolve(ui.style()),
                                            egui::Color32::TRANSPARENT,
                                        )
                                        .size()
                                });
                                let (label_w, label_h) = (label_size.x, label_size.y);
                                // Espacamento do chip fixado aqui e dentro do ComboBox: a mesma conta
                                // dimensiona o retangulo e o botao, e o texto cai no centro da linha.
                                let chip_pad = egui::vec2(16.0, 8.0);
                                let chip_w = (label_w
                                    + ui.spacing().icon_width
                                    + ui.spacing().icon_spacing
                                    + 2.0 * chip_pad.x
                                    + 6.0)
                                    .clamp(72.0, 280.0);
                                ui.add_enabled_ui(has_session && !running && !self.models.is_empty(), |ui| {
                                    // Chip sem borda, como no app de referencia: so texto + seta. O ComboBox
                                    // se posiciona no topo da area livre; a celula com a altura dele deixa a
                                    // linha centralizar, na mesma altura do clipe e do botao de enviar.
                                    let chip_h = label_h + 2.0 * chip_pad.y;
                                    let chip_rect = egui::Rect::from_min_size(
                                        egui::pos2(
                                            ui.available_rect_before_wrap().right()
                                                - chip_w
                                                - chip_pad.x,
                                            row_cy - chip_h / 2.0,
                                        ),
                                        egui::vec2(chip_w + chip_pad.x, chip_h),
                                    );
                                    ui.allocate_new_ui(
                                        egui::UiBuilder::new().max_rect(chip_rect),
                                        |ui| {
                                        ui.spacing_mut().button_padding = chip_pad;
                                        ui.spacing_mut().interact_size.y = chip_h;
                                        {
                                            let v = ui.visuals_mut();
                                            for w in [
                                                &mut v.widgets.inactive,
                                                &mut v.widgets.hovered,
                                                &mut v.widgets.active,
                                                &mut v.widgets.open,
                                            ] {
                                                w.bg_fill = egui::Color32::TRANSPARENT;
                                                w.weak_bg_fill = egui::Color32::TRANSPARENT;
                                                w.bg_stroke = egui::Stroke::NONE;
                                            }
                                            v.widgets.hovered.bg_fill = hover_fill();
                                            v.widgets.active.bg_fill = press_fill();
                                            v.widgets.open.bg_fill = press_fill();
                                        }
                                        egui::ComboBox::from_id_salt("model_combo")
                                            .selected_text(egui::RichText::new(&current).small())
                                            .width(chip_w)
                                            .height(36.0)
                                            .show_ui(ui, |ui| {
                                                for m in &self.models {
                                                    if ui.selectable_label(m.active, &m.label).clicked()
                                                        && !m.active
                                                    {
                                                        chosen_model = Some(m.clone());
                                                    }
                                                }
                                            })
                                            .response
                                            .on_disabled_hover_text(
                                                "Disponível com uma sessão aberta, sem turno em andamento e com a lista de modelos carregada.",
                                            )
                                    });
                                });
                            });
                        });
                    });
                ui.add_space(8.0);
                // Linha de status alinhada a esquerda do rodape, na mesma borda
                // do composer, em vez de centralizada abaixo dele.
                ui.label(egui::RichText::new(&self.status_line).small().color(text_muted()));

                if let Some(i) = remove_attachment {
                    self.attachments.remove(i);
                }
                if want_attach {
                    self.pick_attachments();
                }
                if let Some(m) = chosen_model {
                    self.pick_model(m);
                }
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
                .fill(bg_elevated())
                .stroke(egui::Stroke::new(1.0_f32, warn_amber()))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("Aprovação necessária: {}", card.tool_name))
                            .strong()
                            .color(warn_amber()),
                    );
                    if !card.summary.is_empty() {
                        ui.label(egui::RichText::new(&card.summary).monospace());
                    }
                    if let Some(err) = &card.error {
                        ui.colored_label(danger_red(), err);
                    }
                    ui.horizontal_wrapped(|ui| {
                        for choice in &card.choices {
                            let label = format_approval_choice_label(choice);
                            if ui
                                .add_enabled(!card.busy, secondary_button(&label))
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
            ui.add_space(8.0);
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
                .fill(bg_elevated())
                .stroke(egui::Stroke::new(1.0_f32, accent_ink()))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("Pergunta do agente ({})", card.tool_name))
                            .strong()
                            .color(accent_ink()),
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
                        ui.colored_label(danger_red(), err);
                    }
                    if ui
                        .add_enabled(!card.busy, primary_button("Enviar resposta"))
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
            ui.add_space(8.0);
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

    /// Encerrar o host com turno em andamento perde a saida em voo: pede confirmacao.
    fn render_kill_confirmation_dialog(&mut self, ctx: &egui::Context) {
        if !self.pending_kill_dialog {
            return;
        }
        let decision = confirm_modal(
            ctx,
            "kill_confirmation",
            "Encerrar host?",
            "Há sessões em andamento. Encerrar o host interrompe os turnos em curso e descarta a saída que ainda não chegou.",
            "Encerrar host",
            danger_red(),
        );
        if let Some(confirmed) = decision {
            self.pending_kill_dialog = false;
            if confirmed {
                self.kill_host();
            }
        }
    }

    fn render_act_confirmation_dialog(&mut self, ctx: &egui::Context) {
        if !self.pending_act_dialog {
            return;
        }
        let decision = confirm_modal(
            ctx,
            "act_confirmation",
            "Confirmar modo Observar e Agir",
            "O modo 'Observar e agir' permite que o agente controle mouse e teclado na sua tela via servidor MCP.",
            "Confirmar e ativar",
            warn_amber(),
        );
        if let Some(confirmed) = decision {
            self.pending_act_dialog = false;
            if confirmed {
                self.act_confirmed_this_session = true;
                self.apply_computer_use_level(SafetyLevel::ObserveAndAct);
            }
        }
    }
}

/// Modal de confirmacao: bloqueia o resto da janela, o foco inicial fica em Cancelar.
/// `Some(true)` confirmou; `Some(false)` cancelou ou fechou (Esc, clique fora); `None` segue aberto.
fn confirm_modal(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    body: &str,
    confirm_label: &str,
    confirm_fill: egui::Color32,
) -> Option<bool> {
    let modal = egui::Modal::new(egui::Id::new(id)).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading(title);
        ui.add_space(8.0);
        ui.label(body);
        ui.add_space(12.0);
        let mut decision: Option<bool> = None;
        // Botoes alinhados a direita, com 8 px entre eles (o espacamento entre
        // itens da linha). Em right_to_left o primeiro a entrar fica mais a direita.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let confirm =
                egui::Button::new(egui::RichText::new(confirm_label).color(bg_root()).strong())
                    .fill(confirm_fill);
            if ui.add(confirm).clicked() {
                decision = Some(true);
            }
            let cancel = ui.add(secondary_button("Cancelar"));
            if ui.memory(|m| m.focused().is_none()) {
                cancel.request_focus();
            }
            if cancel.clicked() {
                decision = Some(false);
            }
        });
        decision
    });
    match modal.inner {
        Some(d) => Some(d),
        None if modal.should_close() => Some(false),
        None => None,
    }
}
impl eframe::App for MuseCoworkApp {
    /// Ao fechar, o servidor de tela nao pode ficar com permissao aberta no arquivo.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = std::fs::remove_file(&self.level_file);
        let _ = std::fs::remove_file(activity_file_path(&self.level_file));
        let _ = std::fs::remove_file(click_file_path(&self.level_file));
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_async_messages();
        if self.retries > 0
            && self
                .connected_at
                .is_some_and(|t| t.elapsed() >= STABLE_HOST)
        {
            self.retries = 0;
        }
        // Borda azul pulsando enquanto o agente usa a tela (a tarefa de fundo confere o arquivo).
        self.agent_overlay.set_visible(
            self.config.computer_use_level != SafetyLevel::Off
                && self.agent_active.load(Ordering::Relaxed),
        );
        ctx.request_repaint_after(Duration::from_millis(250));
        if self.auto_connect && !self.connecting {
            if let Some(proj) = self.selected_project.clone() {
                let ok = self.host.as_ref().is_some_and(|h| h.is_alive())
                    && self.host_workspace.as_deref() == Some(proj.as_str());
                if !ok {
                    let dropped = self.host.as_ref().is_some_and(|h| !h.is_alive());
                    if dropped {
                        // Host caiu: solta o morto e agenda a volta com espera, sem loop apertado.
                        self.host = None;
                        self.poller = None;
                        self.connected_at = None;
                        self.schedule_reconnect();
                    }
                    let retry_due = self.retry_at.is_some_and(|t| Instant::now() >= t);
                    if self.auto_connect || retry_due {
                        self.auto_connect = false;
                        self.retry_at = None;
                        self.connect_host(proj);
                    }
                }
            }
        }
        let settings_was_open = self.settings_open;

        // Atalho global Esc -> turn/interrupt
        // Com Configuracoes aberta, Esc a fecha em vez de interromper o turno.
        if !self.pending_act_dialog
            && !self.pending_kill_dialog
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            if self.settings_open {
                self.settings_open = false;
            } else {
                self.trigger_interrupt();
            }
        }

        // Atalhos de IDE. Nao disparam com Configuracoes ou dialogo de
        // confirmacao abertos, para nao agir por tras do que esta na tela.
        // `modifiers.command` e o Ctrl no Windows/Linux (Cmd no Mac).
        if !self.pending_act_dialog
            && !self.pending_kill_dialog
            && !self.settings_open
            && ctx.input(|i| i.modifiers.command)
        {
            // Ctrl+N: mesma condicao do botao "+ Nova sessão" (projeto
            // selecionado e host conectado a esse workspace).
            if ctx.input(|i| i.key_pressed(egui::Key::N)) {
                let connected = self.host.as_ref().is_some_and(|h| h.is_alive());
                if self.selected_project.is_some()
                    && self.host_workspace == self.selected_project
                    && connected
                {
                    self.start_new_session();
                }
            }
            // Ctrl+K: foca a busca de sessões (o foco é pedido em
            // `render_sidebar_body`, pelo id estável do campo).
            if ctx.input(|i| i.key_pressed(egui::Key::K)) {
                self.focus_session_search = true;
            }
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

        if self.active_session_id != self.draft_for {
            swap_draft(
                &mut self.drafts,
                self.draft_for.as_deref(),
                self.active_session_id.as_deref(),
                &mut self.composer_text,
                &mut self.attachments,
            );
            self.draft_for = self.active_session_id.clone();
        }
        self.refresh_models();
        self.render_settings(ctx);
        // Fechar Configuracoes (Esc ou X) com um campo em edicao nao dispara lost_focus:
        // grava aqui para o caminho do muse nao se perder.
        if settings_was_open && !self.settings_open {
            self.persist_config();
        }
        self.render_sidebar(ctx);
        self.render_center(ctx);
        self.render_act_confirmation_dialog(ctx);
        self.render_kill_confirmation_dialog(ctx);
    }
}

/// Botao de icone 32x32, raio 8 (skill ui_design_system): enviar (triangulo)
/// ou parar (quadrado), desenhados a mao para nao depender de glifos da fonte.
/// Os glifos tem 18 px, o tamanho de icone de botao da skill.
fn icon_action_button(
    ui: &mut egui::Ui,
    enabled: bool,
    stop: bool,
    fill: egui::Color32,
) -> egui::Response {
    let d = 32.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(d, d), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let c = rect.center();
        let bg = if enabled {
            fill
        } else {
            ui.visuals().widgets.inactive.weak_bg_fill
        };
        ui.painter().rect_filled(rect, 8.0, bg);
        let fg = if enabled {
            bg_root()
        } else {
            ui.visuals().weak_text_color()
        };
        if stop {
            // Quadrado de 16 px: o raio 2 e detalhe do glifo, nao do botao
            // (com raio 8 ele viraria um circulo e deixaria de ser um quadrado).
            ui.painter().rect_filled(
                egui::Rect::from_center_size(c, egui::vec2(16.0, 16.0)),
                2.0,
                fg,
            );
        } else {
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x, c.y - 9.0),
                    egui::pos2(c.x + 9.0, c.y + 9.0),
                    egui::pos2(c.x, c.y + 3.5),
                    egui::pos2(c.x - 9.0, c.y + 9.0),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        if enabled && resp.hovered() {
            ui.painter().rect_stroke(
                rect,
                8.0,
                egui::Stroke::new(1.0_f32, ui.visuals().widgets.hovered.bg_stroke.color),
                egui::epaint::StrokeKind::Outside,
            );
        }
    }
    resp
}

/// Clipe de papel desenhado a mao (pontos) para o botao Anexar,
/// sem depender de glifos da fonte. Tem 18 px de altura, o tamanho
/// de icone de botao da skill.
fn paint_paperclip(painter: &egui::Painter, c: egui::Pos2, color: egui::Color32) {
    let hw = 7.0_f32;
    let (top, bottom) = (c.y - 9.0, c.y + 9.0);
    let r = 7.0_f32;
    // Cada fio e uma polilinha; os pontos sao adensados para o traco ficar continuo.
    let mut wires: Vec<Vec<egui::Pos2>> = Vec::new();
    let mut outline = Vec::new();
    let corners = [
        (c.x + hw - r, top + r, 270.0_f32, 360.0_f32),
        (c.x + hw - r, bottom - r, 0.0_f32, 90.0_f32),
        (c.x - hw + r, bottom - r, 90.0_f32, 180.0_f32),
        (c.x - hw + r, top + r, 180.0_f32, 270.0_f32),
    ];
    for (cx, cy, a0, a1) in corners {
        for i in 0..=10 {
            let a = (a0 + (a1 - a0) * i as f32 / 10.0).to_radians();
            outline.push(egui::pos2(cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    wires.push(outline);
    wires.push(vec![
        egui::pos2(c.x, top + 4.6),
        egui::pos2(c.x, bottom - 3.1),
    ]);
    let mut hook = Vec::new();
    for i in 0..=8 {
        let a = (0.0_f32 + 180.0 * i as f32 / 8.0).to_radians();
        hook.push(egui::pos2(
            c.x - 3.4 + 3.4 * a.cos(),
            bottom - 3.1 + 3.4 * a.sin(),
        ));
    }
    wires.push(hook);
    for wire in wires {
        let mut prev: Option<egui::Pos2> = None;
        for &p in &wire {
            if let Some(a) = prev {
                let dist = a.distance(p);
                let n = (dist / 1.0).ceil() as usize;
                for i in 0..n {
                    let t = i as f32 / n as f32;
                    painter.circle_filled(
                        egui::pos2(a.x + (p.x - a.x) * t, a.y + (p.y - a.y) * t),
                        1.5,
                        color,
                    );
                }
            }
            prev = Some(p);
        }
        if let Some(last) = wire.last() {
            painter.circle_filled(*last, 1.5, color);
        }
    }
}

/// Nomes para o usuario; os valores do protocolo (ask/workspace/yolo) ficam por baixo.
fn approval_label(mode: &str) -> &str {
    // ask -> promptUnmatched, workspace -> onRequest, yolo -> allowAll (SPEC.md do repo de referencia).
    match mode {
        "ask" => "Perguntar quando não houver regra",
        "workspace" => "Quando o agente pedir",
        "yolo" => "Sem perguntas",
        other => other,
    }
}

/// (deslocamento, largura) da coluna de conteudo centrada dentro de `avail` pixels.
fn content_column(avail: f32) -> (f32, f32) {
    let width = avail.min(CONTENT_MAX_W);
    ((avail - width) / 2.0, width)
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(15.0).strong());
}

fn connected_for_test(app: &MuseCoworkApp) -> bool {
    app.host.as_ref().is_some_and(|h| h.is_alive())
}

fn status_dot(ui: &mut egui::Ui, on: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    let color = if on { accent_emerald() } else { text_muted() };
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// Ultimo componente do caminho, para nao mostrar a pasta inteira na barra lateral.
/// Faixa de dia de uma sessao na barra lateral, no fuso local do usuario.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DayBucket {
    Today,
    Yesterday,
    Earlier,
}

impl DayBucket {
    const ALL: [DayBucket; 3] = [DayBucket::Today, DayBucket::Yesterday, DayBucket::Earlier];

    fn label(self) -> &'static str {
        match self {
            DayBucket::Today => "Hoje",
            DayBucket::Yesterday => "Ontem",
            DayBucket::Earlier => "Anteriores",
        }
    }
}

/// `updated_at` e RFC 3339 em UTC; o dia vale no fuso de `now` (as 21h no Brasil o UTC ja e
/// o dia seguinte). Sem data (sessao recem-criada) conta como hoje.
fn day_bucket(updated_at: Option<&str>, now: chrono::DateTime<chrono::FixedOffset>) -> DayBucket {
    let Some(ts) = updated_at.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) else {
        return DayBucket::Today;
    };
    let day = ts.with_timezone(now.offset()).date_naive();
    match (now.date_naive() - day).num_days() {
        d if d <= 0 => DayBucket::Today,
        1 => DayBucket::Yesterday,
        _ => DayBucket::Earlier,
    }
}

/// Sessoes de um dia, repartidas por projeto na ordem em que aparecem.
struct DayGroup<'a> {
    bucket: DayBucket,
    projects: Vec<(String, Vec<&'a SessionInfo>)>,
}

/// Filtra por titulo, ordena da mais recente para a mais antiga e agrupa por dia e projeto.
/// So devolve os dias que tem sessoes.
fn group_sessions<'a>(
    sessions: &'a [SessionInfo],
    query: &str,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Vec<DayGroup<'a>> {
    let query = query.trim().to_lowercase();
    let mut shown: Vec<&SessionInfo> = sessions
        .iter()
        .filter(|s| query.is_empty() || s.title.to_lowercase().contains(&query))
        .collect();
    // "9" > qualquer ano: sessao sem data (recem-criada) fica no topo.
    shown.sort_by(|a, b| {
        let key = |s: &SessionInfo| s.updated_at.clone().unwrap_or_else(|| "9".to_string());
        key(b).cmp(&key(a))
    });
    DayBucket::ALL
        .into_iter()
        .filter_map(|bucket| {
            let mut projects: Vec<(String, Vec<&SessionInfo>)> = Vec::new();
            for s in shown
                .iter()
                .filter(|s| day_bucket(s.updated_at.as_deref(), now) == bucket)
            {
                let name = s
                    .workspace_root
                    .as_deref()
                    .map(project_name)
                    .unwrap_or_else(|| "Sem projeto".to_string());
                match projects.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, list)) => list.push(s),
                    None => projects.push((name, vec![s])),
                }
            }
            (!projects.is_empty()).then_some(DayGroup { bucket, projects })
        })
        .collect()
}

/// Por quanto tempo depois da ultima ferramenta o agente ainda conta como "usando a tela".
/// Tentativas seguidas de reconectar o host sozinho (espera 2 s, 4 s, 8 s, ...).
const MAX_RECONNECTS: u32 = 5;
/// Host de pe por este tempo conta como estavel: so entao o contador de falhas volta a zero.
const STABLE_HOST: Duration = Duration::from_secs(30);

/// Espera antes da tentativa `retries` (2 s, 4 s, 8 s...); `None` quando o limite acabou.
fn reconnect_delay(retries: u32) -> Option<Duration> {
    (retries < MAX_RECONNECTS).then(|| Duration::from_secs(2u64 << retries))
}

fn project_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string()
}

fn apply_theme(ctx: &egui::Context, dark: bool) {
    DARK_THEME.store(dark, Ordering::Relaxed);
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = bg_panel();
    visuals.window_fill = bg_elevated();
    visuals.window_stroke = egui::Stroke::new(1.0_f32, border_subtle());
    visuals.extreme_bg_color = bg_root();
    visuals.faint_bg_color = bg_panel();
    visuals.override_text_color = Some(text_primary());
    visuals.hyperlink_color = accent_blue();
    visuals.selection.bg_fill = press_fill();
    visuals.selection.stroke = egui::Stroke::new(2.0_f32, accent_blue());
    visuals.widgets.noninteractive.bg_fill = bg_panel();
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, border_subtle());
    visuals.widgets.inactive.bg_fill = bg_elevated();
    visuals.widgets.inactive.weak_bg_fill = bg_elevated();
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, border_control());
    visuals.widgets.hovered.bg_fill = hover_fill();
    visuals.widgets.hovered.weak_bg_fill = hover_fill();
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, accent_blue());
    visuals.widgets.active.bg_fill = press_fill();
    visuals.widgets.active.weak_bg_fill = press_fill();
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, accent_blue());
    visuals.window_corner_radius = egui::CornerRadius::same(8);
    for w in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        w.corner_radius = egui::CornerRadius::same(8);
    }
    // Janelas e menus flutuam sobre a pagina: sombra suave (mais forte no escuro) separa as camadas.
    let shadow_alpha = if dark { 110 } else { 22 };
    let shadow = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: egui::Color32::from_black_alpha(shadow_alpha),
    };
    visuals.window_shadow = shadow;
    visuals.popup_shadow = shadow;
    visuals.menu_corner_radius = egui::CornerRadius::same(8);
    ctx.set_visuals(visuals);
    // Escala propria: o padrao do egui tem texto "small" de 9 px, pequeno demais para ler.
    ctx.style_mut(|style| {
        use egui::{
            FontFamily::{Monospace, Proportional},
            FontId, TextStyle,
        };
        style.text_styles = [
            (TextStyle::Heading, FontId::new(20.0, Proportional)),
            (TextStyle::Body, FontId::new(14.0, Proportional)),
            (TextStyle::Button, FontId::new(14.0, Proportional)),
            (TextStyle::Small, FontId::new(12.0, Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, Monospace)),
        ]
        .into();
        // Respiro proprio: o padrao do egui deixa botoes apertados e janelas/menus
        // colados nas bordas. Escala do sistema de design: altura de botao 36,
        // com respiro lateral 16 e vertical 11.
        style.spacing.button_padding = egui::vec2(16.0, 11.0);
        style.spacing.interact_size.y = 36.0;
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.window_margin = egui::Margin::same(16);
        style.spacing.menu_margin = egui::Margin::same(8);
        style.spacing.indent = 16.0;
    });
}
#[cfg(test)]
mod tests {
    use crate::ui::config::safe_start_level;

    #[test]
    fn screen_mcp_servers_points_at_this_windows_level_file() {
        let v = super::screen_mcp_servers(std::path::Path::new("C:/x/level_7.txt")).unwrap();
        let args = v["muse-cowork-screen"]["args"].as_array().unwrap();
        assert_eq!(args[0], "--mcp-screen");
        assert_eq!(args[1], "--level-file");
        assert_eq!(args[2], "C:/x/level_7.txt");
        assert_eq!(v["muse-cowork-screen"]["transport"], "stdio");
    }

    #[test]
    fn reconnect_delay_grows_and_gives_up_after_the_limit() {
        use std::time::Duration;
        assert_eq!(super::reconnect_delay(0), Some(Duration::from_secs(2)));
        assert_eq!(super::reconnect_delay(1), Some(Duration::from_secs(4)));
        assert_eq!(super::reconnect_delay(4), Some(Duration::from_secs(32)));
        assert_eq!(super::reconnect_delay(super::MAX_RECONNECTS), None);
    }

    use super::*;

    #[test]
    fn parse_models_reads_catalog_and_skips_rows_without_id() {
        let res = json!({"models":[
            {"modelId":"gemini-2.0-flash","displayLabel":"Gemini 2.0 Flash","providerId":"google","isActive":true},
            {"id":"legacy"},
            {"displayLabel":"sem id"},
            {"modelId":"  "}]});
        let m = parse_models(&res);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].label, "Gemini 2.0 Flash");
        assert_eq!(m[0].provider_id.as_deref(), Some("google"));
        assert!(m[0].active);
        assert_eq!(m[1].label, "legacy");
        assert!(parse_models(&json!({})).is_empty());
    }

    #[test]
    fn load_attachment_sends_images_inline_and_other_files_by_path() {
        let dir = std::env::temp_dir().join(format!("muse-att-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("a.PNG");
        std::fs::write(&png, [1u8, 2, 3]).unwrap();
        let doc = dir.join("nota.pdf");
        std::fs::write(&doc, b"x").unwrap();
        match load_attachment(&png).unwrap().kind {
            AttachKind::Image { media_type, base64 } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(base64, "AQID");
            }
            other => panic!("esperava imagem, veio {other:?}"),
        }
        assert!(matches!(
            load_attachment(&doc).unwrap().kind,
            AttachKind::Path(_)
        ));
        let empty = dir.join("vazio.png");
        std::fs::write(&empty, []).unwrap();
        assert!(load_attachment(&empty).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn friendly_error_gives_cause_and_next_step_and_keeps_the_raw_detail() {
        let t = friendly_error("enviar a mensagem", "MSP request timed out: turn/start");
        let (head, detail) = t.split_once('\n').unwrap();
        assert!(head.starts_with("Não consegui enviar a mensagem: o host demorou demais"));
        assert!(head.contains("reconecte"));
        assert_eq!(detail, "Detalhe: MSP request timed out: turn/start");
        // Teto do host: orienta a escolher outro modo, sem mandar reconectar.
        let t = friendly_error("criar a sessão", "approval_mode_ceiling");
        let (head, detail) = t.split_once('\n').unwrap();
        assert!(head.contains("não permite esse modo"));
        assert!(head.contains("Escolha outro modo"));
        assert!(!head.contains("reconecte"));
        assert_eq!(detail, "Detalhe: approval_mode_ceiling");
    }

    #[test]
    fn failed_approval_switch_restores_the_previous_mode() {
        assert_eq!(reverted_approval_mode("yolo", "yolo", "ask"), "ask");
        // Usuario mudou de novo enquanto o host respondia: mantem a escolha nova.
        assert_eq!(
            reverted_approval_mode("workspace", "yolo", "ask"),
            "workspace"
        );
    }

    #[test]
    fn note_goes_on_the_first_line_before_the_detail() {
        assert_eq!(with_note("A\nDetalhe: x", "N."), "A N.\nDetalhe: x");
        assert_eq!(with_note("A", "N."), "A N.");
    }
    #[test]
    fn models_are_refetched_after_a_failure_only_once_the_retry_time_passes() {
        let now = Instant::now();
        // Sessao nova: busca.
        assert!(should_fetch_models(None, "s1", None, now));
        // Ja buscada: nao repete.
        assert!(!should_fetch_models(Some("s1"), "s1", None, now));
        // Falhou (models_for voltou a None): espera o prazo.
        let retry = now + Duration::from_secs(3);
        assert!(!should_fetch_models(None, "s1", Some(retry), now));
        assert!(should_fetch_models(None, "s1", Some(retry), retry));
        // Outra sessao ativa: busca mesmo assim se nao ha prazo pendente.
        assert!(should_fetch_models(Some("s1"), "s2", None, now));
    }

    #[test]
    fn drafts_follow_their_own_session() {
        let att = || Attachment {
            name: "a.png".into(),
            kind: AttachKind::Path("a.png".into()),
        };
        let mut drafts = Drafts::new();
        let (mut text, mut atts) = ("rascunho A".to_string(), vec![att()]);
        // A -> B: o rascunho de A fica guardado e o campo de B comeca vazio.
        swap_draft(&mut drafts, Some("A"), Some("B"), &mut text, &mut atts);
        assert!(text.is_empty() && atts.is_empty());
        // B -> A: volta com o texto e o anexo.
        swap_draft(&mut drafts, Some("B"), Some("A"), &mut text, &mut atts);
        assert_eq!((text.as_str(), atts.len()), ("rascunho A", 1));
        // Campo vazio nao deixa lixo no mapa.
        text.clear();
        atts.clear();
        swap_draft(&mut drafts, Some("A"), Some("B"), &mut text, &mut atts);
        assert!(drafts.is_empty());
    }
    #[test]
    fn user_bubble_keeps_every_line_and_lists_attachments() {
        assert_eq!(user_bubble_text("a\nb", &[]), "a\nb");
        assert_eq!(
            user_bubble_text("a\nb", &["x.png", "n.pdf"]),
            "a\nb\n[anexos: x.png, n.pdf]"
        );
    }

    #[test]
    fn failed_send_restores_draft_only_into_an_empty_composer() {
        let draft = || SentDraft {
            text: "oi".into(),
            attachments: vec![Attachment {
                name: "a.png".into(),
                kind: AttachKind::Path("a.png".into()),
            }],
        };
        let (mut text, mut atts) = (String::new(), Vec::new());
        assert!(restore_draft(&mut text, &mut atts, draft()));
        assert_eq!((text.as_str(), atts.len()), ("oi", 1));
        // O usuario ja escreveu outra coisa: nao sobrescreve.
        let (mut text, mut atts) = ("novo".to_string(), Vec::new());
        assert!(!restore_draft(&mut text, &mut atts, draft()));
        assert_eq!(text, "novo");
    }

    #[test]
    fn oversized_image_is_rejected_from_metadata() {
        let dir = std::env::temp_dir().join(format!("muse-big-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("grande.png");
        std::fs::write(
            &big,
            vec![0u8; crate::protocol::muse_rpc::MAX_TURN_IMAGE_BYTES + 1],
        )
        .unwrap();
        assert!(load_attachment(&big).unwrap_err().contains("5 MB"));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn content_column_is_centered_and_capped() {
        // 1020 px de painel: a coluna fica em CONTENT_MAX_W (a margem i8 antiga dava ~770).
        let (offset, width) = content_column(1020.0);
        assert_eq!(width, CONTENT_MAX_W);
        assert_eq!(offset, (1020.0 - CONTENT_MAX_W) / 2.0);
        // Painel estreito: usa tudo, sem deslocamento.
        assert_eq!(content_column(400.0), (0.0, 400.0));
    }

    #[test]
    fn every_approval_mode_has_a_friendly_label() {
        for mode in ["ask", "workspace", "yolo"] {
            assert_ne!(approval_label(mode), mode);
        }
    }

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
        let c = ApprovalChoice {
            choice_id: "allow".into(),
            label: "P".into(),
            decision: None,
            scope: None,
        };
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
        s.entries_by_session.insert(
            "s".into(),
            vec![ChatEntry::Tool {
                item_id: "i".into(),
                text: "abc".into(),
                output_ref: Some("o".into()),
                loaded_bytes: 0,
                has_more: true,
            }],
        );
        s.append_tool_chunk("s", "i", "abcdef", 6, false);
        match &s.entries_by_session["s"][0] {
            ChatEntry::Tool { text, .. } => assert_eq!(text, "abcdef"),
            _ => panic!(),
        }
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
        assert_eq!(
            safe_start_level(SafetyLevel::ObserveAndAct),
            SafetyLevel::ObserveOnly
        );
        assert_eq!(safe_start_level(SafetyLevel::Off), SafetyLevel::Off);
        assert_eq!(
            safe_start_level(SafetyLevel::ObserveOnly),
            SafetyLevel::ObserveOnly
        );
    }

    #[test]
    fn session_worktree_removal_deletes_folder_and_its_branch() {
        let repo = std::env::temp_dir().join(format!("muse-app-wt-{}", uuid::Uuid::now_v7()));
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
        assert!(git(&["branch", "--list", &worktree_branch(name)])
            .trim()
            .is_empty());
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
        assert_eq!(
            format_approval_choice_label(&with_scope),
            "Permitir [session]"
        );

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
        assert!(matches!(
            entries[0],
            ChatEntry::Thinking { open: false, .. }
        ));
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
    fn status(session: &str, running: bool, terminal: Option<&str>) -> UiEvent {
        UiEvent::Status {
            session: session.into(),
            running,
            terminal: terminal.map(Into::into),
        }
    }

    #[test]
    fn host_exit_clears_running_state_and_notes_every_session() {
        let mut state = ChatState::default();
        state.apply(status("s1", true, None));
        state.start_begin("s2");
        state.stopping_sessions.insert("s1".into());
        state.push_user_message("s1", "oi".into());
        state.push_user_message("s2", "oi".into());

        state.apply(UiEvent::HostExited {
            stderr_tail: vec!["boom".into()],
        });

        assert!(!state.any_running());
        assert!(state.stopping_sessions.is_empty());
        for id in ["s1", "s2"] {
            let last = state.entries_by_session[id].last().unwrap();
            assert!(matches!(last, ChatEntry::SystemNotice { text } if text.contains("boom")));
        }
        assert_eq!(state.last_host_exit, Some(vec!["boom".to_string()]));
    }

    #[test]
    fn stopping_flag_ends_only_on_terminal_status() {
        let mut state = ChatState::default();
        state.apply(status("s1", true, None));
        state.stopping_sessions.insert("s1".into());
        state.apply(status("s1", false, None));
        assert!(state.stopping_sessions.contains("s1"));
        state.apply(status("s1", false, Some("cancelled")));
        assert!(state.stopping_sessions.is_empty());
    }

    #[test]
    fn tool_output_ref_marks_more_and_first_chunk_replaces_the_delta() {
        let mut state = ChatState::default();
        state.apply(UiEvent::ToolOutput {
            session: "s1".into(),
            item: "t1".into(),
            delta: "abc".into(),
            output_ref: None,
        });
        state.apply(UiEvent::ItemDone {
            session: "s1".into(),
            item: "t1".into(),
            kind: "tool".into(),
            output_ref: Some("ref1".into()),
        });
        state.append_tool_chunk("s1", "t1", "abcdef", 6, false);
        match &state.entries_by_session["s1"][0] {
            ChatEntry::Tool {
                text,
                output_ref,
                loaded_bytes,
                has_more,
                ..
            } => {
                assert_eq!(text, "abcdef");
                assert_eq!(output_ref.as_deref(), Some("ref1"));
                assert_eq!(*loaded_bytes, 6);
                assert!(!has_more);
            }
            other => panic!("esperava Tool, veio {other:?}"),
        }
    }

    #[test]
    fn duplicate_input_request_is_ignored() {
        let mut state = ChatState::default();
        let req = || UiEvent::InputRequest {
            session: "s1".into(),
            input_id: "i1".into(),
            tool_name: "ask".into(),
            questions: vec![],
        };
        state.apply(req());
        state.apply(req());
        assert_eq!(state.input_prompts.len(), 1);
    }

    #[test]
    fn overlapping_sends_keep_session_running_until_all_finish() {
        let mut state = ChatState::default();
        let a = state.start_begin("s1");
        let b = state.start_begin("s1");
        state.start_done("s1", a);
        assert!(state.is_running("s1"));
        state.start_failed("s1", b);
        assert!(!state.is_running("s1"));
    }

    fn session(id: &str, title: &str, root: &str, updated: Option<&str>) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            title: title.into(),
            status: "idle".into(),
            running: false,
            approval_mode: None,
            model: None,
            workspace_root: Some(root.into()),
            updated_at: updated.map(Into::into),
        }
    }

    fn brasilia_now() -> chrono::DateTime<chrono::FixedOffset> {
        // 5 dez 2026, 23:00 em UTC-3 (= 6 dez 02:00 UTC).
        chrono::DateTime::parse_from_rfc3339("2026-12-05T23:00:00-03:00").unwrap()
    }

    #[test]
    fn day_buckets_follow_the_local_calendar_day_not_utc() {
        let now = brasilia_now();
        // 02:30 UTC de 6/12 ainda e 5/12 em Brasilia: hoje.
        assert_eq!(
            day_bucket(Some("2026-12-06T02:30:00Z"), now),
            DayBucket::Today
        );
        // 02:00 UTC de 5/12 e 23:00 de 4/12 em Brasilia: ontem.
        assert_eq!(
            day_bucket(Some("2026-12-05T02:00:00Z"), now),
            DayBucket::Yesterday
        );
        assert_eq!(
            day_bucket(Some("2026-12-01T12:00:00Z"), now),
            DayBucket::Earlier
        );
        // Sem data, ou data ilegivel: sessao recem-criada, conta como hoje.
        assert_eq!(day_bucket(None, now), DayBucket::Today);
        assert_eq!(day_bucket(Some("lixo"), now), DayBucket::Today);
    }

    #[test]
    fn sessions_group_by_day_then_project_newest_first_and_skip_empty_days() {
        // Caminhos com `/`: `Path::file_name` so separa por `\` no Windows, e
        // este teste roda no Linux tambem. O agrupamento usa o nome da pasta.
        let sessions = vec![
            session("a", "antiga", "C:/p/Alfa", Some("2026-11-20T10:00:00Z")),
            session("b", "hoje alfa", "C:/p/Alfa", Some("2026-12-05T20:00:00Z")),
            session("c", "hoje beta", "C:/p/Beta", Some("2026-12-05T21:00:00Z")),
            session(
                "d",
                "hoje alfa 2",
                "C:/p/Alfa",
                Some("2026-12-05T22:00:00Z"),
            ),
            session("e", "nova", "C:/p/Beta", None),
        ];
        let groups = group_sessions(&sessions, "", brasilia_now());
        assert_eq!(groups.len(), 2, "ontem nao tem sessoes e some");
        assert_eq!(groups[0].bucket, DayBucket::Today);
        // A sem data (e) vem primeiro; depois a mais recente.
        let today: Vec<(&str, Vec<&str>)> = groups[0]
            .projects
            .iter()
            .map(|(n, l)| {
                (
                    n.as_str(),
                    l.iter().map(|s| s.session_id.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            today,
            vec![("Beta", vec!["e", "c"]), ("Alfa", vec!["d", "b"])]
        );
        assert_eq!(groups[1].bucket, DayBucket::Earlier);
    }

    #[test]
    fn session_search_filters_by_title_ignoring_case() {
        let sessions = vec![
            session(
                "a",
                "Corrigir Login",
                "C:/p/Alfa",
                Some("2026-12-05T20:00:00Z"),
            ),
            session(
                "b",
                "outra coisa",
                "C:/p/Alfa",
                Some("2026-12-05T20:00:00Z"),
            ),
        ];
        let groups = group_sessions(&sessions, "  login ", brasilia_now());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].projects[0].1.len(), 1);
        assert!(group_sessions(&sessions, "zzz", brasilia_now()).is_empty());
    }
}
