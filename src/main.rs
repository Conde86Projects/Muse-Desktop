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
            "--env" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "falta CHAVE=VALOR apos --env".to_string())?;
                let (key, value) = muse_cowork_rs::mcp::screen_server::parse_display_env(raw)
                    .ok_or_else(|| format!("--env aceita so variaveis da tela: {raw}"))?;
                // Ainda no inicio do processo, antes de qualquer thread: so repassa o que falta.
                if std::env::var_os(key).is_none() {
                    std::env::set_var(key, value);
                }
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

/// Declara o processo MCP como DPI-aware por monitor (so Windows, so modo
/// MCP). Sem isso o processo nasce DPI-unaware e o `GetSystemMetrics` usado
/// pelo `enigo` devolve o tamanho virtualizado (logico) da tela, enquanto as
/// capturas do `xcap` sao em pixels fisicos: com DPI > 100% (ex.: 125%) o
/// `enigo` normalizaria uma coordenada fisica contra um tamanho logico e o
/// clique erraria pelo fator de escala. A GUI nao precisa disto: o
/// eframe/winit ja gerencia a DPI dela. Tem que rodar antes de qualquer
/// janela ser criada neste processo (o servidor MCP nao cria janela nenhuma)
/// e a falha e ignorada: se o contexto ja estiver definido (ou o SO nao
/// suportar), o processo fica com o awareness que ja tem.
#[cfg(windows)]
fn declare_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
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

/// Erro fatal da GUI: no Windows vai para uma caixa de dialogo, porque o console
/// do app fica escondido e o `eprintln!` sozinho nao chega a ninguem (abrir o app
/// duas vezes parecia "nao abrir"). Em outros sistemas, so o stderr.
fn gui_fatal(message: &str) {
    eprintln!("{message}");
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let caption: Vec<u16> = "Muse Cowork".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(caption.as_ptr()), MB_OK | MB_ICONERROR);
        }
    }
}

fn main() {
    match parse_args() {
        Ok(CliMode::McpScreen(config)) => {
            // DPI primeiro: sem awareness, cliques em DPI > 100% erram pelo
            // fator de escala (captura em pixels fisicos, mouse em logicos).
            #[cfg(windows)]
            declare_dpi_awareness();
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
            // parece que o programa esta rodando com virus. Mas rodando a mao
            // num terminal (`cargo run`), o console e do usuario e nao se
            // mexe nele: esconde so quando o stdin nao e um terminal.
            #[cfg(windows)]
            {
                use std::io::IsTerminal;
                if !std::io::stdin().is_terminal() {
                    hide_console_window();
                }
            }
            // Uma janela so: duas dividiriam sessao, config e permissao do Computer Use.
            let _lock = match muse_cowork_rs::ui::app::acquire_instance_lock() {
                Ok(lock) => lock,
                Err(e) => {
                    gui_fatal(&e.to_string());
                    std::process::exit(3);
                }
            };
            let rt = match tokio::runtime::Runtime::new() {
                Ok(rt) => Arc::new(rt),
                Err(e) => {
                    gui_fatal(&format!("Falha ao iniciar o runtime tokio: {e}"));
                    std::process::exit(1);
                }
            };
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
                gui_fatal(&format!("Erro ao iniciar a janela: {e}"));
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
