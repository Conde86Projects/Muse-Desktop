//! Cliente MSP (Muse Session Protocol) sobre JSON-RPC 2.0 por stdin/stdout
//! para orquestrar o processo filho `muse serve`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch, Mutex};

pub const CLIENT_NAME: &str = "muse_cowork_rs";
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REQUEST_TIMEOUT_SECS: u64 = 120;
pub const STDERR_TAIL_LIMIT: usize = 20;
pub const EVENT_BUFFER_CAPACITY: usize = 2000;
pub const MAX_OUTPUT_REF_CHARS: usize = 2048;
pub const MAX_OUTPUT_OFFSET_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_OUTPUT_LENGTH_BYTES: u64 = 64 * 1024;
pub const MAX_USER_SHELL_CHARS: usize = 16_000;

/// Modo de sandbox passado ao processo `muse serve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SandboxMode {
    #[default]
    Workspace,
    Network,
    Elevated,
}

impl SandboxMode {
    pub fn serve_args(self) -> Vec<&'static str> {
        match self {
            SandboxMode::Workspace => vec!["serve", "--sandbox-network", "restricted"],
            SandboxMode::Network => vec!["serve", "--sandbox-network", "enabled"],
            SandboxMode::Elevated => {
                vec!["serve", "--disable-sandbox", "--sandbox-network", "enabled"]
            }
        }
    }
}

/// Erro JSON-RPC estruturado devolvido pelo host MSP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub kind: Option<String>,
    pub reason: Option<String>,
    pub retryable: Option<bool>,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MSP error {}: {}", self.code, self.message)?;
        if let Some(kind) = self.kind.as_deref().filter(|v| !v.is_empty()) {
            write!(f, " [{kind}]")?;
        }
        if let Some(reason) = self.reason.as_deref().filter(|v| !v.is_empty()) {
            write!(f, " ({reason})")?;
        }
        if let Some(retryable) = self.retryable {
            write!(f, " [retryable={retryable}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for RpcError {}

/// Gera um UUIDv7 para idempotencia de comandos (`commandId`).
pub fn new_command_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Codifica um frame de request JSON-RPC 2.0 em uma unica linha (sem `\n`).
pub fn encode_request(id: u64, method: &str, params: Value) -> String {
    let mut frame = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
    });
    if !params.is_null() {
        frame["params"] = params;
    }
    serde_json::to_string(&frame).unwrap_or_default()
}

/// Codifica um frame de notificacao JSON-RPC 2.0 (sem `id`).
pub fn encode_notification(method: &str, params: Value) -> String {
    let mut frame = json!({
        "jsonrpc": "2.0",
        "method": method,
    });
    if !params.is_null() {
        frame["params"] = params;
    }
    serde_json::to_string(&frame).unwrap_or_default()
}

/// Divide bytes recebidos em linhas completas, preservando resto parcial em `buf`.
pub fn split_lines(buf: &mut Vec<u8>, chunk: &[u8]) -> Vec<String> {
    buf.extend_from_slice(chunk);
    let mut lines = Vec::new();
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        let text = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)])
            .trim_end_matches('\r')
            .to_string();
        if !text.trim().is_empty() {
            lines.push(text);
        }
    }
    lines
}

/// Roteia um frame JSON-RPC recebido do host.
///
/// - Request do servidor (`method` + `id`): `approval/request` e `userInput/request`
///   viram notificacoes gemeas (`approval/requested` / `userInput/requested`) e retornam
///   o recibo imediato `{}`; outros metodos retornam erro `-32601`.
/// - Resposta (`id` sem `method`): completa o waiter pendente correspondente.
/// - Notificacao (`method` sem `id`): encaminha para `notify_tx`.
pub fn route_frame(
    frame: Value,
    pending: &mut HashMap<String, oneshot::Sender<Result<Value, RpcError>>>,
    notify_tx: &mpsc::UnboundedSender<(String, Value)>,
) -> Option<String> {
    if let (Some(method), Some(id)) = (frame.get("method").and_then(Value::as_str), frame.get("id"))
    {
        let twin = match method {
            "approval/request" => "approval/requested",
            "userInput/request" => "userInput/requested",
            _ => {
                return Some(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32601,
                            "message": format!("method not found: {method}")
                        }
                    })
                    .to_string(),
                );
            }
        };
        let params = frame.get("params").cloned().unwrap_or(Value::Null);
        let _ = notify_tx.send((twin.to_string(), params));
        return Some(json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string());
    }

    if let Some(id) = frame.get("id") {
        let key = id.to_string();
        if let Some(tx) = pending.remove(&key) {
            let out = if let Some(err) = frame.get("error") {
                Err(RpcError {
                    code: err.get("code").and_then(Value::as_i64).unwrap_or(-1),
                    message: err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                        .to_string(),
                    kind: err
                        .get("data")
                        .and_then(|d| d.get("kind"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    reason: err
                        .get("data")
                        .and_then(|d| d.get("reason"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    retryable: err
                        .get("data")
                        .and_then(|d| d.get("retryable"))
                        .and_then(Value::as_bool),
                })
            } else {
                Ok(frame.get("result").cloned().unwrap_or(Value::Null))
            };
            let _ = tx.send(out);
        }
        return None;
    }

    if let Some(method) = frame.get("method").and_then(Value::as_str) {
        let params = frame.get("params").cloned().unwrap_or(Value::Null);
        let _ = notify_tx.send((method.to_string(), params));
    }
    None
}

/// Mapeia modo de aprovacao da UI (`ask` | `workspace` | `yolo`) para o enum MSP.
pub fn host_approval_mode(mode: &str) -> Option<&'static str> {
    match mode {
        "ask" => Some("promptUnmatched"),
        "workspace" => Some("onRequest"),
        "yolo" => Some("allowAll"),
        _ => None,
    }
}

/// Valida e monta os parametros de `item/readOutput`.
pub fn read_item_output_params(
    session_id: &str,
    item_id: &str,
    output_ref: &str,
    offset_bytes: Option<u64>,
    length_bytes: Option<u64>,
) -> Result<Value, String> {
    let session_id = require_non_empty(session_id, "sessionId")?;
    let item_id = require_non_empty(item_id, "itemId")?;
    let output_ref = require_non_empty(output_ref, "outputRef")?;
    if output_ref.chars().count() > MAX_OUTPUT_REF_CHARS {
        return Err(format!(
            "outputRef exceeds {MAX_OUTPUT_REF_CHARS} characters"
        ));
    }
    let offset = offset_bytes.unwrap_or(0);
    if offset > MAX_OUTPUT_OFFSET_BYTES {
        return Err(format!("offsetBytes exceeds {MAX_OUTPUT_OFFSET_BYTES}"));
    }
    let length = length_bytes.unwrap_or(MAX_OUTPUT_LENGTH_BYTES);
    if length == 0 || length > MAX_OUTPUT_LENGTH_BYTES {
        return Err(format!(
            "lengthBytes must be between 1 and {MAX_OUTPUT_LENGTH_BYTES}"
        ));
    }
    Ok(json!({
        "sessionId": session_id,
        "itemId": item_id,
        "outputRef": output_ref,
        "offsetBytes": offset,
        "lengthBytes": length,
    }))
}

/// Escolhe o `requirementId` pinado no card quando presente; senao o atual.
pub fn decision_requirement(pinned: Option<Value>, current: &Value) -> Value {
    pinned
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| current.clone())
}

/// Indica se a resposta de `approval/decide` encerrou o approval (`true` por padrao).
pub fn approval_terminal(result: &Value) -> bool {
    result
        .get("terminal")
        .and_then(Value::as_bool)
        .or_else(|| {
            result
                .get("result")
                .and_then(|r| r.get("terminal"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(true)
}

/// Valida o resultado do request `initialize`.
pub fn validate_initialize_result(result: &Value) -> Result<HostInfo, String> {
    let server_name = result
        .get("serverInfo")
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let server_version = result
        .get("serverInfo")
        .and_then(|s| s.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let schema_version = result
        .get("schema")
        .and_then(|s| s.get("version"))
        .and_then(Value::as_u64);

    if server_name != "muse" || server_version.is_empty() || schema_version != Some(1) {
        return Err(format!(
            "incompatible Muse host (serverInfo.name={server_name:?}, serverInfo.version={server_version:?}, schema.version={schema_version:?})"
        ));
    }

    Ok(HostInfo {
        server_name: server_name.to_string(),
        server_version: server_version.to_string(),
        schema_version: 1,
    })
}

fn require_non_empty<'a>(value: &'a str, field: &str) -> Result<&'a str, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} cannot be empty"));
    }
    Ok(trimmed)
}

fn is_approval_mode_ceiling(error: &str) -> bool {
    error.contains("approval_mode_ceiling") || error.contains("approval mode ceiling")
}

/// Informacoes validadas do host apos o handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInfo {
    pub server_name: String,
    pub server_version: String,
    pub schema_version: u64,
}

/// Abstracao minima de transporte de processo filho para testes sem `muse` real.
pub trait ChildTransport: Send {
    fn write(&mut self, buf: &[u8]) -> Result<(), String>;
    fn kill(self: Box<Self>) -> Result<(), String>;
    fn close_stdin(self: Box<Self>) -> Option<u32> {
        let _ = self.kill();
        None
    }
}

/// Transporte de producao backed por tarefa tokio escritora no stdin do filho.
struct ProcessTransport {
    write_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    pid: Option<u32>,
}

impl ChildTransport for ProcessTransport {
    fn write(&mut self, buf: &[u8]) -> Result<(), String> {
        let tx = self
            .write_tx
            .as_ref()
            .ok_or_else(|| "child stdin already closed".to_string())?;
        tx.send(buf.to_vec())
            .map_err(|_| "child stdin writer task closed".to_string())
    }

    fn kill(mut self: Box<Self>) -> Result<(), String> {
        self.write_tx.take();
        if let Some(pid) = self.pid {
            kill_process_tree(pid);
        }
        Ok(())
    }

    fn close_stdin(mut self: Box<Self>) -> Option<u32> {
        self.write_tx.take();
        self.pid
    }
}

/// Mata um processo e sua arvore por PID.
pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(0x0800_0000);
        cmd
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut cmd = std::process::Command::new("kill");
        cmd.args(["-9", &pid.to_string()]);
        cmd
    };
    let _ = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub type SharedChild = Arc<Mutex<Option<Box<dyn ChildTransport>>>>;
type PendingRequests = HashMap<String, oneshot::Sender<Result<Value, RpcError>>>;

/// Cliente JSON-RPC 2.0 de baixo nivel para um processo `muse serve`.
pub struct MuseClient {
    child: SharedChild,
    next_id: AtomicU64,
    pending: Arc<Mutex<PendingRequests>>,
    notify_tx: mpsc::UnboundedSender<(String, Value)>,
    closed: watch::Sender<bool>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
}

impl MuseClient {
    pub fn new(
        child: SharedChild,
        notify_tx: mpsc::UnboundedSender<(String, Value)>,
        stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    ) -> Self {
        Self {
            child,
            next_id: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
            notify_tx,
            closed: watch::channel(false).0,
            stderr_tail,
        }
    }

    pub fn closed_receiver(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub fn stderr_tail_lines(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Ingere um frame JSON ja parseado vindo do stdout do host.
    pub async fn ingest(&self, frame: Value) {
        let reply = route_frame(frame, &mut *self.pending.lock().await, &self.notify_tx);
        if let Some(line) = reply {
            let _ = self.write_line(line).await;
        }
    }

    async fn remove_pending(&self, key: &str) {
        self.pending.lock().await.remove(key);
    }

    async fn write_line(&self, mut line: String) -> Result<(), String> {
        line.push('\n');
        let mut guard = self.child.lock().await;
        let child = guard
            .as_mut()
            .ok_or_else(|| "host process is gone (nowhere to write)".to_string())?;
        child
            .write(line.as_bytes())
            .map_err(|e| format!("host write failed: {e}"))
    }

    /// Envia uma notificacao (sem `id`, sem resposta).
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write_line(encode_notification(method, params)).await
    }

    /// Envia um request JSON-RPC e aguarda resposta (timeout de 120s).
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let key = id.to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(key.clone(), tx);
        if let Err(e) = self
            .write_line(encode_request(id, method, params))
            .await
        {
            self.remove_pending(&key).await;
            return Err(format!("host write failed for {method}: {e}"));
        }
        match tokio::time::timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(e.to_string()),
            Ok(Err(_)) => Err("host dropped the response".to_string()),
            Err(_) => {
                self.remove_pending(&key).await;
                Err(format!("MSP request timed out: {method}"))
            }
        }
    }

    /// Executa o handshake obrigatorio em 2 passos (`initialize` -> `initialized`).
    /// Em caso de falha, mata o processo filho para nao vazar processo.
    pub async fn handshake(&self) -> Result<HostInfo, String> {
        let params = json!({
            "clientInfo": {
                "name": CLIENT_NAME,
                "version": CLIENT_VERSION
            },
            "capabilities": {
                "requestedCapabilities": ["userShell", "sessionMcp"]
            }
        });
        let init_result = match self.request("initialize", params).await {
            Ok(v) => v,
            Err(e) => {
                let tail = self.stderr_tail_lines();
                self.shutdown().await;
                return Err(format_handshake_error(&e, &tail));
            }
        };

        let info = match validate_initialize_result(&init_result) {
            Ok(info) => info,
            Err(e) => {
                let tail = self.stderr_tail_lines();
                self.shutdown().await;
                return Err(format_handshake_error(&e, &tail));
            }
        };

        if let Err(e) = self.notify("initialized", Value::Null).await {
            let tail = self.stderr_tail_lines();
            self.shutdown().await;
            return Err(format_handshake_error(&e, &tail));
        }

        Ok(info)
    }

    /// Encerramento gracioso: fecha stdin (EOF), espera `grace` e mata a arvore se precisar.
    pub async fn stop(&self, grace: Duration) {
        let child = self.child.lock().await.take();
        if let Some(pid) = child.and_then(|c| c.close_stdin()) {
            let mut closed = self.closed.subscribe();
            if tokio::time::timeout(grace, closed.wait_for(|c| *c))
                .await
                .is_err()
            {
                let _ = tokio::task::spawn_blocking(move || kill_process_tree(pid)).await;
            }
        }
        self.shutdown().await;
    }

    /// Encerramento imediato (porta unica; limpa requests pendentes).
    pub async fn shutdown(&self) {
        self.closed.send_replace(true);
        let child = self.child.lock().await.take();
        if let Some(c) = child {
            let _ = c.kill();
        }
        self.pending.lock().await.clear();
    }
}

fn format_handshake_error(err: &str, stderr_tail: &[String]) -> String {
    if stderr_tail.is_empty() {
        err.to_string()
    } else {
        format!("{err}\nstderr (ultimas linhas):\n{}", stderr_tail.join("\n"))
    }
}

/// Evento normalizado para a camada de UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiEvent {
    Text {
        session: String,
        item: String,
        delta: String,
    },
    Thinking {
        session: String,
        item: String,
        delta: String,
    },
    ToolOutput {
        session: String,
        item: String,
        delta: String,
        output_ref: Option<String>,
    },
    ItemDone {
        session: String,
        item: String,
        kind: String,
        output_ref: Option<String>,
    },
    ApprovalRequest {
        session: String,
        approval_id: String,
        requirement_id: Value,
        tool_name: String,
        summary: String,
        choices: Vec<ApprovalChoice>,
        updated: bool,
    },
    ApprovalResolved {
        session: String,
        approval_id: String,
        decision: Option<String>,
    },
    InputRequest {
        session: String,
        input_id: String,
        tool_name: String,
        questions: Vec<UserInputQuestion>,
    },
    Status {
        session: String,
        running: bool,
        terminal: Option<String>,
    },
    HostExited {
        stderr_tail: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalChoice {
    pub choice_id: String,
    pub label: String,
    pub decision: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInputOption {
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInputQuestion {
    pub id: String,
    pub header: Option<String>,
    pub question: String,
    pub mode: String,
    pub min_selections: Option<u32>,
    pub max_selections: Option<u32>,
    pub options: Vec<UserInputOption>,
}

/// Registro no buffer circular de eventos drenado por cursor `since`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrainedEvent {
    pub seq: u64,
    pub session_id: String,
    pub kind: String,
    pub event: UiEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollResult {
    pub head: u64,
    pub oldest: Option<u64>,
    pub truncated: bool,
    pub events: Vec<DrainedEvent>,
}

/// Buffer circular de eventos (capacidade padrao 2000) com polling por cursor `since`.
#[derive(Debug)]
pub struct EventBuffer {
    capacity: usize,
    head: u64,
    events: VecDeque<DrainedEvent>,
}

impl Default for EventBuffer {
    fn default() -> Self {
        Self::with_capacity(EVENT_BUFFER_CAPACITY)
    }
}

impl EventBuffer {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            head: 0,
            events: VecDeque::with_capacity(capacity.min(EVENT_BUFFER_CAPACITY)),
        }
    }

    pub fn push(&mut self, session_id: impl Into<String>, kind: impl Into<String>, event: UiEvent) -> u64 {
        self.head = self.head.saturating_add(1);
        let seq = self.head;
        if self.events.len() >= self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(DrainedEvent {
            seq,
            session_id: session_id.into(),
            kind: kind.into(),
            event,
        });
        seq
    }

    /// Drena eventos com `seq > since`.
    /// Se `since == None`, devolve apenas `head` sem replay.
    pub fn poll_since(&self, since: Option<u64>) -> PollResult {
        let head = self.head;
        let oldest = self.events.front().map(|e| e.seq);
        let Some(since) = since else {
            return PollResult {
                head,
                oldest,
                truncated: false,
                events: Vec::new(),
            };
        };
        let truncated = oldest.is_some_and(|o| since.saturating_add(1) < o);
        let events = self
            .events
            .iter()
            .filter(|e| e.seq > since)
            .cloned()
            .collect();
        PollResult {
            head,
            oldest,
            truncated,
            events,
        }
    }
}

/// Poller serializado: garante que apenas um drain rode por vez e que o cursor
/// so avance quando o callback de processamento retorna `Ok(())`.
#[derive(Clone)]
pub struct SerializedPoller {
    buffer: Arc<StdMutex<EventBuffer>>,
    state: Arc<Mutex<Option<u64>>>,
}

impl SerializedPoller {
    pub fn new(buffer: Arc<StdMutex<EventBuffer>>) -> Self {
        Self {
            buffer,
            state: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_cursor(buffer: Arc<StdMutex<EventBuffer>>, initial_cursor: u64) -> Self {
        Self {
            buffer,
            state: Arc::new(Mutex::new(Some(initial_cursor))),
        }
    }

    pub async fn drain_with<F>(&self, apply: F) -> Result<PollResult, String>
    where
        F: FnOnce(&PollResult) -> Result<(), String>,
    {
        let mut cursor = self.state.lock().await;
        let poll = {
            let guard = self
                .buffer
                .lock()
                .map_err(|e| format!("event buffer lock: {e}"))?;
            guard.poll_since(*cursor)
        };
        apply(&poll)?;
        *cursor = Some(poll.head);
        Ok(poll)
    }

    pub async fn cursor(&self) -> Option<u64> {
        *self.state.lock().await
    }
}

/// Approval pendente para protecao anti-replay.
#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub session_id: String,
    pub approval_id: String,
    pub requirement_id: Value,
    pub tool_name: String,
}

/// Metadados de sessao retornados por `session/start` ou `session/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub title: String,
    pub status: String,
    pub running: bool,
    pub approval_mode: Option<String>,
    pub model: Option<String>,
    pub workspace_root: Option<String>,
}

/// Host MSP completo com gerenciamento de sessoes, anti-replay e pump de eventos.
pub struct MuseHost {
    client: Arc<MuseClient>,
    pub info: HostInfo,
    pub events: Arc<StdMutex<EventBuffer>>,
    approvals: Arc<StdMutex<HashMap<(String, String), PendingApproval>>>,
    known_sessions: Arc<StdMutex<HashSet<String>>>,
}

impl MuseHost {
    /// Spawna `muse serve [flags]` no `workspace`, faz handshake em 2 passos e inicia o pump.
    pub async fn spawn(
        binary: &str,
        workspace: &Path,
        sandbox: SandboxMode,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(binary);
        cmd.args(sandbox.serve_args())
            .current_dir(workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(false);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("falha ao iniciar '{binary}': {e}"))?;
        let pid = child.id();
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "nao foi possivel abrir stdin do processo muse".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "nao foi possivel abrir stdout do processo muse".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "nao foi possivel abrir stderr do processo muse".to_string())?;

        let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            while let Some(bytes) = write_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
            drop(stdin);
        });

        let stderr_tail = Arc::new(StdMutex::new(VecDeque::with_capacity(STDERR_TAIL_LIMIT)));
        let stderr_tail_reader = stderr_tail.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if let Ok(mut q) = stderr_tail_reader.lock() {
                    if q.len() >= STDERR_TAIL_LIMIT {
                        q.pop_front();
                    }
                    q.push_back(line);
                }
            }
        });

        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let transport: Box<dyn ChildTransport> = Box::new(ProcessTransport {
            write_tx: Some(write_tx),
            pid,
        });
        let client = Arc::new(MuseClient::new(
            Arc::new(Mutex::new(Some(transport))),
            notify_tx,
            stderr_tail,
        ));

        let events = Arc::new(StdMutex::new(EventBuffer::default()));
        let approvals = Arc::new(StdMutex::new(HashMap::new()));
        let item_kinds = Arc::new(StdMutex::new(HashMap::new()));
        let known_sessions = Arc::new(StdMutex::new(HashSet::new()));

        // Tarefa leitora de stdout
        let client_reader = client.clone();
        let events_eof = events.clone();
        let sessions_eof = known_sessions.clone();
        tokio::spawn(async move {
            let mut stdout = stdout;
            let mut raw_buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for line in split_lines(&mut raw_buf, &chunk[..n]) {
                            if let Ok(frame) = serde_json::from_str::<Value>(&line) {
                                client_reader.ingest(frame).await;
                            }
                        }
                    }
                }
            }
            let _ = child.wait().await;
            let tail = client_reader.stderr_tail_lines();
            client_reader.shutdown().await;
            record_host_exit(&events_eof, &sessions_eof, tail);
        });

        spawn_notification_pump(
            notify_rx,
            events.clone(),
            approvals.clone(),
            item_kinds.clone(),
            known_sessions.clone(),
        );

        let info = client.handshake().await?;
        Ok(Self {
            client,
            info,
            events,
            approvals,
            known_sessions,
        })
    }

    /// Construtor para testes com `MuseClient` falso (sem processo real).
    pub async fn from_client_for_test(
        client: Arc<MuseClient>,
        notify_rx: mpsc::UnboundedReceiver<(String, Value)>,
    ) -> Result<Self, String> {
        let events = Arc::new(StdMutex::new(EventBuffer::default()));
        let approvals = Arc::new(StdMutex::new(HashMap::new()));
        let item_kinds = Arc::new(StdMutex::new(HashMap::new()));
        let known_sessions = Arc::new(StdMutex::new(HashSet::new()));

        spawn_notification_pump(
            notify_rx,
            events.clone(),
            approvals.clone(),
            item_kinds,
            known_sessions.clone(),
        );

        let info = client.handshake().await?;
        Ok(Self {
            client,
            info,
            events,
            approvals,
            known_sessions,
        })
    }

    pub fn client(&self) -> &Arc<MuseClient> {
        &self.client
    }

    pub fn is_alive(&self) -> bool {
        !self.client.is_closed()
    }

    pub fn poll_since(&self, since: Option<u64>) -> Result<PollResult, String> {
        let guard = self
            .events
            .lock()
            .map_err(|e| format!("event buffer lock: {e}"))?;
        Ok(guard.poll_since(since))
    }

    pub async fn stop(&self, grace: Duration) {
        self.client.stop(grace).await;
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client.request(method, params).await
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.client.notify(method, params).await
    }

    /// Inicia uma nova sessao. Se o host recusar com `approval_mode_ceiling`,
    /// repete automaticamente sem `approvalMode`.
    pub async fn start_session(
        &self,
        workspace_root: &str,
        ui_approval_mode: Option<&str>,
        mcp_servers: Option<Value>,
    ) -> Result<SessionInfo, String> {
        let workspace_root = require_non_empty(workspace_root, "workspaceRoot")?;
        let host_mode = ui_approval_mode.and_then(host_approval_mode);
        let config = mcp_servers.map(|servers| json!({ "mcpServers": servers }));

        let mut params = json!({
            "commandId": new_command_id(),
            "workspaceRoot": workspace_root,
        });
        if let Some(mode) = host_mode {
            params["approvalMode"] = json!(mode);
        }
        if let Some(cfg) = &config {
            params["config"] = cfg.clone();
        }

        let res = match self.client.request("session/start", params).await {
            Ok(v) => v,
            Err(err) if host_mode.is_some() && is_approval_mode_ceiling(&err) => {
                let mut retry = json!({
                    "commandId": new_command_id(),
                    "workspaceRoot": workspace_root,
                });
                if let Some(cfg) = &config {
                    retry["config"] = cfg.clone();
                }
                self.client.request("session/start", retry).await?
            }
            Err(err) => return Err(err),
        };

        let session = parse_session_info(res.get("session").unwrap_or(&res));
        if !session.session_id.is_empty() {
            if let Ok(mut set) = self.known_sessions.lock() {
                set.insert(session.session_id.clone());
            }
        }
        Ok(session)
    }

    pub async fn list_sessions(&self, cursor: Option<&str>) -> Result<(Vec<SessionInfo>, Option<String>), String> {
        let mut params = json!({"limit": 200});
        if let Some(c) = cursor.filter(|c| !c.trim().is_empty()) {
            params["cursor"] = json!(c);
        }
        let res = self.client.request("session/list", params).await?;
        let items = res
            .get("sessions")
            .or_else(|| res.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let sessions: Vec<SessionInfo> = items.iter().map(parse_session_info).collect();
        if let Ok(mut set) = self.known_sessions.lock() {
            for s in &sessions {
                if !s.session_id.is_empty() {
                    set.insert(s.session_id.clone());
                }
            }
        }
        let next_cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok((sessions, next_cursor))
    }

    pub async fn read_session(&self, session_id: &str, exclude_items: bool) -> Result<Value, String> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        self.client
            .request(
                "session/read",
                json!({
                    "sessionId": session_id,
                    "excludeItems": exclude_items,
                }),
            )
            .await
    }

    pub async fn resume_session(&self, session_id: &str) -> Result<SessionInfo, String> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let res = self
            .client
            .request(
                "session/resume",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": session_id,
                }),
            )
            .await?;
        let session = parse_session_info(res.get("session").unwrap_or(&res));
        if let Ok(mut set) = self.known_sessions.lock() {
            set.insert(session.session_id.clone());
        }
        Ok(session)
    }

    pub async fn set_approval_mode(
        &self,
        session_id: &str,
        ui_mode: &str,
    ) -> Result<Value, String> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let mode = host_approval_mode(ui_mode)
            .ok_or_else(|| format!("modo de aprovacao invalido: {ui_mode}"))?;
        self.client
            .request(
                "session/setApprovalMode",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": session_id,
                    "approvalMode": mode,
                }),
            )
            .await
    }

    pub async fn send_input(
        &self,
        session_id: &str,
        text: &str,
        moved_workspace_root: Option<&str>,
    ) -> Result<Value, String> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let text = require_non_empty(text, "text")?;
        let mut params = json!({
            "commandId": new_command_id(),
            "sessionId": session_id,
            "input": [{"type": "text", "text": text}],
        });
        if let Some(root) = moved_workspace_root.filter(|r| !r.trim().is_empty()) {
            params["workspaceRoots"] = json!([root]);
        }
        self.client.request("turn/start", params).await
    }

    pub async fn interrupt(
        &self,
        session_id: &str,
        turn_id: Option<&str>,
    ) -> Result<Value, String> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let mut params = json!({
            "commandId": new_command_id(),
            "sessionId": session_id,
            "retract": false,
        });
        if let Some(tid) = turn_id.filter(|t| !t.trim().is_empty()) {
            params["turnId"] = json!(tid);
        }
        self.client.request("turn/interrupt", params).await
    }

    /// Decide um approval pendente com protecao anti-replay e retry unico em `[retryable=true]`.
    pub async fn approve(
        &self,
        session_id: &str,
        approval_id: &str,
        choice_id: &str,
        pinned_requirement_id: Option<Value>,
    ) -> Result<bool, String> {
        let requirement_id = {
            let guard = self
                .approvals
                .lock()
                .map_err(|e| format!("approvals lock: {e}"))?;
            let pending = guard
                .get(&(session_id.to_string(), approval_id.to_string()))
                .ok_or_else(|| format!("approval desconhecido ou de outra sessao: {approval_id}"))?;
            if pending.session_id != session_id {
                return Err(format!(
                    "approval {approval_id} pertence a outra sessao"
                ));
            }
            decision_requirement(pinned_requirement_id, &pending.requirement_id)
        };

        let payload = json!({
            "commandId": new_command_id(),
            "sessionId": session_id,
            "approvalId": approval_id,
            "choiceId": choice_id,
            "requirementId": requirement_id,
        });

        let res = match self.client.request("approval/decide", payload.clone()).await {
            Err(error) if error.ends_with("[retryable=true]") => {
                match self.client.request("approval/decide", payload).await {
                    Err(again) if again.starts_with("MSP error -32051") => {
                        Ok(json!({ "terminal": true }))
                    }
                    other => other,
                }
            }
            other => other,
        }?;

        let terminal = approval_terminal(&res);
        if terminal {
            if let Ok(mut guard) = self.approvals.lock() {
                guard.remove(&(session_id.to_string(), approval_id.to_string()));
            }
        }
        Ok(terminal)
    }

    pub async fn answer_input(
        &self,
        session_id: &str,
        input_id: &str,
        answers: Value,
    ) -> Result<Value, String> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let input_id = require_non_empty(input_id, "inputId")?;
        self.client
            .request(
                "userInput/answer",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": session_id,
                    "inputId": input_id,
                    "answers": answers,
                }),
            )
            .await
    }

    pub async fn read_item_output(
        &self,
        session_id: &str,
        item_id: &str,
        output_ref: &str,
        offset_bytes: Option<u64>,
        length_bytes: Option<u64>,
    ) -> Result<Value, String> {
        let params = read_item_output_params(
            session_id,
            item_id,
            output_ref,
            offset_bytes,
            length_bytes,
        )?;
        self.client.request("item/readOutput", params).await
    }

    pub async fn user_shell(&self, session_id: &str, command_text: &str) -> Result<Value, String> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let command_text = require_non_empty(command_text, "commandText")?;
        if command_text.chars().count() > MAX_USER_SHELL_CHARS {
            return Err(format!(
                "commandText exceeds {MAX_USER_SHELL_CHARS} characters"
            ));
        }
        self.client
            .request(
                "session/userShell",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": session_id,
                    "commandText": command_text,
                }),
            )
            .await
    }

    // Metodos finos opcionais do protocolo MSP
    pub async fn fork_session(
        &self,
        session_id: &str,
        last_turn_id: Option<&str>,
    ) -> Result<Value, String> {
        let mut params = json!({
            "commandId": new_command_id(),
            "sessionId": require_non_empty(session_id, "sessionId")?,
            "excludeItems": true,
        });
        if let Some(tid) = last_turn_id.filter(|t| !t.trim().is_empty()) {
            params["cutPoint"] = json!({"lastTurnId": tid});
        }
        self.client.request("session/fork", params).await
    }

    pub async fn set_model(&self, session_id: &str, model: &str) -> Result<Value, String> {
        self.client
            .request(
                "session/setModel",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": require_non_empty(session_id, "sessionId")?,
                    "model": require_non_empty(model, "model")?,
                }),
            )
            .await
    }

    pub async fn set_reasoning_effort(
        &self,
        session_id: &str,
        effort: &str,
    ) -> Result<Value, String> {
        self.client
            .request(
                "session/setReasoningEffort",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": require_non_empty(session_id, "sessionId")?,
                    "reasoningEffort": require_non_empty(effort, "reasoningEffort")?,
                }),
            )
            .await
    }

    pub async fn rename_session(&self, session_id: &str, title: &str) -> Result<Value, String> {
        self.client
            .request(
                "session/rename",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": require_non_empty(session_id, "sessionId")?,
                    "title": require_non_empty(title, "title")?,
                }),
            )
            .await
    }

    pub async fn compact_session(&self, session_id: &str) -> Result<Value, String> {
        self.client
            .request(
                "session/compact",
                json!({
                    "commandId": new_command_id(),
                    "sessionId": require_non_empty(session_id, "sessionId")?,
                }),
            )
            .await
    }

    pub async fn list_models(&self) -> Result<Value, String> {
        self.client.request("model/list", Value::Null).await
    }

    pub async fn list_skills(&self) -> Result<Value, String> {
        self.client.request("skill/list", Value::Null).await
    }

    pub async fn list_pending_approvals(&self, session_id: Option<&str>) -> Result<Value, String> {
        let params = match session_id.filter(|s| !s.trim().is_empty()) {
            Some(sid) => json!({"sessionId": sid}),
            None => Value::Null,
        };
        self.client.request("approval/listPending", params).await
    }

    pub async fn view_page(&self, session_id: &str, cursor: Option<&str>) -> Result<Value, String> {
        let mut params = json!({
            "sessionId": require_non_empty(session_id, "sessionId")?,
            "limit": 200,
        });
        if let Some(c) = cursor.filter(|c| !c.trim().is_empty()) {
            params["cursor"] = json!(c);
        }
        self.client.request("view/page", params).await
    }

    /// Registra manualmente um approval pendente (util em testes).
    #[cfg(test)]
    pub fn insert_pending_approval_for_test(&self, pending: PendingApproval) {
        if let Ok(mut guard) = self.approvals.lock() {
            guard.insert(
                (pending.session_id.clone(), pending.approval_id.clone()),
                pending,
            );
        }
    }
}

fn parse_session_info(v: &Value) -> SessionInfo {
    let session_id = v
        .get("sessionId")
        .or_else(|| v.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let status = v
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("idle")
        .to_string();
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if session_id.chars().count() > 8 {
                format!("Sessao {}", session_id.chars().take(8).collect::<String>())
            } else if !session_id.is_empty() {
                format!("Sessao {session_id}")
            } else {
                "Nova sessao".to_string()
            }
        });
    SessionInfo {
        session_id,
        title,
        running: status == "running",
        status,
        approval_mode: v
            .get("approvalMode")
            .and_then(Value::as_str)
            .map(str::to_string),
        model: v.get("model").and_then(Value::as_str).map(str::to_string),
        workspace_root: v
            .get("workspaceRoot")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

fn record_host_exit(
    events: &Arc<StdMutex<EventBuffer>>,
    known_sessions: &Arc<StdMutex<HashSet<String>>>,
    stderr_tail: Vec<String>,
) {
    let sessions: Vec<String> = known_sessions
        .lock()
        .map(|s| s.iter().cloned().collect())
        .unwrap_or_default();
    if let Ok(mut buf) = events.lock() {
        for sid in sessions {
            buf.push(
                sid.clone(),
                "status",
                UiEvent::Status {
                    session: sid,
                    running: false,
                    terminal: Some("host_exited".to_string()),
                },
            );
        }
        buf.push("", "host/exited", UiEvent::HostExited { stderr_tail });
    }
}

fn spawn_notification_pump(
    mut notify_rx: mpsc::UnboundedReceiver<(String, Value)>,
    events: Arc<StdMutex<EventBuffer>>,
    approvals: Arc<StdMutex<HashMap<(String, String), PendingApproval>>>,
    item_kinds: Arc<StdMutex<HashMap<(String, String), String>>>,
    known_sessions: Arc<StdMutex<HashSet<String>>>,
) {
    tokio::spawn(async move {
        while let Some((method, params)) = notify_rx.recv().await {
            handle_notification(
                &method,
                &params,
                &events,
                &approvals,
                &item_kinds,
                &known_sessions,
            );
        }
    });
}

fn handle_notification(
    method: &str,
    params: &Value,
    events: &Arc<StdMutex<EventBuffer>>,
    approvals: &Arc<StdMutex<HashMap<(String, String), PendingApproval>>>,
    item_kinds: &Arc<StdMutex<HashMap<(String, String), String>>>,
    known_sessions: &Arc<StdMutex<HashSet<String>>>,
) {
    let session = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !session.is_empty() {
        if let Ok(mut set) = known_sessions.lock() {
            set.insert(session.clone());
        }
    }

    match method {
        "turn/started" => {
            push_event(
                events,
                &session,
                method,
                UiEvent::Status {
                    session: session.clone(),
                    running: true,
                    terminal: None,
                },
            );
        }
        "turn/completed" | "turn/stopped" | "turn/retracted" | "turn/unqueued" => {
            let terminal = params
                .get("terminal")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| match method {
                    "turn/completed" => "completed".to_string(),
                    "turn/stopped" => "stopped".to_string(),
                    "turn/retracted" => "retracted".to_string(),
                    _ => "unqueued".to_string(),
                });
            push_event(
                events,
                &session,
                method,
                UiEvent::Status {
                    session: session.clone(),
                    running: false,
                    terminal: Some(terminal),
                },
            );
        }
        "turn/retryScheduled" => {
            push_event(
                events,
                &session,
                method,
                UiEvent::Status {
                    session: session.clone(),
                    running: true,
                    terminal: Some("retryScheduled".to_string()),
                },
            );
        }
        "item/started" => {
            let item_id = extract_item_id(params);
            let kind = params
                .get("item")
                .and_then(|i| i.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("agentMessage")
                .to_string();
            let output_ref = extract_output_ref(params.get("item").unwrap_or(params));
            if !item_id.is_empty() {
                if let Ok(mut map) = item_kinds.lock() {
                    map.insert((session.clone(), item_id.clone()), kind.clone());
                }
            }
            if is_tool_kind(&kind) {
                if let Some(oref) = output_ref {
                    push_event(
                        events,
                        &session,
                        method,
                        UiEvent::ToolOutput {
                            session: session.clone(),
                            item: item_id,
                            delta: String::new(),
                            output_ref: Some(oref),
                        },
                    );
                }
            }
        }
        "item/delta" => {
            let item_id = extract_item_id(params);
            let delta = params
                .get("delta")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let kind = item_kinds
                .lock()
                .ok()
                .and_then(|m| m.get(&(session.clone(), item_id.clone())).cloned())
                .unwrap_or_else(|| "agentMessage".to_string());
            let ui_event = if is_thinking_kind(&kind) {
                UiEvent::Thinking {
                    session: session.clone(),
                    item: item_id,
                    delta,
                }
            } else if is_tool_kind(&kind) {
                UiEvent::ToolOutput {
                    session: session.clone(),
                    item: item_id,
                    delta,
                    output_ref: extract_output_ref(params),
                }
            } else {
                UiEvent::Text {
                    session: session.clone(),
                    item: item_id,
                    delta,
                }
            };
            push_event(events, &session, method, ui_event);
        }
        "item/updated" | "item/completed" => {
            let item_id = extract_item_id(params);
            let kind = params
                .get("item")
                .and_then(|i| i.get("kind"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    item_kinds
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&(session.clone(), item_id.clone())).cloned())
                })
                .unwrap_or_else(|| "agentMessage".to_string());
            let output_ref = extract_output_ref(params.get("item").unwrap_or(params));
            if method == "item/completed" {
                push_event(
                    events,
                    &session,
                    method,
                    UiEvent::ItemDone {
                        session: session.clone(),
                        item: item_id,
                        kind,
                        output_ref,
                    },
                );
            } else if let Some(oref) = output_ref {
                if is_tool_kind(&kind) {
                    push_event(
                        events,
                        &session,
                        method,
                        UiEvent::ToolOutput {
                            session: session.clone(),
                            item: item_id,
                            delta: String::new(),
                            output_ref: Some(oref),
                        },
                    );
                }
            }
        }
        "approval/requested" | "approval/updated" => {
            let approval_id = params
                .get("approvalId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let requirement_id = params
                .get("currentRequirementId")
                .cloned()
                .unwrap_or(Value::Null);
            let incoming_tool = params
                .get("toolName")
                .or_else(|| params.get("subject").and_then(|s| s.get("toolName")))
                .and_then(Value::as_str)
                .map(str::to_string);

            let prev_tool = approvals
                .lock()
                .ok()
                .and_then(|m| m.get(&(session.clone(), approval_id.clone())).map(|p| p.tool_name.clone()));
            let tool_name = incoming_tool
                .or(prev_tool)
                .unwrap_or_else(|| "tool".to_string());

            if !approval_id.is_empty() {
                if let Ok(mut map) = approvals.lock() {
                    map.insert(
                        (session.clone(), approval_id.clone()),
                        PendingApproval {
                            session_id: session.clone(),
                            approval_id: approval_id.clone(),
                            requirement_id: requirement_id.clone(),
                            tool_name: tool_name.clone(),
                        },
                    );
                }
            }

            let choices = params
                .get("availableChoices")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let choice_id = c.get("choiceId").and_then(Value::as_str)?.to_string();
                            let label = c
                                .get("label")
                                .and_then(Value::as_str)
                                .unwrap_or(&choice_id)
                                .to_string();
                            Some(ApprovalChoice {
                                choice_id,
                                label,
                                decision: c.get("decision").and_then(Value::as_str).map(str::to_string),
                                scope: c.get("scope").and_then(Value::as_str).map(str::to_string),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            let summary = extract_approval_summary(params);
            push_event(
                events,
                &session,
                method,
                UiEvent::ApprovalRequest {
                    session: session.clone(),
                    approval_id,
                    requirement_id,
                    tool_name,
                    summary,
                    choices,
                    updated: method == "approval/updated",
                },
            );
        }
        "approval/resolved" => {
            let approval_id = params
                .get("approvalId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Ok(mut map) = approvals.lock() {
                map.remove(&(session.clone(), approval_id.clone()));
            }
            let decision = params
                .get("decision")
                .or_else(|| params.get("resolution").and_then(|r| r.get("decision")))
                .and_then(Value::as_str)
                .map(str::to_string);
            push_event(
                events,
                &session,
                method,
                UiEvent::ApprovalResolved {
                    session: session.clone(),
                    approval_id,
                    decision,
                },
            );
        }
        "userInput/requested" => {
            let input_id = params
                .get("inputId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let tool_name = params
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("userInput")
                .to_string();
            let questions = params
                .get("questions")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|q| {
                            let id = q.get("id").and_then(Value::as_str)?.to_string();
                            let question = q
                                .get("question")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let mode = q
                                .get("mode")
                                .and_then(Value::as_str)
                                .unwrap_or("single")
                                .to_string();
                            let options = q
                                .get("options")
                                .and_then(Value::as_array)
                                .map(|opts| {
                                    opts.iter()
                                        .filter_map(|o| {
                                            Some(UserInputOption {
                                                label: o.get("label").and_then(Value::as_str)?.to_string(),
                                                description: o
                                                    .get("description")
                                                    .and_then(Value::as_str)
                                                    .map(str::to_string),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            Some(UserInputQuestion {
                                id,
                                header: q.get("header").and_then(Value::as_str).map(str::to_string),
                                question,
                                mode,
                                min_selections: q
                                    .get("minSelections")
                                    .and_then(Value::as_u64)
                                    .map(|v| v as u32),
                                max_selections: q
                                    .get("maxSelections")
                                    .and_then(Value::as_u64)
                                    .map(|v| v as u32),
                                options,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            push_event(
                events,
                &session,
                method,
                UiEvent::InputRequest {
                    session: session.clone(),
                    input_id,
                    tool_name,
                    questions,
                },
            );
        }
        // Notificacoes informativas aceitas sem erro
        "session/approvalModeChanged"
        | "session/branchChanged"
        | "session/contextUsage"
        | "session/tokenUsage"
        | "session/todoListChanged"
        | "session/goalChanged"
        | "skill/changed"
        | "muse/refused" => {}
        _ => {}
    }
}

fn push_event(events: &Arc<StdMutex<EventBuffer>>, session: &str, kind: &str, event: UiEvent) {
    if let Ok(mut buf) = events.lock() {
        buf.push(session, kind, event);
    }
}

fn extract_item_id(params: &Value) -> String {
    params
        .get("itemId")
        .or_else(|| params.get("item").and_then(|i| i.get("itemId")))
        .or_else(|| params.get("item").and_then(|i| i.get("id")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn extract_output_ref(v: &Value) -> Option<String> {
    let raw = v.get("outputRef").or_else(|| v.get("output_ref"))?;
    let val = raw
        .as_str()
        .or_else(|| raw.get("uri").and_then(Value::as_str))
        .or_else(|| raw.get("id").and_then(Value::as_str))?;
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_OUTPUT_REF_CHARS {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn is_thinking_kind(kind: &str) -> bool {
    let lower = kind.to_ascii_lowercase();
    lower.contains("thinking") || lower.contains("reasoning") || lower.contains("analysis")
}

fn is_tool_kind(kind: &str) -> bool {
    let lower = kind.to_ascii_lowercase();
    lower.contains("tool") || lower.contains("shell") || lower.contains("command")
}

fn extract_approval_summary(params: &Value) -> String {
    let subject = params.get("subject");
    let raw = subject
        .and_then(|s| s.get("command").or_else(|| s.get("summary")).or_else(|| s.get("description")))
        .and_then(Value::as_str)
        .or_else(|| params.get("summary").and_then(Value::as_str))
        .or_else(|| params.get("description").and_then(Value::as_str));

    if let Some(text) = raw {
        return text.trim().to_string();
    }
    if let Some(sub) = subject {
        return sub.to_string();
    }
    String::new()
}

/// Gerenciamento de isolamento por `git worktree` via CLI `git`.
pub mod worktree {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct WorktreeInfo {
        pub path: PathBuf,
        pub branch: Option<String>,
        pub head: Option<String>,
        pub clean: bool,
    }

    fn git_command(workspace: &Path) -> std::process::Command {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd
    }

    pub fn validate_ref_name(value: &str, label: &str) -> Result<(), String> {
        let v = value.trim();
        if v.is_empty() {
            return Err(format!("{label} nao pode ser vazio"));
        }
        if v.starts_with('-') {
            return Err(format!("{label} nao pode comecar com '-'"));
        }
        if v.chars().any(char::is_whitespace) || v.contains("..") {
            return Err(format!("{label} contem caracteres invalidos (espaco ou '..')"));
        }
        Ok(())
    }

    pub fn validate_worktree_path(workspace: &Path, name: &str) -> Result<PathBuf, String> {
        validate_ref_name(name, "nome do worktree")?;
        if name.contains('/') || name.contains('\\') {
            return Err("nome do worktree nao pode conter separadores de pasta".to_string());
        }
        let base = workspace.join(".muse").join("worktrees");
        let target = base.join(name);
        if !target.starts_with(&base) {
            return Err("caminho do worktree fora de .muse/worktrees/".to_string());
        }
        Ok(target)
    }

    /// Cria um worktree em `<workspace>/.muse/worktrees/<name>`.
    pub fn create(
        workspace: &Path,
        name: &str,
        branch: &str,
        base_ref: &str,
    ) -> Result<PathBuf, String> {
        validate_ref_name(branch, "branch")?;
        validate_ref_name(base_ref, "baseRef")?;
        let target = validate_worktree_path(workspace, name)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("falha ao criar diretorio .muse/worktrees: {e}"))?;
        }

        let target_str = target.to_string_lossy().to_string();
        let out = git_command(workspace)
            .args(["worktree", "add", "-b", branch, &target_str, base_ref])
            .output()
            .map_err(|e| format!("falha ao executar git worktree add: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("git worktree add falhou: {stderr}"));
        }
        Ok(target)
    }

    /// Remove um worktree sob `<workspace>/.muse/worktrees/` somente se estiver limpo.
    pub fn remove(workspace: &Path, path: &Path) -> Result<(), String> {
        let base = workspace.join(".muse").join("worktrees");
        let canon_base = base.canonicalize().unwrap_or(base);
        let canon_target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if !canon_target.starts_with(&canon_base) {
            return Err("recusado remover worktree fora de .muse/worktrees/".to_string());
        }

        let status = git_command(&canon_target)
            .args(["status", "--porcelain"])
            .output()
            .map_err(|e| format!("falha ao checar git status do worktree: {e}"))?;
        if !status.status.success() {
            let stderr = String::from_utf8_lossy(&status.stderr).trim().to_string();
            return Err(format!("git status falhou no worktree: {stderr}"));
        }
        if !String::from_utf8_lossy(&status.stdout).trim().is_empty() {
            return Err("worktree possui alteracoes nao commitadas; remocao recusada".to_string());
        }

        let path_str = canon_target.to_string_lossy().to_string();
        let out = git_command(workspace)
            .args(["worktree", "remove", &path_str])
            .output()
            .map_err(|e| format!("falha ao executar git worktree remove: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("git worktree remove falhou: {stderr}"));
        }
        Ok(())
    }

    /// Inspeciona worktrees do repositorio.
    pub fn inspect(workspace: &Path) -> Result<Vec<WorktreeInfo>, String> {
        let out = git_command(workspace)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .map_err(|e| format!("falha ao executar git worktree list: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("git worktree list falhou: {stderr}"));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut results = Vec::new();
        let mut cur_path: Option<PathBuf> = None;
        let mut cur_head: Option<String> = None;
        let mut cur_branch: Option<String> = None;

        let flush = |results: &mut Vec<WorktreeInfo>,
                     cur_path: &mut Option<PathBuf>,
                     cur_head: &mut Option<String>,
                     cur_branch: &mut Option<String>| {
            if let Some(p) = cur_path.take() {
                let clean = git_command(&p)
                    .args(["status", "--porcelain"])
                    .output()
                    .ok()
                    .is_some_and(|o| o.status.success() && o.stdout.is_empty());
                results.push(WorktreeInfo {
                    path: p,
                    branch: cur_branch.take(),
                    head: cur_head.take(),
                    clean,
                });
            }
        };

        for line in text.lines() {
            if line.trim().is_empty() {
                flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
            } else if let Some(rest) = line.strip_prefix("worktree ") {
                cur_path = Some(PathBuf::from(rest.trim()));
            } else if let Some(rest) = line.strip_prefix("HEAD ") {
                cur_head = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("branch ") {
                cur_branch = Some(rest.trim().to_string());
            }
        }
        flush(&mut results, &mut cur_path, &mut cur_head, &mut cur_branch);
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct TestChild {
        writes: mpsc::UnboundedSender<Vec<u8>>,
        killed: Arc<AtomicBool>,
    }

    impl ChildTransport for TestChild {
        fn write(&mut self, buf: &[u8]) -> Result<(), String> {
            self.writes
                .send(buf.to_vec())
                .map_err(|_| "test child write channel closed".to_string())
        }

        fn kill(self: Box<Self>) -> Result<(), String> {
            self.killed.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    type TestClientBundle = (
        Arc<MuseClient>,
        mpsc::UnboundedReceiver<Vec<u8>>,
        mpsc::UnboundedReceiver<(String, Value)>,
        Arc<AtomicBool>,
    );

    fn make_test_client() -> TestClientBundle {
        let (writes_tx, writes_rx) = mpsc::unbounded_channel();
        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let killed = Arc::new(AtomicBool::new(false));
        let child = TestChild {
            writes: writes_tx,
            killed: killed.clone(),
        };
        let stderr = Arc::new(StdMutex::new(VecDeque::new()));
        let client = Arc::new(MuseClient::new(
            Arc::new(Mutex::new(Some(Box::new(child)))),
            notify_tx,
            stderr,
        ));
        (client, writes_rx, notify_rx, killed)
    }

    async fn next_frame(rx: &mut mpsc::UnboundedReceiver<Vec<u8>>) -> Value {
        let bytes = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout aguardando frame do cliente")
            .expect("canal de escrita fechado");
        serde_json::from_slice::<Value>(bytes.strip_suffix(b"\n").unwrap_or(&bytes))
            .expect("frame deve ser JSON valido")
    }

    #[test]
    fn uuidv7_version_and_variant() {
        let a = new_command_id();
        let b = new_command_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "7", "versao deve ser 7: {a}");
        assert!(
            matches!(&a[19..20], "8" | "9" | "a" | "b"),
            "variante deve ser 10xx: {a}"
        );
    }

    #[test]
    fn split_lines_handles_partials_and_crlf() {
        let mut buf = Vec::new();
        assert!(split_lines(&mut buf, b"{\"a\":1").is_empty());
        let out = split_lines(&mut buf, b"}\r\n\r\n{\"b\":2}\n{\"c\":");
        assert_eq!(out, vec!["{\"a\":1}".to_string(), "{\"b\":2}".to_string()]);
        assert_eq!(buf, b"{\"c\":");
    }

    #[test]
    fn read_item_output_params_enforces_bounds() {
        let ok = read_item_output_params("s1", "i1", "ref://1", None, None).unwrap();
        assert_eq!(ok["offsetBytes"], 0);
        assert_eq!(ok["lengthBytes"], MAX_OUTPUT_LENGTH_BYTES);

        assert!(read_item_output_params("", "i1", "ref", None, None).is_err());
        assert!(read_item_output_params("s1", "i1", "ref", Some(MAX_OUTPUT_OFFSET_BYTES + 1), None).is_err());
        assert!(read_item_output_params("s1", "i1", "ref", Some(0), Some(0)).is_err());
        assert!(read_item_output_params("s1", "i1", "ref", Some(0), Some(MAX_OUTPUT_LENGTH_BYTES + 1)).is_err());
        let long_ref = "a".repeat(MAX_OUTPUT_REF_CHARS + 1);
        assert!(read_item_output_params("s1", "i1", &long_ref, None, None).is_err());
    }

    #[test]
    fn rpc_error_display_includes_kind_reason_retryable() {
        let err = RpcError {
            code: -32052,
            message: "stale".to_string(),
            kind: Some("commandRejected".to_string()),
            reason: Some("approval_mode_ceiling".to_string()),
            retryable: Some(false),
        };
        assert_eq!(
            err.to_string(),
            "MSP error -32052: stale [commandRejected] (approval_mode_ceiling) [retryable=false]"
        );
    }

    #[test]
    fn validate_initialize_rejects_incompatible_host() {
        let ok = validate_initialize_result(&json!({
            "serverInfo": {"name": "muse", "version": "1.5.0"},
            "schema": {"version": 1}
        }));
        assert!(ok.is_ok());

        let bad_name = validate_initialize_result(&json!({
            "serverInfo": {"name": "other", "version": "1.5.0"},
            "schema": {"version": 1}
        }));
        assert!(bad_name.unwrap_err().contains("incompatible Muse host"));

        let bad_version = validate_initialize_result(&json!({
            "serverInfo": {"name": "muse", "version": ""},
            "schema": {"version": 1}
        }));
        assert!(bad_version.unwrap_err().contains("incompatible Muse host"));

        let bad_schema = validate_initialize_result(&json!({
            "serverInfo": {"name": "muse", "version": "1.5.0"},
            "schema": {"version": 2}
        }));
        assert!(bad_schema.unwrap_err().contains("incompatible Muse host"));
    }

    #[tokio::test]
    async fn handshake_two_step_and_kills_on_failure() {
        let (client, mut writes, _nrx, killed) = make_test_client();
        let c = client.clone();
        let handle = tokio::spawn(async move { c.handshake().await });

        let init = next_frame(&mut writes).await;
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["id"], 1);
        assert_eq!(init["params"]["clientInfo"]["name"], CLIENT_NAME);

        client
            .ingest(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "serverInfo": {"name": "muse", "version": "1.5.0"},
                    "schema": {"version": 1}
                }
            }))
            .await;

        let notif = next_frame(&mut writes).await;
        assert_eq!(notif["method"], "initialized");
        assert!(notif.get("id").is_none());
        assert!(notif.get("params").is_none());

        let info = handle.await.unwrap().unwrap();
        assert_eq!(info.server_name, "muse");
        assert!(!killed.load(Ordering::SeqCst));

        // Falha no handshake deve matar o filho
        let (bad_client, mut bad_writes, _nrx2, bad_killed) = make_test_client();
        let bc = bad_client.clone();
        let bad_handle = tokio::spawn(async move { bc.handshake().await });
        let _ = next_frame(&mut bad_writes).await;
        bad_client
            .ingest(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {"serverInfo": {"name": "wrong", "version": "0.1"}, "schema": {"version": 1}}
            }))
            .await;
        assert!(bad_handle.await.unwrap().is_err());
        assert!(bad_killed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn concurrent_requests_correlate_by_id() {
        let (client, mut writes, _nrx, _killed) = make_test_client();
        let c1 = client.clone();
        let c2 = client.clone();
        let r1 = tokio::spawn(async move { c1.request("session/list", Value::Null).await });
        let r2 = tokio::spawn(async move { c2.request("model/list", Value::Null).await });

        let f1 = next_frame(&mut writes).await;
        let f2 = next_frame(&mut writes).await;
        assert_eq!(f1["id"], 1);
        assert_eq!(f2["id"], 2);

        // Responde fora de ordem
        client
            .ingest(json!({"jsonrpc": "2.0", "id": 2, "result": {"which": "second"}}))
            .await;
        client
            .ingest(json!({"jsonrpc": "2.0", "id": 1, "result": {"which": "first"}}))
            .await;

        assert_eq!(r1.await.unwrap().unwrap()["which"], "first");
        assert_eq!(r2.await.unwrap().unwrap()["which"], "second");
    }

    #[tokio::test]
    async fn server_request_twin_receipt_and_unknown_method_error() {
        let (tx, _rx) = oneshot::channel();
        let mut pending = HashMap::new();
        pending.insert("9".to_string(), tx);
        let (ntx, mut nrx) = mpsc::unbounded_channel();

        let receipt = route_frame(
            json!({"jsonrpc": "2.0", "id": 9, "method": "approval/request", "params": {"approvalId": "a1"}}),
            &mut pending,
            &ntx,
        )
        .expect("deve emitir recibo");
        let parsed: Value = serde_json::from_str(&receipt).unwrap();
        assert_eq!(parsed, json!({"jsonrpc": "2.0", "id": 9, "result": {}}));
        let (m, p) = nrx.recv().await.unwrap();
        assert_eq!(m, "approval/requested");
        assert_eq!(p["approvalId"], "a1");
        assert!(pending.contains_key("9"));

        let err_reply = route_frame(
            json!({"jsonrpc": "2.0", "id": "srv-2", "method": "unknown/method", "params": {}}),
            &mut pending,
            &ntx,
        )
        .expect("deve retornar erro -32601");
        let err_parsed: Value = serde_json::from_str(&err_reply).unwrap();
        assert_eq!(err_parsed["error"]["code"], -32601);
        assert!(err_parsed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown/method"));
    }

    async fn build_connected_test_host() -> (
        MuseHost,
        mpsc::UnboundedReceiver<Vec<u8>>,
        Arc<MuseClient>,
    ) {
        let (client, mut writes, notify_rx, _killed) = make_test_client();
        let c = client.clone();
        let host_fut = tokio::spawn(async move { MuseHost::from_client_for_test(c, notify_rx).await });
        let init = next_frame(&mut writes).await;
        assert_eq!(init["method"], "initialize");
        client
            .ingest(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": {
                    "serverInfo": {"name": "muse", "version": "1.5.0"},
                    "schema": {"version": 1}
                }
            }))
            .await;
        let notif = next_frame(&mut writes).await;
        assert_eq!(notif["method"], "initialized");
        let host = host_fut.await.unwrap().unwrap();
        (host, writes, client)
    }

    #[tokio::test]
    async fn start_session_retries_without_approval_mode_on_ceiling() {
        let (host, mut writes, client) = build_connected_test_host().await;
        let start_task = tokio::spawn(async move {
            host.start_session("/tmp/ws", Some("yolo"), None).await
        });

        let first = next_frame(&mut writes).await;
        assert_eq!(first["method"], "session/start");
        assert_eq!(first["params"]["approvalMode"], "allowAll");
        client
            .ingest(json!({
                "jsonrpc": "2.0",
                "id": first["id"],
                "error": {
                    "code": -32052,
                    "message": "ceiling",
                    "data": {"kind": "commandRejected", "reason": "approval_mode_ceiling", "retryable": false}
                }
            }))
            .await;

        let second = next_frame(&mut writes).await;
        assert_eq!(second["method"], "session/start");
        assert!(second["params"].get("approvalMode").is_none());
        client
            .ingest(json!({
                "jsonrpc": "2.0",
                "id": second["id"],
                "result": {"session": {"sessionId": "s-1", "status": "idle"}}
            }))
            .await;

        let session = start_task.await.unwrap().unwrap();
        assert_eq!(session.session_id, "s-1");
    }

    #[tokio::test]
    async fn approval_anti_replay_and_retry_semantics() {
        let (host, mut writes, client) = build_connected_test_host().await;
        host.insert_pending_approval_for_test(PendingApproval {
            session_id: "s1".to_string(),
            approval_id: "a1".to_string(),
            requirement_id: json!("req-2"),
            tool_name: "shell".to_string(),
        });

        // Sessao errada falha localmente sem enviar frame
        let wrong = host.approve("s2", "a1", "allow", None).await;
        assert!(wrong.is_err());
        assert!(writes.try_recv().is_err());

        // Requirement velho pinado vai no payload e host rejeita com -32053
        let host = Arc::new(host);
        {
            let h = host.clone();
            let t = tokio::spawn(async move {
                h.approve("s1", "a1", "allow", Some(json!("req-1"))).await
            });
            let f = next_frame(&mut writes).await;
            assert_eq!(f["params"]["requirementId"], "req-1");
            client
                .ingest(json!({
                    "jsonrpc": "2.0",
                    "id": f["id"],
                    "error": {"code": -32053, "message": "stale requirement", "data": {"retryable": false}}
                }))
                .await;
            let err = t.await.unwrap().unwrap_err();
            assert!(err.contains("-32053"));
        }

        // Retry em [retryable=true] e -32051 na repeticao vira terminal=true
        {
            let h = host.clone();
            let t = tokio::spawn(async move {
                h.approve("s1", "a1", "allow", None).await
            });
            let f1 = next_frame(&mut writes).await;
            assert_eq!(f1["params"]["requirementId"], "req-2");
            client
                .ingest(json!({
                    "jsonrpc": "2.0",
                    "id": f1["id"],
                    "error": {"code": -32603, "message": "fence", "data": {"retryable": true}}
                }))
                .await;
            let f2 = next_frame(&mut writes).await;
            assert_eq!(f2["params"]["commandId"], f1["params"]["commandId"]);
            client
                .ingest(json!({
                    "jsonrpc": "2.0",
                    "id": f2["id"],
                    "error": {"code": -32051, "message": "already resolved"}
                }))
                .await;
            let terminal = t.await.unwrap().unwrap();
            assert!(terminal);
        }

        // Depois de terminal, novo decide falha localmente (anti-replay)
        assert!(host.approve("s1", "a1", "allow", None).await.is_err());
    }

    #[tokio::test]
    async fn event_buffer_poll_since_no_duplicates_no_gap_and_truncation() {
        let buffer = Arc::new(StdMutex::new(EventBuffer::with_capacity(2000)));
        {
            let mut b = buffer.lock().unwrap();
            for i in 1..=5 {
                b.push(
                    "s1",
                    "item/delta",
                    UiEvent::Text {
                        session: "s1".to_string(),
                        item: "it1".to_string(),
                        delta: format!("d{i}"),
                    },
                );
            }
        }

        // since=None retorna head sem replay
        let init = buffer.lock().unwrap().poll_since(None);
        assert_eq!(init.head, 5);
        assert!(init.events.is_empty());
        assert!(!init.truncated);

        // 2 drains concorrentes no SerializedPoller nao duplicam eventos
        let poller = SerializedPoller::with_cursor(buffer.clone(), 0);
        let seen = Arc::new(StdMutex::new(Vec::<u64>::new()));
        let p1 = poller.clone();
        let p2 = poller.clone();
        let s1 = seen.clone();
        let s2 = seen.clone();

        let t1 = tokio::spawn(async move {
            p1.drain_with(|res| {
                s1.lock().unwrap().extend(res.events.iter().map(|e| e.seq));
                Ok(())
            })
            .await
            .unwrap()
        });
        let t2 = tokio::spawn(async move {
            p2.drain_with(|res| {
                s2.lock().unwrap().extend(res.events.iter().map(|e| e.seq));
                Ok(())
            })
            .await
            .unwrap()
        });
        let _ = tokio::join!(t1, t2);
        assert_eq!(*seen.lock().unwrap(), vec![1, 2, 3, 4, 5]);

        // Falha no drain nao avanca cursor (sem gap)
        buffer.lock().unwrap().push(
            "s1",
            "item/delta",
            UiEvent::Text {
                session: "s1".to_string(),
                item: "it1".to_string(),
                delta: "d6".to_string(),
            },
        );
        assert!(poller.drain_with(|_| Err("falha simulada".to_string())).await.is_err());
        assert_eq!(poller.cursor().await, Some(5));
        let ok = poller.drain_with(|_| Ok(())).await.unwrap();
        assert_eq!(ok.events.len(), 1);
        assert_eq!(ok.events[0].seq, 6);

        // Truncamento quando > 2000 eventos
        {
            let mut b = buffer.lock().unwrap();
            for _ in 0..2005 {
                b.push(
                    "s1",
                    "item/delta",
                    UiEvent::Text {
                        session: "s1".to_string(),
                        item: "it1".to_string(),
                        delta: "x".to_string(),
                    },
                );
            }
        }
        let trunc = buffer.lock().unwrap().poll_since(Some(6));
        assert!(trunc.truncated);
        assert_eq!(trunc.events.len(), 2000);
    }

    #[test]
    fn worktree_validation_blocks_unsafe_names() {
        let ws = PathBuf::from("/tmp/repo");
        assert!(worktree::validate_worktree_path(&ws, "feat-1").is_ok());
        assert!(worktree::validate_worktree_path(&ws, "-bad").is_err());
        assert!(worktree::validate_worktree_path(&ws, "../escape").is_err());
        assert!(worktree::validate_worktree_path(&ws, "has space").is_err());
        assert!(worktree::validate_ref_name("--exec", "branch").is_err());
    }

    #[test]
    fn session_title_with_multibyte_id_does_not_panic() {
        let info = parse_session_info(&json!({"sessionId": "a\u{e9}\u{e9}\u{e9}\u{e9}"}));
        assert!(info.title.starts_with("Sessao"));
    }
}
