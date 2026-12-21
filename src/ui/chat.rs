//! Estado puro e testavel do chat: reducer, anexos, rascunhos e operacoes de
//! sessao/worktree que nao desenham nada na tela.
//!
//! `app.rs` fica com a janela `eframe`, a rede assincrona e a renderizacao;
//! este modulo nao conhece `egui`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::theme::APPROVAL_SUMMARY_MAX_CHARS;
use crate::protocol::muse_rpc::{ApprovalChoice, UiEvent, UserInputQuestion};
use crate::protocol::worktree;

/// Servidor MCP de Computer Use deste app, no formato de `config.mcpServers` do host. Vale na
/// criacao e na retomada da sessao: o caminho do arquivo de nivel muda a cada janela.
pub(crate) fn screen_mcp_servers(level_file: &Path) -> Result<Value, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Não foi possível localizar o executável atual para o MCP: {e}"))?;
    let mut args = vec![
        "--mcp-screen".to_string(),
        "--level-file".to_string(),
        level_file.to_string_lossy().to_string(),
    ];
    // O host pode lancar o servidor com o ambiente limpo, sem `DISPLAY`: no Linux a captura e o
    // clique falhariam. Por isso o app repassa, por argumento, as variaveis da tela que ele tem.
    // (No Windows essas variaveis nao existem e nada e repassado; sem `cfg`, o Windows tambem compila o trecho.)
    for key in crate::mcp::screen_server::DISPLAY_ENV_VARS {
        if let Some(value) = std::env::var_os(key).and_then(|v| v.into_string().ok()) {
            args.push("--env".to_string());
            args.push(format!("{key}={value}"));
        }
    }
    Ok(json!({
        "muse-cowork-screen": {
            "transport": "stdio",
            "command": exe.to_string_lossy().to_string(),
            "args": args
        }
    }))
}

/// Branch criado junto com o worktree `name`.
pub(crate) fn worktree_branch(name: &str) -> String {
    format!("muse/{name}")
}

/// Remove o worktree `root` do projeto (e seu branch). O nome da pasta define o branch.
pub(crate) fn remove_session_worktree(project: &Path, root: &str) -> Result<(), String> {
    let path = Path::new(root);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "caminho de worktree invalido".to_string())?;
    worktree::remove(project, path, &worktree_branch(name))
}

/// Converte `session/read.history.items` em entradas de chat (melhor esforco:
/// mensagens de usuario/assistente com texto, mais ferramentas com saida).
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
        let item_id = item
            .get("itemId")
            .or_else(|| item.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let output_ref = item
            .get("outputRef")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if text.is_empty() && output_ref.is_none() {
            continue;
        }
        match kind {
            "userMessage" => out.push(ChatEntry::User { text }),
            "agentMessage" => out.push(ChatEntry::Assistant { item_id, text }),
            k if crate::protocol::muse_rpc::is_tool_kind(k) => {
                // Ferramentas antigas voltam ao chat como entradas fechadas:
                // o "Carregar mais" busca a saida pelo outputRef do item zero.
                out.push(ChatEntry::Tool {
                    item_id,
                    text,
                    loaded_bytes: 0,
                    has_more: output_ref.is_some(),
                    output_ref,
                });
            }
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
    /// `approval/decide` em voo: um `approval/updated` no meio nao pode rearmar o botao.
    pub deciding: bool,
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
    /// Parar pedido antes do `turn/started`: o `turn/interrupt` falhou por
    /// ainda nao haver turno, entao tenta de novo quando o turno comecar.
    pub pending_stop_retry: HashSet<String>,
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
                    // Nao rearma enquanto um decide nosso esta em voo.
                    if !existing.deciding {
                        existing.busy = false;
                    }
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
                        deciding: false,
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
                self.pending_stop_retry.clear();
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

    /// O turno comecou e havia um "parar" pendente de antes dele: consome o
    /// pedido para o app mandar `turn/interrupt` agora que ha `turnId`.
    pub fn consume_stop_retry(&mut self, session: &str) -> bool {
        self.pending_stop_retry.remove(session)
    }

    /// Remove a bolha otimista de um envio que falhou: ela nunca chegou ao
    /// host, entao nao pode ficar no chat como se tivesse sido enviada.
    /// Devolve `true` se removeu.
    pub fn remove_unsent_user_message(&mut self, session: &str, bubble: &str) -> bool {
        let Some(entries) = self.entries_by_session.get_mut(session) else {
            return false;
        };
        if let Some(pos) = entries
            .iter()
            .rposition(|e| matches!(e, ChatEntry::User { text } if text == bubble))
        {
            entries.remove(pos);
            true
        } else {
            false
        }
    }
}

/// Uma linha do catalogo de modelos do host (`model/list`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModelChoice {
    pub(crate) model_id: String,
    pub(crate) label: String,
    pub(crate) provider_id: Option<String>,
    pub(crate) profile_id: Option<String>,
    pub(crate) active: bool,
}

pub(crate) const MODELS_ERROR_PREFIX: &str = "Não consegui listar os modelos";

/// Le `models[]` de `model/list`; linhas sem `modelId` sao ignoradas.
pub(crate) fn parse_models(res: &Value) -> Vec<ModelChoice> {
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
pub(crate) struct Attachment {
    pub(crate) name: String,
    pub(crate) kind: AttachKind,
}

#[derive(Debug, Clone)]
pub(crate) enum AttachKind {
    // `base64` em `Arc`: o envio clona para o payload e o rascunho guarda o
    // original ate o host confirmar — sem `Arc` seriam duas copias de ~7 MB
    // por imagem retidas ao mesmo tempo.
    Image {
        media_type: String,
        base64: Arc<String>,
    },
    Path(String),
}

/// Transforma o erro cru do host em uma frase com causa e proximo passo. A primeira linha e a
/// mensagem; depois de `\n` vem o detalhe tecnico, que o aviso mostra em letra menor.
pub(crate) fn friendly_error(action: &str, raw: &str) -> String {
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
pub(crate) fn reverted_approval_mode(current: &str, attempted: &str, prev: &str) -> String {
    if current == attempted {
        prev.to_string()
    } else {
        current.to_string()
    }
}

/// Acrescenta `note` ao fim da primeira linha (a mensagem), antes do detalhe tecnico.
pub(crate) fn with_note(error: &str, note: &str) -> String {
    match error.split_once('\n') {
        Some((head, detail)) => format!("{head} {note}\n{detail}"),
        None => format!("{error} {note}"),
    }
}

/// Busca o catalogo de modelos quando a sessao ativa muda, e tenta de novo depois de uma
/// falha so quando o prazo do `retry_at` passar (evita repetir a cada quadro).
pub(crate) fn should_fetch_models(
    models_for: Option<&str>,
    active: &str,
    retry_at: Option<Instant>,
    now: Instant,
) -> bool {
    models_for != Some(active) && retry_at.is_none_or(|t| now >= t)
}

/// Rascunho do campo de mensagem por sessao: troca de sessao guarda o atual e carrega o outro.
pub(crate) type Drafts = HashMap<String, (String, Vec<Attachment>)>;

pub(crate) fn swap_draft(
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
/// volta para o campo de mensagem em vez de se perder. `bubble` e o texto exato
/// da bolha otimista no chat, para remove-la quando o envio falha.
#[derive(Debug, Clone)]
pub(crate) struct SentDraft {
    pub(crate) text: String,
    pub(crate) bubble: String,
    pub(crate) attachments: Vec<Attachment>,
}

/// Devolve o rascunho ao campo so se o usuario ainda nao escreveu outra coisa.
pub(crate) fn restore_draft(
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
pub(crate) fn user_bubble_text(original: &str, attachment_names: &[&str]) -> String {
    if attachment_names.is_empty() {
        original.to_string()
    } else {
        format!("{original}\n[anexos: {}]", attachment_names.join(", "))
    }
}

pub(crate) fn load_attachment(path: &Path) -> Result<Attachment, String> {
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
            base64: Arc::new(base64::engine::general_purpose::STANDARD.encode(bytes)),
        },
    })
}

/// Tentativas seguidas de reconectar o host sozinho (espera 2 s, 4 s, 8 s, ...).
pub(crate) const MAX_RECONNECTS: u32 = 5;
/// Host de pe por este tempo conta como estavel: so entao o contador de falhas volta a zero.
pub(crate) const STABLE_HOST: Duration = Duration::from_secs(30);

/// Espera antes da tentativa `retries` (2 s, 4 s, 8 s...); `None` quando o limite acabou.
pub(crate) fn reconnect_delay(retries: u32) -> Option<Duration> {
    (retries < MAX_RECONNECTS).then(|| Duration::from_secs(2u64 << retries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_before_turn_started_is_retried_when_turn_starts() {
        let mut s = ChatState::default();
        // Parar pedido ainda sem turno: registra a nova tentativa.
        s.pending_stop_retry.insert("s1".into());
        // Sem o flag, o turn/started nao dispara nada.
        assert!(!s.consume_stop_retry("s9"));
        // Com o flag, consome uma vez so.
        assert!(s.consume_stop_retry("s1"));
        assert!(!s.consume_stop_retry("s1"));
    }

    #[test]
    fn failed_send_removes_only_its_own_optimistic_bubble() {
        let mut s = ChatState::default();
        s.push_user_message("s1", "antes".into());
        s.push_user_message("s1", "oi".into());
        assert!(s.remove_unsent_user_message("s1", "oi"));
        let texts: Vec<&str> = s.entries_by_session["s1"]
            .iter()
            .filter_map(|e| match e {
                ChatEntry::User { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["antes"]);
        // Bolha de outro envio nao some; sessao vazia nao quebra.
        assert!(!s.remove_unsent_user_message("s1", "oi"));
        assert!(!s.remove_unsent_user_message("s9", "oi"));
    }
}
