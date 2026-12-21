//! Configuracao salva em disco, trava de instancia unica e arquivos de nivel do Computer Use.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;

use crate::mcp::screen_server::{activity_file_path, activity_is_recent, now_unix_ms, SafetyLevel};

/// O agente usou a tela ha menos que isto: a borda azul fica acesa.
pub(crate) const AGENT_ACTIVE_WINDOW_MS: u128 = 4_000;

/// Configuracao persistida em JSON na pasta de configuracao do SO.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub projects: Vec<String>,
    pub muse_binary: String,
    pub computer_use_level: SafetyLevel,
    #[serde(default)]
    pub dark_theme: bool,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// Sessoes ocultadas pelo usuario ("Remover da lista"): o host nao tem como
    /// apagar sessao, entao a lista so esconde.
    #[serde(default)]
    pub hidden_sessions: Vec<String>,
    /// Ultimo projeto escolhido na barra lateral: volta selecionado ao reabrir o app.
    #[serde(default)]
    pub last_project: Option<String>,
}

/// Servidor MCP proprio (stdio) configurado pelo usuario.
/// O servidor de Computer Use NAO entra aqui: ele e registrado a parte
/// em `screen_mcp_servers()` em app.rs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub enabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            muse_binary: default_muse_binary().to_string(),
            computer_use_level: SafetyLevel::ObserveOnly,
            dark_theme: false,
            mcp_servers: Vec::new(),
            hidden_sessions: Vec::new(),
            last_project: None,
        }
    }
}

/// Nivel de Computer Use ao abrir o app: "Observar e agir" nao volta sozinho (o agente passaria a
/// controlar mouse e teclado sem o usuario ter confirmado de novo); Off e Observar voltam como estavam.
pub(crate) fn startup_level(saved: SafetyLevel) -> SafetyLevel {
    match saved {
        SafetyLevel::ObserveAndAct => SafetyLevel::ObserveOnly,
        other => other,
    }
}

impl AppConfig {
    /// Tira o projeto da lista e esquece-o como ultimo projeto. Devolve o primeiro que sobrou e
    /// ainda existe no disco: o candidato a ficar escolhido no lugar dele.
    pub(crate) fn remove_project(&mut self, project: &str) -> Option<String> {
        self.projects.retain(|p| p != project);
        if self.last_project.as_deref() == Some(project) {
            self.last_project = None;
        }
        self.projects.iter().find(|p| Path::new(p).exists()).cloned()
    }

    /// JSON dos servidores MCP proprios habilitados, no formato que o
    /// Muse Code espera: {"nome": {"transport": "stdio", "command": "...", "args": [...]}}.
    /// Servidores desabilitados e entradas com nome ou comando vazio sao ignorados.
    pub fn custom_mcp_servers_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        for server in &self.mcp_servers {
            if !server.enabled || server.name.is_empty() || server.command.is_empty() {
                continue;
            }
            map.insert(
                server.name.clone(),
                serde_json::json!({
                    "transport": "stdio",
                    "command": server.command,
                    "args": server.args,
                }),
            );
        }
        serde_json::Value::Object(map)
    }

    /// Divide a linha de argumentos como um shell simples: espacos separam,
    /// `"..."` agrupa (para caminhos com espaco), `\` escapa o proximo
    /// caractere. Aspas sem fechar valem ate o fim da linha.
    pub fn split_mcp_args(raw: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        let mut has = false;
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            if in_quotes {
                match c {
                    '"' => in_quotes = false,
                    // Dentro de aspas a barra so escapa `"` e `\`: caminho
                    // Windows (`C:\Tem Pasta\x`) passa intacto.
                    '\\' => match chars.next() {
                        Some('"') => {
                            cur.push('"');
                            has = true;
                        }
                        Some('\\') => {
                            cur.push('\\');
                            has = true;
                        }
                        Some(n) => {
                            cur.push('\\');
                            cur.push(n);
                            has = true;
                        }
                        None => {
                            cur.push('\\');
                            has = true;
                        }
                    },
                    _ => {
                        cur.push(c);
                        has = true;
                    }
                }
            } else {
                match c {
                    '"' => {
                        in_quotes = true;
                        has = true;
                    }
                    '\\' => {
                        cur.push(chars.next().unwrap_or('\\'));
                        has = true;
                    }
                    c if c.is_whitespace() => {
                        if has {
                            out.push(std::mem::take(&mut cur));
                            has = false;
                        }
                    }
                    _ => {
                        cur.push(c);
                        has = true;
                    }
                }
            }
        }
        if has {
            out.push(cur);
        }
        out
    }

    /// Adiciona um servidor MCP proprio habilitado. Valida nome e comando
    /// nao vazios e nome unico (comparacao exata). Em caso de erro, nada muda.
    pub fn add_mcp_server(
        &mut self,
        name: &str,
        command: &str,
        args: Vec<String>,
    ) -> Result<(), String> {
        if name.is_empty() {
            return Err("o nome do servidor MCP não pode estar vazio".to_string());
        }
        if command.is_empty() {
            return Err("o comando do servidor MCP não pode estar vazio".to_string());
        }
        // Nome reservado do servidor embutido de Computer Use: um servidor
        // próprio com esse nome o sobrescreveria no merge de session_mcp_servers.
        if name == "muse-cowork-screen" {
            return Err(
                "o nome \"muse-cowork-screen\" é reservado para o servidor de Computer Use"
                    .to_string(),
            );
        }
        if self.mcp_servers.iter().any(|s| s.name == name) {
            return Err(format!("já existe um servidor MCP com esse nome: {name}"));
        }
        self.mcp_servers.push(McpServerConfig {
            name: name.to_string(),
            command: command.to_string(),
            args,
            enabled: true,
        });
        Ok(())
    }
}

pub(crate) fn default_muse_binary() -> &'static str {
    #[cfg(windows)]
    {
        "muse.exe"
    }
    #[cfg(not(windows))]
    {
        "muse"
    }
}

pub(crate) fn app_data_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("muse-cowork-rs")
}

pub(crate) fn config_file_path() -> PathBuf {
    app_data_dir().join("config.json")
}

/// Outra janela do Muse Cowork ja esta aberta (trava de instancia unica).
#[derive(Debug)]
pub struct AlreadyRunning;

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "O Muse Cowork ja esta aberto.")
    }
}

impl std::error::Error for AlreadyRunning {}

/// Trava de instancia unica: devolve `Ok(arquivo)` (segure-o ate sair) ou
/// `Err(AlreadyRunning)` se ja ha outra janela aberta. Qualquer outro
/// problema com o arquivo nao impede o app de abrir.
pub fn acquire_instance_lock() -> Result<Option<std::fs::File>, AlreadyRunning> {
    acquire_instance_lock_at(&app_data_dir())
}

pub(crate) fn acquire_instance_lock_at(
    dir: &Path,
) -> Result<Option<std::fs::File>, AlreadyRunning> {
    let _ = std::fs::create_dir_all(dir);
    let Ok(file) = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("app.lock"))
    else {
        return Ok(None);
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(AlreadyRunning),
        Err(_) => Ok(None),
    }
}

/// Um arquivo por instancia do app: duas janelas nao se desligam mutuamente.
pub fn level_state_file_path() -> PathBuf {
    app_data_dir().join(format!("computer_use_level_{}.txt", std::process::id()))
}

/// Apaga arquivos de nivel/atividade de instancias que morreram (mais de 1 h sem batida).
pub(crate) fn remove_stale_level_files() {
    let Ok(entries) = std::fs::read_dir(app_data_dir()) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = name.starts_with("computer_use_level_")
            && (name.ends_with(".txt") || name.ends_with(".activity") || name.ends_with(".click"));
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(3600));
        if ours && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Tarefa de fundo: bate no arquivo de nivel (prova de vida para o servidor de tela) e
/// confere o arquivo de atividade sem tocar o disco na thread da janela.
pub(crate) fn spawn_level_heartbeat(
    rt: &Runtime,
    ctx: egui::Context,
    level_file: PathBuf,
    agent_active: Arc<AtomicBool>,
) {
    rt.spawn(async move {
        let activity = activity_file_path(&level_file);
        let mut tick: u32 = 0;
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            tick = tick.wrapping_add(1);
            let (lf, af) = (level_file.clone(), activity.clone());
            let beat = tick.is_multiple_of(8); // a cada 2 s
            let active = tokio::task::spawn_blocking(move || {
                if beat {
                    if let Ok(f) = std::fs::File::options().write(true).open(&lf) {
                        let _ = f.set_modified(std::time::SystemTime::now());
                    }
                }
                std::fs::read_to_string(af)
                    .is_ok_and(|s| activity_is_recent(&s, now_unix_ms(), AGENT_ACTIVE_WINDOW_MS))
            })
            .await
            .unwrap_or(false);
            if agent_active.swap(active, Ordering::Relaxed) != active {
                ctx.request_repaint();
            }
        }
    });
}

/// Le a configuracao salva e avisa quando o arquivo existe e nao pôde ser lido:
/// nesse caso o original e preservado em `config.json.corrupt` antes de usar
/// os padroes, para o usuario nao perder projetos e servidores sem saber.
pub(crate) fn load_config_with_warning() -> (AppConfig, Option<String>) {
    load_config_with_warning_from(&config_file_path())
}

pub(crate) fn load_config_with_warning_from(path: &Path) -> (AppConfig, Option<String>) {
    let path = path.to_path_buf();
    let raw = std::fs::read_to_string(&path).ok();
    let cfg: AppConfig = raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    // O nivel salvo volta como estava (inclusive "Observar e agir", ja confirmado na primeira vez).
    let warning = match raw {
        Some(text) if serde_json::from_str::<AppConfig>(&text).is_err() => {
            let backup = path.with_extension("json.corrupt");
            let kept = std::fs::rename(&path, &backup)
                .map(|_| backup.display().to_string())
                .unwrap_or_else(|e| format!("(nao foi possivel preservar o original: {e})"));
            Some(format!(
                "Não consegui ler as configurações (arquivo inválido); voltei aos padrões. O original foi salvo em {kept}."
            ))
        }
        _ => None,
    };
    (cfg, warning)
}

/// Grava em arquivo temporario e renomeia: uma queda no meio nao deixa o config cortado.
pub(crate) fn save_config(cfg: &AppConfig) -> Result<(), String> {
    save_config_to(&config_file_path(), cfg)
}

pub(crate) fn save_config_to(path: &Path, cfg: &AppConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub(crate) fn write_level_file(path: &Path, level: SafetyLevel) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("criar pasta de estado: {e}"))?;
    }
    std::fs::write(path, level.as_str()).map_err(|e| format!("gravar level-file: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_lock_refuses_a_second_holder_and_frees_on_drop() {
        let dir = std::env::temp_dir().join(format!("muse-lock-{}", uuid::Uuid::now_v7()));
        let first = acquire_instance_lock_at(&dir).unwrap();
        assert!(first.is_some());
        assert!(acquire_instance_lock_at(&dir).is_err());
        drop(first);
        assert!(acquire_instance_lock_at(&dir).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn removing_a_project_forgets_it_and_offers_the_first_one_that_exists() {
        let dir = std::env::temp_dir().join(format!("muse-rm-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let alive = dir.to_string_lossy().into_owned();
        let cfg = AppConfig {
            projects: vec!["C:/atual".into(), "C:/apagada-ha-tempos".into(), alive.clone()],
            last_project: Some("C:/atual".into()),
            ..Default::default()
        };
        let mut cfg = cfg;
        assert_eq!(cfg.remove_project("C:/atual"), Some(alive.clone()));
        assert_eq!(cfg.projects.len(), 2);
        assert_eq!(cfg.last_project, None);
        assert_eq!(cfg.remove_project(&alive), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_act_level_is_kept_in_the_file_but_the_app_starts_in_observe() {
        let dir = std::env::temp_dir().join(format!("muse-act-{}", uuid::Uuid::now_v7()));
        let path = dir.join("config.json");
        let cfg = AppConfig { computer_use_level: SafetyLevel::ObserveAndAct, ..Default::default() };
        save_config_to(&path, &cfg).unwrap();
        let (back, warning) = load_config_with_warning_from(&path);
        assert_eq!(back.computer_use_level, SafetyLevel::ObserveAndAct);
        assert_eq!(startup_level(back.computer_use_level), SafetyLevel::ObserveOnly);
        assert_eq!(startup_level(SafetyLevel::Off), SafetyLevel::Off);
        assert!(warning.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_config_writes_whole_file_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("muse-cfg-{}", uuid::Uuid::now_v7()));
        let path = dir.join("config.json");
        let cfg = AppConfig {
            projects: vec!["C:/a".into()],
            ..Default::default()
        };
        save_config_to(&path, &cfg).unwrap();
        save_config_to(&path, &cfg).unwrap(); // sobrescrever tambem funciona
        let back: AppConfig =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.projects, vec!["C:/a".to_string()]);
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_config_without_mcp_servers_loads_with_empty_list() {
        let json = r#"{"projects":[],"muse_binary":"muse","computer_use_level":"ObserveOnly","dark_theme":false}"#;
        let cfg: AppConfig = serde_json::from_str(json).unwrap();
        assert!(cfg.mcp_servers.is_empty());
    }

    #[test]
    fn mcp_servers_round_trip_save_load() {
        let dir = std::env::temp_dir().join(format!("muse-mcp-{}", uuid::Uuid::now_v7()));
        let path = dir.join("config.json");
        let mut cfg = AppConfig::default();
        cfg.add_mcp_server(
            "fs",
            "npx",
            vec![
                "-y".into(),
                "@modelcontextprotocol/server-filesystem".into(),
            ],
        )
        .unwrap();
        cfg.add_mcp_server("git", "uvx", vec!["mcp-server-git".into()])
            .unwrap();
        save_config_to(&path, &cfg).unwrap();
        let back: AppConfig =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.mcp_servers, cfg.mcp_servers);
        assert_eq!(back.mcp_servers.len(), 2);
        assert_eq!(back.mcp_servers[0].name, "fs");
        assert_eq!(
            back.mcp_servers[0].args,
            vec!["-y", "@modelcontextprotocol/server-filesystem"]
        );
        assert!(back.mcp_servers.iter().all(|s| s.enabled));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_mcp_servers_json_excludes_disabled_and_empty() {
        let mut cfg = AppConfig::default();
        cfg.add_mcp_server("ativo", "cmd-a", vec!["--x".into()])
            .unwrap();
        cfg.add_mcp_server("inativo", "cmd-b", vec![]).unwrap();
        cfg.mcp_servers[1].enabled = false;
        // Entradas invalidas que nao passariam por add_mcp_server:
        cfg.mcp_servers.push(McpServerConfig {
            name: "".into(),
            command: "cmd-c".into(),
            args: vec![],
            enabled: true,
        });
        cfg.mcp_servers.push(McpServerConfig {
            name: "sem-cmd".into(),
            command: "".into(),
            args: vec![],
            enabled: true,
        });
        let json = cfg.custom_mcp_servers_json();
        let obj = json.as_object().unwrap();
        assert_eq!(obj.len(), 1);
        let entry = &obj["ativo"];
        assert_eq!(entry["transport"], "stdio");
        assert_eq!(entry["command"], "cmd-a");
        assert_eq!(entry["args"], serde_json::json!(["--x"]));
    }

    #[test]
    fn add_mcp_server_rejects_duplicate_and_empty_without_changing_list() {
        let mut cfg = AppConfig::default();
        cfg.add_mcp_server("fs", "npx", vec![]).unwrap();
        let err = cfg.add_mcp_server("fs", "outro", vec![]).unwrap_err();
        assert!(err.contains("já existe um servidor MCP com esse nome"));
        assert!(cfg
            .add_mcp_server("", "cmd", vec![])
            .unwrap_err()
            .contains("não pode estar vazio"));
        assert!(cfg
            .add_mcp_server("novo", "", vec![])
            .unwrap_err()
            .contains("não pode estar vazio"));
        assert_eq!(cfg.mcp_servers.len(), 1);
        assert_eq!(cfg.mcp_servers[0].command, "npx");
    }

    #[test]
    fn add_mcp_server_rejects_reserved_screen_server_name() {
        let mut cfg = AppConfig::default();
        let err = cfg
            .add_mcp_server("muse-cowork-screen", "cmd", vec![])
            .unwrap_err();
        assert!(err.contains("reservado"));
        assert!(cfg.mcp_servers.is_empty());
    }

    #[test]
    fn split_mcp_args_groups_quotes_and_escapes() {
        assert!(AppConfig::split_mcp_args("").is_empty());
        assert_eq!(AppConfig::split_mcp_args("--x -y"), vec!["--x", "-y"]);
        // Caminho com espaco entre aspas vira um argumento so.
        assert_eq!(
            AppConfig::split_mcp_args(r#"-y "C:\My Tools\server.js" --port 8080"#),
            vec!["-y", r"C:\My Tools\server.js", "--port", "8080"]
        );
        assert_eq!(
            AppConfig::split_mcp_args(r#"a\ b c"#),
            vec![r"a b", "c"]
        );
    }

    #[test]
    fn corrupt_config_is_backed_up_and_warns() {
        let dir = std::env::temp_dir().join(format!("muse-cfg-bad-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{ invalido").unwrap();
        let (cfg, warning) = load_config_with_warning_from(&path);
        assert_eq!(cfg.projects, Vec::<String>::new());
        assert!(warning.is_some());
        // O original foi preservado e nada valido o sobrescreveu.
        let backup = path.with_extension("json.corrupt");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "{ invalido"
        );
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
