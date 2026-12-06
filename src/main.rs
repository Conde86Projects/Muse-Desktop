//! Ponto de entrada de `muse-cowork-rs`.
//!
//! - Sem argumentos: inicia a interface grafica nativa (`eframe`, 1280x800).
//! - `--mcp-screen [--level off|observe|act] [--level-file <caminho>]`:
//!   executa o servidor MCP de Computer Use em stdio.
//!
//! Nota Windows: nao usamos `#![windows_subsystem = "windows"]` para que
//! o modo `--mcp-screen` tenha stdin/stdout funcionais em release sem
//! precisar reanexar console manualmente. Por isso o binario e
//! console-subsystem e, no modo GUI, o Windows abre uma janela preta de
//! console junto do app. A GUI esconde essa janela na largada (ver
//! `hide_console_window`). O modo MCP tambem esconde a sua, mas so quando
//! o stdin vem por pipe (ou seja, quando o host o lancou): rodando a mao
//! num terminal, o console e do usuario e nao se mexe nele.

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

/// Esconde a janela de console do proprio processo, so no Windows e so no
/// modo GUI. Se nao houver console, `GetConsoleWindow` devolve nulo e o
/// `ShowWindow` nao faz nada. O console continua anexado, entao `eprintln!`
/// segue funcionando; so a janela some da tela.
#[cfg(windows)]
fn hide_console_window() {
    use windows::Win32::System::Console::GetConsoleWindow;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    unsafe {
        let _ = ShowWindow(GetConsoleWindow(), SW_HIDE);
    }
}

fn main() {
    match parse_args() {
        Ok(CliMode::McpScreen(config)) => {
            // O host lanca este processo com stdin/stdout por pipe, e o
            // Windows pode dar a ele uma janela de console propria, que fica
            // aberta junto do app. Esconde so nesse caso: se o stdin for um
            // terminal, alguem rodou a mao e o console e dele.
            #[cfg(windows)]
            {
                use std::io::IsTerminal;
                if !std::io::stdin().is_terminal() {
                    hide_console_window();
                }
            }
            let mut server = ScreenMcpServer::new_system(config);
            if let Err(e) = server.run_stdio() {
                eprintln!("[muse-cowork-screen] erro fatal no loop stdio: {e}");
                std::process::exit(1);
            }
        }
        Ok(CliMode::Gui) => {
            // Esconde a janela preta de console que o Windows abre junto do
            // app (binario console-subsystem por causa do modo MCP). Sem isso
            // parece que o programa esta rodando com virus.
            #[cfg(windows)]
            hide_console_window();
            // Uma janela so: duas dividiriam sessao, config e permissao do Computer Use.
            let _lock = match muse_cowork_rs::ui::app::acquire_instance_lock() {
                Ok(lock) => lock,
                Err(()) => {
                    eprintln!("O Muse Cowork ja esta aberto.");
                    std::process::exit(3);
                }
            };
            let rt = match tokio::runtime::Runtime::new() {
                Ok(rt) => Arc::new(rt),
                Err(e) => {
                    eprintln!("[muse-cowork-rs] falha ao inicializar runtime tokio: {e}");
                    std::process::exit(1);
                }
            };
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
