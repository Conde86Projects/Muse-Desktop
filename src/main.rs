//! Ponto de entrada de `muse-cowork-rs`.
//!
//! - Sem argumentos: inicia a interface grafica nativa (`eframe`, 1280x800).
//! - `--mcp-screen [--level off|observe|act] [--level-file <caminho>]`:
//!   executa o servidor MCP de Computer Use em stdio.
//!
//! Nota Windows: o binario usa `windows_subsystem = "windows"`, entao o
//! Windows nao cria nenhuma janela preta de console ao abrir o app (modo
//! GUI) nem quando o host lanca o servidor MCP como processo filho. O stdio
//! por pipe continua funcionando normalmente nos dois casos: subsystem so
//! controla a criacao do console, nao os handles herdados. So quando alguem
//! roda `--mcp-screen` a mao num terminal o processo se anexa ao console do
//! pai (ver `attach_parent_console`) para que erros fiquem visiveis.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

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

/// Erro fatal da GUI numa caixa de dialogo (so Windows). Sem console proprio,
/// `eprintln!` iria para o vazio e o usuario veria so... nada (por exemplo,
/// abrir o app duas vezes parecia "nao abrir").
#[cfg(windows)]
fn gui_fatal(message: &str, title: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    use windows::core::PCWSTR;
    let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    let caption: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Anexa ao console do processo pai, so no Windows. Usado quando alguem roda
/// `--mcp-screen` a mao num terminal: como o binario e windowed-subsystem,
/// sem isso os `eprintln!` iriam para o vazio. Quando o host lanca o servidor
/// com stdio por pipe nao ha console para anexar e a chamada so e ignorada.
#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    match parse_args() {
        Ok(CliMode::McpScreen(config)) => {
            // Binario windowed-subsystem: o Windows nunca cria console para
            // este processo, entao o host nao ganha janela preta junto. So
            // quando alguem roda a mao (stdin e terminal) anexamos ao console
            // do pai para que erros fiquem visiveis.
            #[cfg(windows)]
            {
                use std::io::IsTerminal;
                if std::io::stdin().is_terminal() {
                    attach_parent_console();
                }
            }
            let mut server = ScreenMcpServer::new_system(config);
            if let Err(e) = server.run_stdio() {
                eprintln!("[muse-cowork-screen] erro fatal no loop stdio: {e}");
                std::process::exit(1);
            }
        }
        Ok(CliMode::Gui) => {
            // Uma janela so: duas dividiriam sessao, config e permissao do Computer Use.
            // Sem console proprio o aviso precisa ser visual (caixa de dialogo).
            let _lock = match muse_cowork_rs::ui::app::acquire_instance_lock() {
                Ok(lock) => lock,
                Err(()) => {
                    #[cfg(windows)]
                    gui_fatal("O Muse Cowork já está aberto.", "Muse Cowork");
                    #[cfg(not(windows))]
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
                    .with_title("Muse Cowork")
                    .with_icon(app_icon()),
                ..Default::default()
            };
            let rt_clone = rt.clone();
            if let Err(e) = eframe::run_native(
                "Muse Cowork",
                options,
                Box::new(move |cc| Ok(Box::new(MuseCoworkApp::new(cc, rt_clone)))),
            ) {
                let msg = format!("[muse-cowork-rs] erro ao iniciar GUI: {e}");
                #[cfg(windows)]
                gui_fatal(&msg, "Muse Cowork");
                #[cfg(not(windows))]
                eprintln!("{msg}");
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

/// Icone da janela: quadrado azul arredondado com um "M" branco, desenhado em pixels (sem arquivo de imagem).
fn app_icon() -> eframe::egui::IconData {
    const N: usize = 64;
    let mut rgba = vec![0u8; N * N * 4];
    let (blue, white) = ([0x25, 0x63, 0xeb, 0xff], [0xff, 0xff, 0xff, 0xff]);
    let in_round = |x: f32, y: f32| {
        let (r, c) = (14.0_f32, N as f32 - 14.0);
        let (dx, dy) = ((r - x).max(x - c).max(0.0), (r - y).max(y - c).max(0.0));
        dx * dx + dy * dy <= r * r
    };
    // Distancia de um ponto a um segmento: tracos do M com 7 px de largura.
    let near = |x: f32, y: f32, a: (f32, f32), b: (f32, f32)| {
        let (vx, vy) = (b.0 - a.0, b.1 - a.1);
        let t = (((x - a.0) * vx + (y - a.1) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
        let (px, py) = (a.0 + t * vx - x, a.1 + t * vy - y);
        px * px + py * py <= 3.5 * 3.5
    };
    let strokes = [
        ((19.0, 46.0), (19.0, 18.0)),
        ((19.0, 18.0), (32.0, 34.0)),
        ((32.0, 34.0), (45.0, 18.0)),
        ((45.0, 18.0), (45.0, 46.0)),
    ];
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let px = if !in_round(fx, fy) {
                [0, 0, 0, 0]
            } else if strokes.iter().any(|&(a, b)| near(fx, fy, a, b)) {
                white
            } else {
                blue
            };
            rgba[(y * N + x) * 4..][..4].copy_from_slice(&px);
        }
    }
    eframe::egui::IconData { rgba, width: N as u32, height: N as u32 }
}
