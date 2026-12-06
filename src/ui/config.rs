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
    /// Sessoes ocultadas pelo usuario ("Remover da lista"): o host nao tem como
    /// apagar sessao, entao a lista so esconde. Campo novo com default para nao
    /// invalidar o `config.json` de quem ja usa o app.
    #[serde(default)]
    pub hidden_sessions: Vec<String>,
    /// Ultimo projeto escolhido na barra lateral: volta selecionado ao reabrir o app.
    #[serde(default)]
    pub last_project: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            muse_binary: default_muse_binary().to_string(),
            computer_use_level: SafetyLevel::ObserveOnly,
            dark_theme: false,
            hidden_sessions: Vec::new(),
            last_project: None,
        }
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

/// Trava de instancia unica: devolve `Ok(arquivo)` (segure-o ate sair) ou `Err(())` se ja ha outra
/// janela aberta. Qualquer outro problema com o arquivo nao impede o app de abrir.
pub fn acquire_instance_lock() -> Result<Option<std::fs::File>, ()> {
    acquire_instance_lock_at(&app_data_dir())
}

pub(crate) fn acquire_instance_lock_at(dir: &Path) -> Result<Option<std::fs::File>, ()> {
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
        Err(std::fs::TryLockError::WouldBlock) => Err(()),
        Err(_) => Ok(None),
    }
}

/// Um arquivo por instancia do app: duas janelas nao se desligam mutuamente.
pub fn level_state_file_path() -> PathBuf {
    app_data_dir().join(format!("computer_use_level_{}.txt", std::process::id()))
}

/// Apaga arquivos de nivel/atividade de instancias que morreram (mais de 1 h sem batida).
pub(crate) fn remove_stale_level_files() {
    let Ok(entries) = std::fs::read_dir(app_data_dir()) else { return };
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
            let beat = tick % 8 == 0; // a cada 2 s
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

pub(crate) fn load_config() -> AppConfig {
    load_config_from(&config_file_path())
}

/// Arquivo ausente: padrao. Arquivo ilegivel: guarda uma copia em `config.json.bad` antes do padrao,
/// senao a proxima gravacao apagaria projetos e sessoes ocultas por causa de um erro de digitacao.
pub(crate) fn load_config_from(path: &Path) -> AppConfig {
    let Ok(text) = std::fs::read_to_string(path) else {
        return AppConfig::default();
    };
    serde_json::from_str(&text).unwrap_or_else(|_| {
        let _ = std::fs::copy(path, path.with_extension("json.bad"));
        AppConfig::default()
    })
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
        let mut cfg = AppConfig::default();
        cfg.projects = vec!["C:/atual".into(), "C:/apagada-ha-tempos".into(), alive.clone()];
        cfg.last_project = Some("C:/atual".into());
        assert_eq!(cfg.remove_project("C:/atual"), Some(alive.clone()));
        assert_eq!(cfg.projects.len(), 2);
        assert_eq!(cfg.last_project, None);
        assert_eq!(cfg.remove_project(&alive), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn broken_config_is_kept_as_bad_copy_and_defaults_load() {
        let dir = std::env::temp_dir().join(format!("muse-bad-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{ \"projects\": [\"C:/a\"], ").unwrap();
        assert!(load_config_from(&path).projects.is_empty());
        assert_eq!(
            std::fs::read_to_string(path.with_extension("json.bad")).unwrap(),
            "{ \"projects\": [\"C:/a\"], "
        );
        assert!(load_config_from(&dir.join("nao-existe.json")).projects.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn save_config_writes_whole_file_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("muse-cfg-{}", uuid::Uuid::now_v7()));
        let path = dir.join("config.json");
        let mut cfg = AppConfig::default();
        cfg.projects = vec!["C:/a".into()];
        save_config_to(&path, &cfg).unwrap();
        save_config_to(&path, &cfg).unwrap(); // sobrescrever tambem funciona
        let back: AppConfig =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.projects, vec!["C:/a".to_string()]);
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
