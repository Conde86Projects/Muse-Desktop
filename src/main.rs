//! Ponto de entrada de `muse-cowork-rs`.
//!
//! - Sem argumentos: inicia a interface grafica nativa (`eframe`, 1280x800).
//! - `--mcp-screen [--level off|observe|act] [--level-file <caminho>]`:
//!   executa o servidor MCP de Computer Use em stdio.
//!
//! Nota Windows: nao usamos `#![windows_subsystem = "windows"]` para que
//! o modo `--mcp-screen` tenha stdin/stdout funcionais em release sem
//! precisar reanexar console manualmente.

use std::path::PathBuf;
use std::sync::Arc;

use muse_cowork_rs::mcp::screen_server::{SafetyLevel, ScreenMcpServer, ScreenServerConfig};
use muse_cowork_rs::ui::app::MuseCoworkApp;

enum CliMode {
    Gui,
    McpScreen(ScreenServerConfig),
}

fn parse_args() -> Result<CliMode, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(CliMode::Gui);
    }

    let mut is_mcp = false;
    let mut level = SafetyLevel::ObserveOnly;
    let mut level_file: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mcp-screen" => {
                is_mcp = true;
                i += 1;
            }
            "--level" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "falta valor apos --level (off|observe|act)".to_string())?;
                level = SafetyLevel::parse_strict(raw)
                    .ok_or_else(|| format!("nivel invalido '{raw}' (use off|observe|act)"))?;
                i += 2;
            }
            "--level-file" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "falta caminho apos --level-file".to_string())?;
                level_file = Some(PathBuf::from(raw));
                i += 2;
            }
            other => {
                return Err(format!("argumento desconhecido: {other}"));
            }
        }
    }

    if is_mcp {
        Ok(CliMode::McpScreen(ScreenServerConfig {
            initial_level: level,
            level_file,
        }))
    } else {
        Ok(CliMode::Gui)
    }
}

fn main() {
    match parse_args() {
        Ok(CliMode::McpScreen(config)) => {
            let mut server = ScreenMcpServer::new_system(config);
            if let Err(e) = server.run_stdio() {
                eprintln!("[muse-cowork-screen] erro fatal no loop stdio: {e}");
                std::process::exit(1);
            }
        }
        Ok(CliMode::Gui) => {
            // Uma janela so: duas dividiriam sessao, config e permissao do Computer Use.
            let _lock = match muse_cowork_rs::ui::app::acquire_instance_lock() {
                Ok(lock) => lock,
                Err(()) => {
                    eprintln!("O Muse Cowork ja esta aberto.");
                    std::process::exit(3);
                }
            };
            let rt = Arc::new(
                tokio::runtime::Runtime::new().expect("falha ao inicializar runtime tokio"),
            );
            let options = eframe::NativeOptions {
                viewport: eframe::egui::ViewportBuilder::default()
                    .with_inner_size([1280.0, 800.0])
                    .with_min_inner_size([900.0, 600.0])
                    .with_title("Muse Cowork"),
                ..Default::default()
            };
            let rt_clone = rt.clone();
            if let Err(e) = eframe::run_native(
                "Muse Cowork",
                options,
                Box::new(move |cc| Ok(Box::new(MuseCoworkApp::new(cc, rt_clone)))),
            ) {
                eprintln!("[muse-cowork-rs] erro ao iniciar GUI: {e}");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("Erro de argumentos: {e}");
            eprintln!("Uso: muse-cowork-rs [--mcp-screen [--level off|observe|act] [--level-file <caminho>]]");
            std::process::exit(2);
        }
    }
}
