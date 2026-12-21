//! Servidor MCP de Computer Use (tela + mouse/teclado) sobre JSON-RPC 2.0 por stdio.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::test_run::{ActionRec, Status as TestStatus, TestRun};

pub const MCP_SERVER_NAME: &str = "muse-cowork-screen";
pub const MCP_SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";
pub const MAX_SCREENSHOT_WIDTH: u32 = 1280;
pub const JPEG_QUALITY: u8 = 80;
pub const MAX_TYPE_TEXT_CHARS: usize = 10_000;
/// Variaveis do ambiente grafico que o app repassa ao servidor de tela (`--env CHAVE=VALOR`).
/// So estas: o argumento nao pode virar um jeito de mudar o ambiente do processo a vontade.
pub const DISPLAY_ENV_VARS: [&str; 5] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// Separa `CHAVE=VALOR` de `--env`; `None` se a chave nao for uma das permitidas ou o valor for vazio.
pub fn parse_display_env(pair: &str) -> Option<(&str, &str)> {
    let (key, value) = pair.split_once('=')?;
    (DISPLAY_ENV_VARS.contains(&key) && !value.is_empty()).then_some((key, value))
}

/// Teto de `wait` e do `settle_ms` das acoes.
pub const MAX_WAIT_MS: u64 = 10_000;

/// Nivel de seguranca do servidor MCP de Computer Use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SafetyLevel {
    Off,
    #[default]
    ObserveOnly,
    ObserveAndAct,
}

impl SafetyLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            SafetyLevel::Off => "off",
            SafetyLevel::ObserveOnly => "observe",
            SafetyLevel::ObserveAndAct => "act",
        }
    }

    pub fn parse_strict(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(SafetyLevel::Off),
            "observe" => Some(SafetyLevel::ObserveOnly),
            "act" => Some(SafetyLevel::ObserveAndAct),
            _ => None,
        }
    }

    pub fn label_pt(self) -> &'static str {
        match self {
            SafetyLevel::Off => "Off",
            SafetyLevel::ObserveOnly => "Observar",
            SafetyLevel::ObserveAndAct => "Observar e agir",
        }
    }
}

/// Erro da camada de captura/input de plataforma.
#[derive(Debug)]
pub enum ScreenError {
    PlatformUnsupported(String),
    CaptureFailed(String),
    InputFailed(String),
    InvalidInput(String),
}

impl std::fmt::Display for ScreenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlatformUnsupported(m) => {
                write!(f, "plataforma nao suportada para Computer Use: {m}")
            }
            Self::CaptureFailed(m) => write!(f, "falha na captura de tela: {m}"),
            Self::InputFailed(m) => write!(f, "falha no driver de input: {m}"),
            Self::InvalidInput(m) => write!(f, "parametro invalido: {m}"),
        }
    }
}

impl std::error::Error for ScreenError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTarget {
    Screen,
    ActiveWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModifierKey {
    Ctrl,
    Shift,
    Alt,
    Meta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyToken {
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Function(u8),
    Char(char),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCombo {
    pub modifiers: Vec<ModifierKey>,
    pub key: KeyToken,
}

/// Faz o parse de combinacoes de teclas como `Enter`, `ctrl+c`, `ctrl+shift+t`, `alt+f4`.
/// Tecla para segurar apertada: um modificador (`shift`, `ctrl`...) ou uma tecla comum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldKey {
    Modifier(ModifierKey),
    Key(KeyToken),
}

/// Uma tecla so, sem combinacao: `w`, `up`, `space`, `shift`. Para varias ao mesmo tempo, mande varias.
pub fn parse_hold_key(raw: &str) -> Result<HoldKey, ScreenError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Ok(HoldKey::Modifier(ModifierKey::Ctrl)),
        "shift" => Ok(HoldKey::Modifier(ModifierKey::Shift)),
        "alt" | "option" => Ok(HoldKey::Modifier(ModifierKey::Alt)),
        "meta" | "win" | "super" | "cmd" | "command" => Ok(HoldKey::Modifier(ModifierKey::Meta)),
        _ => {
            let combo = parse_key_combo(raw)?;
            if combo.modifiers.is_empty() {
                Ok(HoldKey::Key(combo.key))
            } else {
                Err(ScreenError::InvalidInput(format!(
                    "'{raw}': mande cada tecla separada (ex.: [\"shift\", \"w\"])"
                )))
            }
        }
    }
}

pub fn parse_key_combo(raw: &str) -> Result<KeyCombo, ScreenError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ScreenError::InvalidInput("tecla vazia".to_string()));
    }

    // A tecla "+" colide com o separador: "+" e "ctrl++" terminam na propria tecla '+'.
    let (head, plus_key) = if trimmed == "+" {
        ("", true)
    } else if let Some(h) = trimmed.strip_suffix("++") {
        (h, true)
    } else {
        (trimmed, false)
    };
    let mut parts: Vec<&str> = if head.is_empty() && plus_key {
        vec![]
    } else {
        head.split('+').map(str::trim).collect()
    };
    if plus_key {
        parts.push("+");
    }
    if parts.iter().any(|p| p.is_empty()) {
        return Err(ScreenError::InvalidInput(format!(
            "combinacao de teclas invalida: '{raw}'"
        )));
    }

    let mut modifiers = Vec::new();
    let mut main_key: Option<KeyToken> = None;

    for (idx, part) in parts.iter().enumerate() {
        let lower = part.to_ascii_lowercase();
        let is_last = idx + 1 == parts.len();
        if !is_last {
            let m = match lower.as_str() {
                "ctrl" | "control" => ModifierKey::Ctrl,
                "shift" => ModifierKey::Shift,
                "alt" | "option" => ModifierKey::Alt,
                "meta" | "win" | "super" | "cmd" | "command" => ModifierKey::Meta,
                _ => {
                    return Err(ScreenError::InvalidInput(format!(
                        "modificador desconhecido: '{part}'"
                    )));
                }
            };
            if !modifiers.contains(&m) {
                modifiers.push(m);
            }
        } else {
            main_key = Some(parse_single_key(part)?);
        }
    }

    Ok(KeyCombo {
        modifiers,
        key: main_key
            .ok_or_else(|| ScreenError::InvalidInput("tecla principal ausente".to_string()))?,
    })
}

fn parse_single_key(part: &str) -> Result<KeyToken, ScreenError> {
    let lower = part.to_ascii_lowercase();
    match lower.as_str() {
        "enter" | "return" => Ok(KeyToken::Enter),
        "escape" | "esc" => Ok(KeyToken::Escape),
        "tab" => Ok(KeyToken::Tab),
        "backspace" => Ok(KeyToken::Backspace),
        "delete" | "del" => Ok(KeyToken::Delete),
        "space" | "spacebar" => Ok(KeyToken::Space),
        "up" | "arrowup" => Ok(KeyToken::Up),
        "down" | "arrowdown" => Ok(KeyToken::Down),
        "left" | "arrowleft" => Ok(KeyToken::Left),
        "right" | "arrowright" => Ok(KeyToken::Right),
        "home" => Ok(KeyToken::Home),
        "end" => Ok(KeyToken::End),
        "pageup" | "pgup" => Ok(KeyToken::PageUp),
        "pagedown" | "pgdn" => Ok(KeyToken::PageDown),
        _ => {
            if let Some(num_str) = lower.strip_prefix('f') {
                if let Ok(n) = num_str.parse::<u8>() {
                    if (1..=12).contains(&n) {
                        return Ok(KeyToken::Function(n));
                    }
                }
            }
            let mut chars = part.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                Ok(KeyToken::Char(ch.to_ascii_lowercase()))
            } else {
                Err(ScreenError::InvalidInput(format!(
                    "tecla desconhecida: '{part}'"
                )))
            }
        }
    }
}

/// Resultado de redimensionamento mantendo proporcao (nunca amplia).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaledImageInfo {
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub scale: f64,
}

/// Redimensiona imagem RGBA para largura maxima `max_width` mantendo proporcao (nunca amplia).
pub fn resize_for_screenshot(img: RgbaImage, max_width: u32) -> (DynamicImage, ScaledImageInfo) {
    let orig_w = img.width().max(1);
    let orig_h = img.height().max(1);
    let dyn_img = DynamicImage::ImageRgba8(img);

    if orig_w <= max_width {
        return (
            dyn_img,
            ScaledImageInfo {
                width: orig_w,
                height: orig_h,
                original_width: orig_w,
                original_height: orig_h,
                scale: 1.0,
            },
        );
    }

    let scale = f64::from(max_width) / f64::from(orig_w);
    let new_w = max_width;
    let new_h = ((f64::from(orig_h) * scale).round() as u32).max(1);
    let resized = dyn_img.resize_exact(new_w, new_h, FilterType::Triangle);

    (
        resized,
        ScaledImageInfo {
            width: new_w,
            height: new_h,
            original_width: orig_w,
            original_height: orig_h,
            scale,
        },
    )
}

/// Converte coordenadas do espaco da ultima screenshot para pixels reais da tela.
pub fn map_click_coordinates(
    x: i32,
    y: i32,
    last_shot: Option<ScaledImageInfo>,
) -> Result<(i32, i32), ScreenError> {
    if x < 0 || y < 0 {
        return Err(ScreenError::InvalidInput(format!(
            "coordenadas negativas nao permitidas: ({x}, {y})"
        )));
    }

    let Some(shot) = last_shot else {
        return Err(ScreenError::InvalidInput(
            "sem screenshot anterior: capture a tela antes de clicar".to_string(),
        ));
    };

    if x as u32 >= shot.width || y as u32 >= shot.height {
        return Err(ScreenError::InvalidInput(format!(
            "coordenadas ({x}, {y}) fora dos limites da screenshot ({}x{})",
            shot.width, shot.height
        )));
    }

    let inv_scale = if shot.scale > 0.0 {
        1.0 / shot.scale
    } else {
        1.0
    };
    let rx = ((f64::from(x) * inv_scale).round() as i32)
        .clamp(0, shot.original_width.saturating_sub(1) as i32);
    let ry = ((f64::from(y) * inv_scale).round() as i32)
        .clamp(0, shot.original_height.saturating_sub(1) as i32);
    Ok((rx, ry))
}

/// Trait de captura de tela para permitir testes sem display.
pub trait ScreenCapture: Send {
    fn capture(&mut self, target: CaptureTarget) -> Result<RgbaImage, ScreenError>;
    /// Canto superior esquerdo da ultima captura na tela (clique e absoluto).
    fn origin(&self) -> (i32, i32) {
        (0, 0)
    }
    /// Posicao atual da janela ativa, consultada de novo no momento do clique:
    /// a janela pode ter se movido depois da screenshot. `None` quando nao ha
    /// como saber (ou quando o alvo nao e a janela ativa).
    fn active_origin(&mut self) -> Option<(i32, i32)> {
        None
    }
}

/// Trait de driver de mouse/teclado para permitir testes sem display.
pub trait InputDriver: Send {
    fn mouse_click(&mut self, x: i32, y: i32, button: MouseButton) -> Result<(), ScreenError>;
    /// Digita o texto e devolve quantos caracteres foram digitados. Chama
    /// `keep_going` antes de cada caractere: quando ele devolve `false` (o
    /// usuario revogou o nivel no meio da digitacao), para e devolve o progresso.
    fn type_text(
        &mut self,
        text: &str,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<usize, ScreenError>;
    fn key_press(&mut self, combo: &KeyCombo) -> Result<(), ScreenError>;
    /// Move o cursor ate o ponto, sem clicar (passar o mouse por cima).
    fn mouse_move(&mut self, _x: i32, _y: i32) -> Result<(), ScreenError> {
        Err(ScreenError::PlatformUnsupported("mover o mouse nao suportado".to_string()))
    }
    /// Segura o botao no ponto por `ms` e solta (clicar e segurar).
    fn mouse_hold(&mut self, _x: i32, _y: i32, _button: MouseButton, _ms: u64) -> Result<(), ScreenError> {
        Err(ScreenError::PlatformUnsupported("segurar o botao nao suportado".to_string()))
    }
    /// Segura todas as teclas apertadas por `ms` e solta (andar em jogo, mover um personagem).
    /// Para antes se `keep_going` devolver `false`; as teclas sao sempre soltas.
    fn key_hold(&mut self, _keys: &[HoldKey], _ms: u64, _keep_going: &dyn Fn() -> bool) -> Result<(), ScreenError> {
        Err(ScreenError::PlatformUnsupported("segurar teclas nao suportado".to_string()))
    }
    /// Duplo clique com o botao esquerdo (dois cliques rapidos no mesmo ponto).
    fn mouse_double_click(&mut self, _x: i32, _y: i32) -> Result<(), ScreenError> {
        Err(ScreenError::PlatformUnsupported("duplo clique nao suportado".to_string()))
    }
    /// Gira a roda do mouse sobre o ponto: `dy` > 0 desce, `dx` > 0 vai para a direita (em "cliques" da roda).
    fn mouse_scroll(&mut self, _x: i32, _y: i32, _dx: i32, _dy: i32) -> Result<(), ScreenError> {
        Err(ScreenError::PlatformUnsupported("rolagem nao suportada".to_string()))
    }
    /// Segura o botao esquerdo em (x1, y1), arrasta ate (x2, y2) e solta.
    fn mouse_drag(&mut self, _x1: i32, _y1: i32, _x2: i32, _y2: i32) -> Result<(), ScreenError> {
        Err(ScreenError::PlatformUnsupported("arrastar nao suportado".to_string()))
    }
}

/// Implementacao real usando `xcap`.
#[derive(Default)]
pub struct XcapCapture {
    origin: (i32, i32),
}

impl ScreenCapture for XcapCapture {
    fn capture(&mut self, target: CaptureTarget) -> Result<RgbaImage, ScreenError> {
        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err(ScreenError::PlatformUnsupported(
                "nenhum servidor grafico detectado (DISPLAY/WAYLAND_DISPLAY ausentes)".to_string(),
            ));
        }

        match target {
            CaptureTarget::Screen => {
                let monitors = xcap::Monitor::all().map_err(map_xcap_error)?;
                let monitor = monitors
                    .iter()
                    .find(|m| m.is_primary())
                    .or_else(|| monitors.first())
                    .ok_or_else(|| {
                        ScreenError::PlatformUnsupported("nenhum monitor encontrado".to_string())
                    })?;
                self.origin = (monitor.x(), monitor.y());
                monitor.capture_image().map_err(map_xcap_error)
            }
            CaptureTarget::ActiveWindow => {
                let active = find_active_window()?;
                self.origin = (active.x(), active.y());
                active.capture_image().map_err(map_xcap_error)
            }
        }
    }

    fn origin(&self) -> (i32, i32) {
        self.origin
    }

    fn active_origin(&mut self) -> Option<(i32, i32)> {
        find_active_window().ok().map(|w| (w.x(), w.y()))
    }
}

/// Janela focada atual (nao minimizada, com tamanho): usada na captura e de
/// novo no momento do clique, porque a janela pode ter se movido depois da
/// screenshot.
fn find_active_window() -> Result<xcap::Window, ScreenError> {
    let windows = xcap::Window::all().map_err(map_xcap_error)?;
    windows
        .into_iter()
        .find(|w| w.is_focused() && !w.is_minimized() && w.width() > 0 && w.height() > 0)
        .ok_or_else(|| ScreenError::CaptureFailed("nenhuma janela ativa encontrada".to_string()))
}

fn map_xcap_error(err: xcap::XCapError) -> ScreenError {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("wayland") || lower.contains("display") || lower.contains("portal") {
        ScreenError::PlatformUnsupported(msg)
    } else {
        ScreenError::CaptureFailed(msg)
    }
}

/// Implementacao real usando `enigo`.
pub struct EnigoInputDriver;

impl EnigoInputDriver {
    fn open() -> Result<enigo::Enigo, ScreenError> {
        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_none() {
            return Err(ScreenError::PlatformUnsupported(
                "input requer X11/XWayland (DISPLAY ausente)".to_string(),
            ));
        }
        enigo::Enigo::new(&enigo::Settings::default())
            .map_err(|e| ScreenError::PlatformUnsupported(format!("enigo init falhou: {e}")))
    }
}

/// Tecla do `enigo` para uma tecla do protocolo.
fn token_to_key(token: &KeyToken) -> enigo::Key {
    use enigo::Key;
    match *token {
        KeyToken::Enter => Key::Return,
        KeyToken::Escape => Key::Escape,
        KeyToken::Tab => Key::Tab,
        KeyToken::Backspace => Key::Backspace,
        KeyToken::Delete => Key::Delete,
        KeyToken::Space => Key::Space,
        KeyToken::Up => Key::UpArrow,
        KeyToken::Down => Key::DownArrow,
        KeyToken::Left => Key::LeftArrow,
        KeyToken::Right => Key::RightArrow,
        KeyToken::Home => Key::Home,
        KeyToken::End => Key::End,
        KeyToken::PageUp => Key::PageUp,
        KeyToken::PageDown => Key::PageDown,
        KeyToken::Function(1) => Key::F1,
        KeyToken::Function(2) => Key::F2,
        KeyToken::Function(3) => Key::F3,
        KeyToken::Function(4) => Key::F4,
        KeyToken::Function(5) => Key::F5,
        KeyToken::Function(6) => Key::F6,
        KeyToken::Function(7) => Key::F7,
        KeyToken::Function(8) => Key::F8,
        KeyToken::Function(9) => Key::F9,
        KeyToken::Function(10) => Key::F10,
        KeyToken::Function(11) => Key::F11,
        KeyToken::Function(_) => Key::F12,
        KeyToken::Char(c) => Key::Unicode(c),
    }
}

fn modifier_to_key(m: &ModifierKey) -> enigo::Key {
    use enigo::Key;
    match m {
        ModifierKey::Ctrl => Key::Control,
        ModifierKey::Shift => Key::Shift,
        ModifierKey::Alt => Key::Alt,
        ModifierKey::Meta => Key::Meta,
    }
}

/// Desliza o cursor de onde ele esta ate (x, y), em passos, e espera o alvo assentar.
fn glide_to(enigo: &mut enigo::Enigo, x: i32, y: i32) -> Result<(), ScreenError> {
    use enigo::{Coordinate, Mouse};
    let (sx, sy) = enigo.location().unwrap_or((x, y));
    let steps = 12;
    for i in 1..=steps {
        let k = i as f32 / steps as f32;
        // Ease-out leve: rapido no comeco, devagar chegando no alvo.
        let e = 1.0 - (1.0 - k) * (1.0 - k);
        let cx = sx + ((x - sx) as f32 * e) as i32;
        let cy = sy + ((y - sy) as f32 * e) as i32;
        enigo
            .move_mouse(cx, cy, Coordinate::Abs)
            .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    enigo
        .move_mouse(x, y, Coordinate::Abs)
        .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
    std::thread::sleep(std::time::Duration::from_millis(80));
    Ok(())
}

impl InputDriver for EnigoInputDriver {
    fn mouse_move(&mut self, x: i32, y: i32) -> Result<(), ScreenError> {
        let mut enigo = Self::open()?;
        glide_to(&mut enigo, x, y)
    }

    fn mouse_hold(&mut self, x: i32, y: i32, button: MouseButton, ms: u64) -> Result<(), ScreenError> {
        use enigo::{Button, Direction, Mouse};
        let mut enigo = Self::open()?;
        glide_to(&mut enigo, x, y)?;
        let btn = match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
        };
        enigo
            .button(btn, Direction::Press)
            .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
        std::thread::sleep(std::time::Duration::from_millis(ms));
        // Solta sempre: o botao nao pode ficar preso.
        enigo
            .button(btn, Direction::Release)
            .map_err(|e| ScreenError::InputFailed(e.to_string()))
    }

    fn key_hold(&mut self, keys: &[HoldKey], ms: u64, keep_going: &dyn Fn() -> bool) -> Result<(), ScreenError> {
        use enigo::{Direction, Keyboard};
        let mut enigo = Self::open()?;
        let mut pressed = Vec::new();
        let mut result = Ok(());
        for k in keys {
            let key = match k {
                HoldKey::Modifier(m) => modifier_to_key(m),
                HoldKey::Key(t) => token_to_key(t),
            };
            match enigo.key(key, Direction::Press) {
                Ok(()) => pressed.push(key),
                Err(e) => {
                    result = Err(ScreenError::InputFailed(e.to_string()));
                    break;
                }
            }
        }
        if result.is_ok() {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while keep_going() {
                let left = end.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                std::thread::sleep(left.min(std::time::Duration::from_millis(50)));
            }
        }
        // Solta tudo, mesmo se uma tecla falhou ou o nivel foi revogado.
        for k in pressed.iter().rev() {
            let _ = enigo.key(*k, Direction::Release);
        }
        result
    }

    fn mouse_double_click(&mut self, x: i32, y: i32) -> Result<(), ScreenError> {
        use enigo::{Button, Direction, Mouse};
        let mut enigo = Self::open()?;
        glide_to(&mut enigo, x, y)?;
        for _ in 0..2 {
            enigo
                .button(Button::Left, Direction::Click)
                .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        Ok(())
    }

    fn mouse_scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> Result<(), ScreenError> {
        use enigo::{Axis, Mouse};
        let mut enigo = Self::open()?;
        glide_to(&mut enigo, x, y)?;
        if dy != 0 {
            enigo
                .scroll(dy, Axis::Vertical)
                .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
        }
        if dx != 0 {
            enigo
                .scroll(dx, Axis::Horizontal)
                .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
        }
        Ok(())
    }

    fn mouse_drag(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> Result<(), ScreenError> {
        use enigo::{Button, Direction, Mouse};
        let mut enigo = Self::open()?;
        glide_to(&mut enigo, x1, y1)?;
        enigo
            .button(Button::Left, Direction::Press)
            .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
        std::thread::sleep(std::time::Duration::from_millis(80));
        // Solta o botao mesmo se o movimento falhar no meio: senao ele fica preso.
        let moved = glide_to(&mut enigo, x2, y2);
        let released = enigo
            .button(Button::Left, Direction::Release)
            .map_err(|e| ScreenError::InputFailed(e.to_string()));
        moved.and(released)
    }

    fn mouse_click(&mut self, x: i32, y: i32, button: MouseButton) -> Result<(), ScreenError> {
        use enigo::{Button, Direction, Mouse};
        let mut enigo = Self::open()?;
        glide_to(&mut enigo, x, y)?;
        let btn = match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
        };
        enigo
            .button(btn, Direction::Click)
            .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
        Ok(())
    }

    fn type_text(&mut self, text: &str, keep_going: &dyn Fn() -> bool) -> Result<usize, ScreenError> {
        use enigo::Keyboard;
        let mut enigo = Self::open()?;
        // Digitacao humana e precisa: letra por letra, com um atraso curto,
        // em vez de jogar o texto inteiro de uma vez. O usuario ve o texto
        // aparecendo e o campo tem tempo de acompanhar cada tecla. Textos
        // muito longos digitam mais rapido para nao travar o teste.
        // `keep_going` e conferido antes de cada tecla: se o usuario revogar
        // "Observar e agir" no meio, a digitacao para na tecla seguinte.
        let delay_ms = if text.chars().count() > 60 { 8 } else { 30 };
        let mut buf = [0u8; 4];
        let mut typed = 0usize;
        for ch in text.chars() {
            if !keep_going() {
                break;
            }
            enigo
                .text(ch.encode_utf8(&mut buf))
                .map_err(|e| ScreenError::InputFailed(e.to_string()))?;
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            typed += 1;
        }
        Ok(typed)
    }

    fn key_press(&mut self, combo: &KeyCombo) -> Result<(), ScreenError> {
        use enigo::{Direction, Key, Keyboard};
        let mut enigo = Self::open()?;

        let mod_keys: Vec<Key> = combo.modifiers.iter().map(modifier_to_key).collect();

        let main_key = token_to_key(&combo.key);

        // Solta sempre o que foi pressionado, mesmo se uma tecla falhar no meio.
        let mut pressed = Vec::new();
        let mut result = Ok(());
        for k in &mod_keys {
            match enigo.key(*k, Direction::Press) {
                Ok(()) => pressed.push(*k),
                Err(e) => {
                    result = Err(ScreenError::InputFailed(e.to_string()));
                    break;
                }
            }
        }
        if result.is_ok() {
            result = enigo
                .key(main_key, Direction::Click)
                .map_err(|e| ScreenError::InputFailed(e.to_string()));
        }
        for k in pressed.iter().rev() {
            let _ = enigo.key(*k, Direction::Release);
        }
        result
    }
}

/// Configuracao de inicializacao do servidor MCP.
#[derive(Debug, Clone)]
pub struct ScreenServerConfig {
    pub initial_level: SafetyLevel,
    pub level_file: Option<PathBuf>,
}

/// Servidor MCP de Computer Use testavel com doubles de captura/input.
pub struct ScreenMcpServer<C: ScreenCapture, I: InputDriver> {
    config: ScreenServerConfig,
    capture: C,
    input: I,
    last_shot: Option<ScaledImageInfo>,
    /// De onde veio a ultima screenshot: o clique na janela ativa reconfere a
    /// posicao da janela, porque ela pode ter se movido depois da captura.
    last_target: Option<CaptureTarget>,
    origin: (i32, i32),
    /// Teste de tela em andamento (`test_start` ... `test_finish`).
    test_run: Option<TestRun>,
}

impl ScreenMcpServer<XcapCapture, EnigoInputDriver> {
    pub fn new_system(config: ScreenServerConfig) -> Self {
        Self::new(config, XcapCapture::default(), EnigoInputDriver)
    }
}

impl<C: ScreenCapture, I: InputDriver> ScreenMcpServer<C, I> {
    pub fn new(config: ScreenServerConfig, capture: C, input: I) -> Self {
        Self {
            config,
            capture,
            input,
            last_shot: None,
            last_target: None,
            origin: (0, 0),
            test_run: None,
        }
    }

    /// Resolve o nivel atual: se `--level-file` esta configurado, ele vence `--level`
    /// e sempre opera em fail-closed (`Off` se ilegivel ou invalido).
    pub fn current_safety_level(&self) -> SafetyLevel {
        if let Some(path) = &self.config.level_file {
            read_level_file_fail_closed(path)
        } else {
            self.config.initial_level
        }
    }

    /// Processa um frame JSON-RPC 2.0 e retorna a resposta (ou `None` para notificacoes).
    pub fn handle_frame(&mut self, frame: Value) -> Option<Value> {
        // Sem `method` nao da para rotear; mas se ha `id`, e um request e o host
        // ficaria esperando para sempre. Devolve erro -32600 em vez de silencio.
        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            return frame.get("id").map(|id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32600, "message": "invalid request: method ausente"}
                })
            });
        };
        // Notificacoes nao recebem resposta
        let id = frame.get("id").cloned()?;

        match method {
            "initialize" => {
                let requested = frame
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_PROTOCOL_VERSION);
                let version = if requested == DEFAULT_PROTOCOL_VERSION || requested == "2024-10-07"
                {
                    requested
                } else {
                    DEFAULT_PROTOCOL_VERSION
                };
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": version,
                        "capabilities": {
                            "tools": {}
                        },
                        "serverInfo": {
                            "name": MCP_SERVER_NAME,
                            "version": MCP_SERVER_VERSION
                        }
                    }
                }))
            }
            "ping" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {}
            })),
            "tools/list" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": tool_definitions()
                }
            })),
            "tools/call" => {
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                let result = self.handle_tool_call(&params);
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }))
            }
            _ => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {method}")
                }
            })),
        }
    }

    /// Avisa a UI de que o agente esta usando a tela (ela mostra a borda azul). So conta quando
    /// o Computer Use esta ligado; sem arquivo de nivel nao ha UI para avisar.
    fn mark_activity(&self) {
        if let Some(level_file) = &self.config.level_file {
            if let Err(e) =
                std::fs::write(activity_file_path(level_file), now_unix_ms().to_string())
            {
                eprintln!("[muse-cowork-screen] nao foi possivel gravar arquivo de atividade: {e}");
            }
        }
    }

    /// Avisa a UI de onde o agente clicou (ela desenha o ponteiro azul); coordenada de tela.
    fn mark_click(&self, x: i32, y: i32) {
        if let Some(level_file) = &self.config.level_file {
            if let Err(e) = std::fs::write(
                click_file_path(level_file),
                format!("{x} {y} {}", now_unix_ms()),
            ) {
                eprintln!("[muse-cowork-screen] nao foi possivel gravar arquivo de clique: {e}");
            }
        }
    }

    fn handle_tool_call(&mut self, params: &Value) -> Value {
        let active = self.current_safety_level() != SafetyLevel::Off;
        if active {
            self.mark_activity();
        }
        let started = std::time::Instant::now();
        let result = self.run_tool_call(params);
        if active {
            self.mark_activity();
        }
        self.log_test_action(params, &result, started.elapsed());
        result
    }

    /// Com um passo de teste aberto, anota a acao feita (e o erro, se houve) no relatorio.
    fn log_test_action(&mut self, params: &Value, result: &Value, took: std::time::Duration) {
        let Some(run) = self.test_run.as_mut().filter(|r| r.has_open_step()) else {
            return;
        };
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        if name.starts_with("test_") {
            return;
        }
        let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        // O texto digitado nao vai para o relatorio (pode ser senha): so o tamanho.
        let summary = if name == "type_text" {
            let n = args.get("text").and_then(Value::as_str).map_or(0, |t| t.chars().count());
            format!("digitou {n} caracteres")
        } else {
            let mut a = args;
            if let Some(o) = a.as_object_mut() {
                o.remove("screenshot_after");
                o.remove("settle_ms");
            }
            a.to_string()
        };
        let error = (result.get("isError") == Some(&Value::Bool(true))).then(|| {
            result["content"][0]["text"].as_str().unwrap_or("erro").to_string()
        });
        run.log_action(ActionRec {
            tool: name.to_string(),
            summary,
            ms: took.as_millis() as u64,
            error,
        });
    }

    /// Captura para o relatorio (antes/depois): nao mexe no espaco de coordenadas dos cliques.
    fn report_jpeg(&mut self) -> Option<Vec<u8>> {
        let img = self.capture.capture(self.last_target.unwrap_or(CaptureTarget::Screen)).ok()?;
        let (resized, _) = resize_for_screenshot(img, MAX_SCREENSHOT_WIDTH);
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY)
            .encode_image(&resized.to_rgb8())
            .ok()?;
        Some(bytes)
    }

    fn call_test_start(&mut self, args: &Value) -> Value {
        let Some(name) = args.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()) else {
            return tool_error("parametro obrigatorio 'name' (nome do teste) ausente");
        };
        let cwd = match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => return tool_error(&format!("sem pasta de trabalho: {e}")),
        };
        // So dentro da pasta de trabalho: o agente nao escolhe onde o servidor escreve.
        let base = match args.get("dir").and_then(Value::as_str) {
            Some(d) => {
                let inside = std::fs::canonicalize(d)
                    .ok()
                    .zip(std::fs::canonicalize(&cwd).ok())
                    .is_some_and(|(want, root)| want.starts_with(root));
                if !inside {
                    return tool_error("'dir' precisa existir e ficar dentro da pasta de trabalho do servidor");
                }
                PathBuf::from(d)
            }
            None => cwd,
        };
        if let Some(old) = self.test_run.as_mut() {
            let _ = old.finish("encerrado porque outro teste comecou");
        }
        match TestRun::create(&base, name) {
            Ok(run) => {
                let dir = run.dir().display().to_string();
                self.test_run = Some(run);
                text_result(&format!("teste iniciado; relatorio em {dir}"))
            }
            Err(e) => tool_error(&format!("nao consegui criar a pasta do teste: {e}")),
        }
    }

    fn call_test_step(&mut self, args: &Value) -> Value {
        let (Some(desc), Some(expected)) = (
            args.get("description").and_then(Value::as_str).filter(|d| !d.trim().is_empty()),
            args.get("expected").and_then(Value::as_str).filter(|d| !d.trim().is_empty()),
        ) else {
            return tool_error("parametros obrigatorios 'description' e 'expected' ausentes");
        };
        if self.test_run.is_none() {
            return tool_error("nenhum teste aberto: chame test_start primeiro");
        }
        let before = self.report_jpeg();
        let Some(run) = self.test_run.as_mut() else {
            return tool_error("nenhum teste aberto: chame test_start primeiro");
        };
        match run.begin_step(desc, expected, before) {
            Ok((n, k)) => text_result(&format!("passo {n}, tentativa {k}: agora faca a acao e feche com test_result")),
            Err(e) => tool_error(&format!("falha ao gravar o passo: {e}")),
        }
    }

    fn call_test_result(&mut self, args: &Value) -> Value {
        let Some(status) = args.get("status").and_then(Value::as_str).and_then(TestStatus::parse) else {
            return tool_error("parametro 'status' deve ser 'pass' ou 'fail'");
        };
        let observed = args.get("observed").and_then(Value::as_str).unwrap_or("");
        if !self.test_run.as_ref().is_some_and(TestRun::has_open_step) {
            return tool_error("nenhum passo aberto: chame test_step primeiro");
        }
        let after = self.report_jpeg();
        let Some(run) = self.test_run.as_mut() else {
            return tool_error("nenhum teste aberto");
        };
        match run.end_step(status, observed, after) {
            Ok(Some(ms)) => text_result(&format!("passo gravado em {:.1} s", ms as f64 / 1000.0)),
            Ok(None) => tool_error("nenhum passo aberto"),
            Err(e) => tool_error(&format!("falha ao gravar o resultado: {e}")),
        }
    }

    fn call_test_finish(&mut self, args: &Value) -> Value {
        let Some(run) = self.test_run.as_mut() else {
            return tool_error("nenhum teste aberto");
        };
        let summary = args.get("summary").and_then(Value::as_str).unwrap_or("");
        if let Err(e) = run.finish(summary) {
            return tool_error(&format!("falha ao gravar o relatorio: {e}"));
        }
        let (p, f, n) = run.counts();
        let dir = run.dir().display().to_string();
        self.test_run = None;
        text_result(&format!("teste encerrado: {p} passaram, {f} falharam, {n} sem resultado; relatorio em {dir}"))
    }

    fn run_tool_call(&mut self, params: &Value) -> Value {
        let level = self.current_safety_level();
        if level == SafetyLevel::Off {
            return tool_error("Computer Use desligado (nivel Off, ou arquivo de nivel sem batida ha mais de 10 s)");
        }

        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        match name {
            "take_screenshot" => self.call_take_screenshot(&args),
            "wait" => self.call_wait(&args),
            "zoom" => self.call_zoom(&args),
            "mouse_click" | "mouse_move" | "mouse_scroll" | "mouse_drag" | "type_text" | "key_press" | "key_hold"
            | "test_start" | "test_step" | "test_result" | "test_finish" => {
                if level != SafetyLevel::ObserveAndAct {
                    return tool_error("acao de input bloqueada no nivel 'observe' (requer 'act')");
                }
                match name {
                    "mouse_click" => self.call_mouse_click(&args),
                    "test_start" => self.call_test_start(&args),
                    "test_step" => self.call_test_step(&args),
                    "test_result" => self.call_test_result(&args),
                    "test_finish" => self.call_test_finish(&args),
                    "mouse_move" => self.call_mouse_move(&args),
                    "key_hold" => self.call_key_hold(&args),
                    "mouse_scroll" => self.call_mouse_scroll(&args),
                    "mouse_drag" => self.call_mouse_drag(&args),
                    "type_text" => self.call_type_text(&args),
                    "key_press" => self.call_key_press(&args),
                    _ => unreachable!(),
                }
            }
            _ => tool_error(&format!("ferramenta desconhecida: '{name}'")),
        }
    }

    fn call_take_screenshot(&mut self, args: &Value) -> Value {
        let target_str = args
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or("screen");
        let target = match target_str {
            "screen" => CaptureTarget::Screen,
            "active_window" => CaptureTarget::ActiveWindow,
            other => {
                return tool_error(&format!(
                    "target invalido '{other}' (use 'screen' ou 'active_window')"
                ));
            }
        };

        self.shoot(target)
    }

    /// Captura, reduz, codifica e guarda o espaco de coordenadas da imagem devolvida.
    fn shoot(&mut self, target: CaptureTarget) -> Value {
        let raw_img = match self.capture.capture(target) {
            Ok(img) => img,
            Err(e) => return tool_error(&e.to_string()),
        };

        let (resized, info) = resize_for_screenshot(raw_img, MAX_SCREENSHOT_WIDTH);
        let rgb = resized.to_rgb8();
        let mut jpeg_bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_bytes, JPEG_QUALITY);
        if let Err(e) = encoder.encode_image(&rgb) {
            return tool_error(&format!("falha ao codificar JPEG: {e}"));
        }

        self.last_shot = Some(info);
        self.last_target = Some(target);
        self.origin = self.capture.origin();
        let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg_bytes);
        let meta = format!(
            "{}x{} original={}x{} scale={:.6}",
            info.width, info.height, info.original_width, info.original_height, info.scale
        );

        json!({
            "content": [
                {
                    "type": "image",
                    "data": b64,
                    "mimeType": "image/jpeg"
                },
                {
                    "type": "text",
                    "text": meta
                }
            ],
            "isError": false
        })
    }

    fn call_mouse_click(&mut self, args: &Value) -> Value {
        let Some(x) = args.get("x").and_then(Value::as_i64) else {
            return tool_error("parametro obrigatorio 'x' (inteiro) ausente");
        };
        let Some(y) = args.get("y").and_then(Value::as_i64) else {
            return tool_error("parametro obrigatorio 'y' (inteiro) ausente");
        };
        let button_str = args.get("button").and_then(Value::as_str).unwrap_or("left");
        let button = match button_str {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            other => {
                return tool_error(&format!(
                    "button invalido '{other}' (use 'left', 'right' ou 'middle')"
                ));
            }
        };

        let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) else {
            return tool_error("coordenadas fora do intervalo permitido");
        };
        let (rx, ry) = match map_click_coordinates(x, y, self.last_shot) {
            Ok(coords) => coords,
            Err(e) => return tool_error(&e.to_string()),
        };

        // A janela ativa pode ter se movido depois da screenshot: reconfere a
        // posicao agora, para o clique cair no ponto certo da janela atual.
        let mut origin = self.origin;
        if self.last_target == Some(CaptureTarget::ActiveWindow) {
            if let Some(fresh) = self.capture.active_origin() {
                origin = fresh;
                self.origin = fresh;
            }
        }

        let double = args.get("double").and_then(Value::as_bool).unwrap_or(false);
        let (ax, ay) = (rx.saturating_add(origin.0), ry.saturating_add(origin.1));
        let hold_ms = args.get("hold_ms").and_then(Value::as_u64).unwrap_or(0).min(MAX_WAIT_MS);
        let done = if double {
            if button != MouseButton::Left || hold_ms > 0 {
                return tool_error("duplo clique so existe com o botao esquerdo e sem 'hold_ms'");
            }
            self.input.mouse_double_click(ax, ay)
        } else if hold_ms > 0 {
            self.input.mouse_hold(ax, ay, button, hold_ms)
        } else {
            self.input.mouse_click(ax, ay, button)
        };
        if let Err(e) = done {
            return tool_error(&e.to_string());
        }

        self.mark_click(
            rx.saturating_add(origin.0),
            ry.saturating_add(origin.1),
        );
        let kind = if double {
            "duplo clique"
        } else if hold_ms > 0 {
            "clique segurado"
        } else {
            "clique"
        };
        let done = json!({
            "content": [{"type": "text", "text": format!("{kind} {button_str} em ({rx}, {ry})")}],
            "isError": false
        });
        self.with_screenshot_after(done, args, 400)
    }

    /// Converte um ponto do espaco da ultima screenshot para a tela, ja somando a origem da janela.
    fn resolve_point(&mut self, x: i64, y: i64) -> Result<(i32, i32), String> {
        let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) else {
            return Err("coordenadas fora do intervalo permitido".to_string());
        };
        let (rx, ry) = map_click_coordinates(x, y, self.last_shot).map_err(|e| e.to_string())?;
        let mut origin = self.origin;
        if self.last_target == Some(CaptureTarget::ActiveWindow) {
            if let Some(fresh) = self.capture.active_origin() {
                origin = fresh;
                self.origin = fresh;
            }
        }
        Ok((rx.saturating_add(origin.0), ry.saturating_add(origin.1)))
    }

    /// Acoes devolvem, por padrao, uma nova screenshot depois de `settle_ms` (padrao 400; 200 em tecla): o agente ve o
    /// resultado sem pedir outra captura, e as coordenadas seguintes ja valem para a imagem mais nova.
    /// `screenshot_after: false` desliga. Falha na captura nao desfaz a acao: vira um aviso no texto.
    fn with_screenshot_after(&mut self, mut result: Value, args: &Value, default_settle: u64) -> Value {
        if !args.get("screenshot_after").and_then(Value::as_bool).unwrap_or(true) {
            return result;
        }
        let Some(target) = self.last_target else {
            return result;
        };
        let settle = args.get("settle_ms").and_then(Value::as_u64).unwrap_or(default_settle).min(MAX_WAIT_MS);
        std::thread::sleep(std::time::Duration::from_millis(settle));
        let shot = self.shoot(target);
        if let (Some(list), Some(extra)) = (
            result.get_mut("content").and_then(Value::as_array_mut),
            shot.get("content").and_then(Value::as_array),
        ) {
            if shot.get("isError") == Some(&Value::Bool(true)) {
                list.push(json!({"type": "text", "text": "aviso: acao feita, mas a nova captura falhou"}));
            } else {
                list.extend(extra.iter().cloned());
            }
        }
        result
    }

    fn call_mouse_scroll(&mut self, args: &Value) -> Value {
        let (Some(x), Some(y)) = (
            args.get("x").and_then(Value::as_i64),
            args.get("y").and_then(Value::as_i64),
        ) else {
            return tool_error("parametros obrigatorios 'x' e 'y' (inteiros)");
        };
        let amount = args.get("amount").and_then(Value::as_i64).unwrap_or(3).clamp(1, 50) as i32;
        let (dx, dy) = match args.get("direction").and_then(Value::as_str).unwrap_or("down") {
            "down" => (0, amount),
            "up" => (0, -amount),
            "right" => (amount, 0),
            "left" => (-amount, 0),
            other => {
                return tool_error(&format!(
                    "direction invalida '{other}' (use up, down, left ou right)"
                ))
            }
        };
        let (px, py) = match self.resolve_point(x, y) {
            Ok(p) => p,
            Err(e) => return tool_error(&e),
        };
        if let Err(e) = self.input.mouse_scroll(px, py, dx, dy) {
            return tool_error(&e.to_string());
        }
        self.mark_click(px, py);
        let done = json!({
            "content": [{"type": "text", "text": format!("rolagem de {amount} em ({x}, {y})")}],
            "isError": false
        });
        self.with_screenshot_after(done, args, 400)
    }

    fn call_mouse_drag(&mut self, args: &Value) -> Value {
        let get = |k: &str| args.get(k).and_then(Value::as_i64);
        let (Some(x1), Some(y1), Some(x2), Some(y2)) = (get("x1"), get("y1"), get("x2"), get("y2")) else {
            return tool_error("parametros obrigatorios 'x1', 'y1', 'x2' e 'y2' (inteiros)");
        };
        let (ax, ay) = match self.resolve_point(x1, y1) {
            Ok(p) => p,
            Err(e) => return tool_error(&e),
        };
        let (bx, by) = match self.resolve_point(x2, y2) {
            Ok(p) => p,
            Err(e) => return tool_error(&e),
        };
        if let Err(e) = self.input.mouse_drag(ax, ay, bx, by) {
            return tool_error(&e.to_string());
        }
        self.mark_click(bx, by);
        let done = json!({
            "content": [{"type": "text", "text": format!("arrastado de ({x1}, {y1}) para ({x2}, {y2})")}],
            "isError": false
        });
        self.with_screenshot_after(done, args, 400)
    }

    /// Espera a tela assentar (ate 10 s); nao mexe em nada.
    fn call_wait(&mut self, args: &Value) -> Value {
        let Some(ms) = args.get("ms").and_then(Value::as_u64) else {
            return tool_error("parametro obrigatorio 'ms' (inteiro, ate 10000) ausente");
        };
        let ms = ms.min(MAX_WAIT_MS);
        std::thread::sleep(std::time::Duration::from_millis(ms));
        json!({
            "content": [{"type": "text", "text": format!("esperou {ms} ms")}],
            "isError": false
        })
    }

    /// Recorte da tela em resolucao cheia, com as coordenadas da ultima screenshot. Serve para ler texto
    /// pequeno e conferir um detalhe sem mudar o espaco de coordenadas dos cliques.
    fn call_zoom(&mut self, args: &Value) -> Value {
        let get = |k: &str| args.get(k).and_then(Value::as_i64);
        let (Some(x), Some(y), Some(w), Some(h)) = (get("x"), get("y"), get("width"), get("height")) else {
            return tool_error("parametros obrigatorios 'x', 'y', 'width' e 'height' (inteiros)");
        };
        let (Some(shot), Some(target)) = (self.last_shot, self.last_target) else {
            return tool_error("sem screenshot anterior: capture a tela antes de ampliar");
        };
        if x < 0 || y < 0 || w <= 0 || h <= 0 {
            return tool_error("regiao invalida: x, y >= 0 e width, height > 0");
        }
        let img = match self.capture.capture(target) {
            Ok(i) => i,
            Err(e) => return tool_error(&e.to_string()),
        };
        // Ponta a ponta na imagem original: a regiao vem no espaco da screenshot reduzida.
        let inv = if shot.scale > 0.0 { 1.0 / shot.scale } else { 1.0 };
        let sx = ((x as f64) * inv).round() as u32;
        let sy = ((y as f64) * inv).round() as u32;
        let sw = (((w as f64) * inv).round() as u32).max(1);
        let sh = (((h as f64) * inv).round() as u32).max(1);
        if sx >= img.width() || sy >= img.height() {
            return tool_error("regiao fora da tela");
        }
        let sw = sw.min(img.width() - sx);
        let sh = sh.min(img.height() - sy);
        let crop = image::imageops::crop_imm(&img, sx, sy, sw, sh).to_image();
        let (resized, _) = resize_for_screenshot(crop, MAX_SCREENSHOT_WIDTH);
        let mut jpeg_bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_bytes, JPEG_QUALITY);
        if let Err(e) = encoder.encode_image(&resized.to_rgb8()) {
            return tool_error(&format!("falha ao codificar JPEG: {e}"));
        }
        json!({
            "content": [
                {"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(jpeg_bytes), "mimeType": "image/jpeg"},
                {"type": "text", "text": format!("recorte de ({x}, {y}) {w}x{h} em resolucao cheia; coordenadas de clique continuam as da ultima screenshot")}
            ],
            "isError": false
        })
    }

    fn call_type_text(&mut self, args: &Value) -> Value {
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return tool_error("parametro obrigatorio 'text' (string) ausente");
        };
        let total = text.chars().count();
        if total > MAX_TYPE_TEXT_CHARS {
            return tool_error(&format!(
                "texto excede limite de {MAX_TYPE_TEXT_CHARS} caracteres"
            ));
        }
        // O nivel e reconferido antes de cada tecla (fail-closed via
        // `read_level_file_fail_closed`): se o usuario revogar "Observar e
        // agir" no meio, a digitacao para na tecla seguinte em vez de
        // continuar ate o fim — e a resposta diz quantos caracteres sairam.
        // Copia o necesario para o fechamento nao pedir `self` emprestado
        // junto com o driver de input.
        let keep_going = self.act_level_check();
        match self.input.type_text(text, &*keep_going) {
            Ok(n) if n >= total => json!({
                "content": [{"type": "text", "text": format!("digitado {total} caracteres")}],
                "isError": false
            }),
            Ok(n) => tool_error(&format!(
                "digitacao interrompida apos {n} de {total} caracteres: nivel de Computer Use revogado durante a digitacao"
            )),
            Err(e) => tool_error(&e.to_string()),
        }
    }

    /// Confere, a cada chamada, se o nivel ainda e "Observar e agir" (fail-closed). Serve a acoes
    /// longas (digitar, segurar tecla) pararem quando o usuario revoga o nivel no meio delas.
    fn act_level_check(&self) -> Box<dyn Fn() -> bool> {
        let level_file = self.config.level_file.clone();
        let initial = self.config.initial_level;
        Box::new(move || match &level_file {
            Some(path) => read_level_file_fail_closed(path) == SafetyLevel::ObserveAndAct,
            None => initial == SafetyLevel::ObserveAndAct,
        })
    }

    fn call_mouse_move(&mut self, args: &Value) -> Value {
        let (Some(x), Some(y)) = (
            args.get("x").and_then(Value::as_i64),
            args.get("y").and_then(Value::as_i64),
        ) else {
            return tool_error("parametros obrigatorios 'x' e 'y' (inteiros)");
        };
        let (px, py) = match self.resolve_point(x, y) {
            Ok(p) => p,
            Err(e) => return tool_error(&e),
        };
        if let Err(e) = self.input.mouse_move(px, py) {
            return tool_error(&e.to_string());
        }
        let done = json!({
            "content": [{"type": "text", "text": format!("mouse movido para ({x}, {y})")}],
            "isError": false
        });
        self.with_screenshot_after(done, args, 300)
    }

    /// Segura teclas apertadas por `ms` (padrao 500, ate 10 s): andar em jogo, mover personagem, rolar com seta.
    fn call_key_hold(&mut self, args: &Value) -> Value {
        let Some(list) = args.get("keys").and_then(Value::as_array).filter(|l| !l.is_empty() && l.len() <= 6) else {
            return tool_error("parametro 'keys' deve ser uma lista de 1 a 6 teclas (ex.: [\"w\", \"shift\"])");
        };
        let mut keys = Vec::new();
        for k in list {
            let Some(name) = k.as_str() else {
                return tool_error("cada item de 'keys' deve ser texto");
            };
            match parse_hold_key(name) {
                Ok(h) => keys.push(h),
                Err(e) => return tool_error(&e.to_string()),
            }
        }
        let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(500).clamp(1, MAX_WAIT_MS);
        let keep_going = self.act_level_check();
        if let Err(e) = self.input.key_hold(&keys, ms, &*keep_going) {
            return tool_error(&e.to_string());
        }
        if !keep_going() {
            return tool_error("tecla solta antes do fim: nivel de Computer Use revogado");
        }
        let done = json!({
            "content": [{"type": "text", "text": format!("segurou {} por {ms} ms", list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("+"))}],
            "isError": false
        });
        self.with_screenshot_after(done, args, 200)
    }

    fn call_key_press(&mut self, args: &Value) -> Value {
        let Some(key_str) = args.get("key").and_then(Value::as_str) else {
            return tool_error("parametro obrigatorio 'key' (string) ausente");
        };
        let combo = match parse_key_combo(key_str) {
            Ok(c) => c,
            Err(e) => return tool_error(&e.to_string()),
        };
        if let Err(e) = self.input.key_press(&combo) {
            return tool_error(&e.to_string());
        }
        let done = json!({
            "content": [{"type": "text", "text": format!("tecla enviada: {key_str}")}],
            "isError": false
        });
        self.with_screenshot_after(done, args, 200)
    }

    /// Loop principal stdio: le uma linha JSON-RPC por vez, escreve apenas frames no stdout.
    pub fn run_stdio(&mut self) -> io::Result<()> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut out = stdout.lock();

        for line in stdin.lock().lines() {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("[muse-cowork-screen] erro lendo stdin: {e}");
                    break;
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let frame: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    let err_frame = json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": {"code": -32700, "message": format!("parse error: {e}")}
                    });
                    writeln!(out, "{err_frame}")?;
                    out.flush()?;
                    continue;
                }
            };
            if let Some(reply) = self.handle_frame(frame) {
                writeln!(out, "{reply}")?;
                out.flush()?;
            }
        }
        Ok(())
    }
}

/// Arquivo (ao lado do arquivo de nivel) onde o servidor grava a hora da ultima ferramenta usada.
pub fn activity_file_path(level_file: &Path) -> PathBuf {
    level_file.with_extension("activity")
}

/// O app "bate" no arquivo de nivel a cada poucos segundos; sem batida o app morreu e o nivel vale `Off`.
pub const LEVEL_FILE_STALE: std::time::Duration = std::time::Duration::from_secs(10);

/// Arquivo onde o servidor grava o ultimo clique: "x y hora_em_ms".
pub fn click_file_path(level_file: &Path) -> PathBuf {
    level_file.with_extension("click")
}

/// Le o conteudo do arquivo de clique: `(x, y, hora_em_ms)`.
pub fn parse_click(stamp: &str) -> Option<(i32, i32, u128)> {
    let mut it = stamp.split_whitespace();
    let x = it.next()?.parse().ok()?;
    let y = it.next()?.parse().ok()?;
    let at = it.next()?.parse().ok()?;
    it.next().is_none().then_some((x, y, at))
}

pub fn now_unix_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// `stamp` e o conteudo do arquivo de atividade; vale se for de menos de `window_ms` atras.
pub fn activity_is_recent(stamp: &str, now_ms: u128, window_ms: u128) -> bool {
    stamp
        .trim()
        .parse::<u128>()
        .is_ok_and(|t| now_ms.saturating_sub(t) < window_ms)
}

pub fn read_level_file_fail_closed(path: &Path) -> SafetyLevel {
    let fresh = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < LEVEL_FILE_STALE);
    if !fresh {
        return SafetyLevel::Off;
    }
    match std::fs::read_to_string(path) {
        Ok(content) => SafetyLevel::parse_strict(&content).unwrap_or(SafetyLevel::Off),
        Err(_) => SafetyLevel::Off,
    }
}

fn text_result(msg: &str) -> Value {
    json!({"content": [{"type": "text", "text": msg}], "isError": false})
}

fn tool_error(msg: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": msg}],
        "isError": true
    })
}

/// Parametros comuns das acoes: devolvem uma nova screenshot por padrao.
fn after_props() -> Value {
    json!({
        "screenshot_after": {"type": "boolean", "default": true, "description": "devolve uma nova screenshot depois da acao (as proximas coordenadas valem para ela)"},
        "settle_ms": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_MS, "default": 400, "description": "espera antes da nova screenshot, para a tela assentar (padrao 200 em key_press)"}
    })
}

/// Sempre lista todas as ferramentas: o host le a lista uma vez, ao subir o servidor, entao
/// esconder ferramentas por nivel faria trocar o nivel no app nao valer para a sessao aberta.
/// Quem barra e o `tools/call`, que confere o nivel a cada chamada.
fn tool_definitions() -> Vec<Value> {
    let mut tools = vec![json!({
        "name": "take_screenshot",
        "description": "Captura a tela principal ou janela ativa, redimensionada para no maximo 1280px de largura em JPEG.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "target": {
                    "type": "string",
                    "enum": ["screen", "active_window"],
                    "default": "screen"
                }
            },
            "additionalProperties": false
        }
    })];

    tools.push(json!({
        "name": "mouse_click",
        "description": "Desliza o cursor de forma visivel ate o ponto e clica, usando coordenadas no espaco da ultima screenshot. Prefira clicar com o mouse a abrir coisas pelo teclado, para o usuario ver o cursor mexendo. Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "x": {"type": "integer", "minimum": 0},
                "y": {"type": "integer", "minimum": 0},
                "button": {
                    "type": "string",
                    "enum": ["left", "right", "middle"],
                    "default": "left"
                },
                "double": {"type": "boolean", "default": false, "description": "duplo clique (so botao esquerdo)"},
                "hold_ms": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_MS, "default": 0, "description": "segura o botao apertado por este tempo antes de soltar (clicar e segurar)"},
                "screenshot_after": after_props()["screenshot_after"],
                "settle_ms": after_props()["settle_ms"]
            },
            "required": ["x", "y"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "type_text",
        "description": "Digita texto no foco atual, letra por letra, como uma pessoa (maximo 10000 caracteres). Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "maxLength": MAX_TYPE_TEXT_CHARS}
            },
            "required": ["text"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "key_press",
        "description": "Pressiona tecla ou combinacao (ex.: Enter, Escape, ctrl+c, ctrl+shift+t, alt+f4). Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "key": {"type": "string", "minLength": 1},
                "screenshot_after": after_props()["screenshot_after"],
                "settle_ms": after_props()["settle_ms"]
            },
            "required": ["key"],
            "additionalProperties": false
        }
    }));

    tools.push(json!({
        "name": "mouse_move",
        "description": "Move o cursor ate o ponto sem clicar (menus e dicas que abrem ao passar o mouse), coordenadas da ultima screenshot. Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "x": {"type": "integer", "minimum": 0},
                "y": {"type": "integer", "minimum": 0},
                "screenshot_after": after_props()["screenshot_after"],
                "settle_ms": after_props()["settle_ms"]
            },
            "required": ["x", "y"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "key_hold",
        "description": "Segura teclas apertadas por 'ms' e solta: andar em jogos e sites (w a s d, setas), correr com shift, empurrar um personagem. Use no lugar de key_press quando o programa precisa da tecla apertada ao longo do tempo. Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "keys": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 6, "description": "teclas ao mesmo tempo, cada uma sozinha: w, up, space, shift"},
                "ms": {"type": "integer", "minimum": 1, "maximum": MAX_WAIT_MS, "default": 500},
                "screenshot_after": after_props()["screenshot_after"],
                "settle_ms": after_props()["settle_ms"]
            },
            "required": ["keys"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "mouse_scroll",
        "description": "Gira a roda do mouse sobre o ponto (coordenadas da ultima screenshot). Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "x": {"type": "integer", "minimum": 0},
                "y": {"type": "integer", "minimum": 0},
                "direction": {"type": "string", "enum": ["up", "down", "left", "right"], "default": "down"},
                "amount": {"type": "integer", "minimum": 1, "maximum": 50, "default": 3, "description": "cliques da roda"},
                "screenshot_after": after_props()["screenshot_after"],
                "settle_ms": after_props()["settle_ms"]
            },
            "required": ["x", "y"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "mouse_drag",
        "description": "Arrasta com o botao esquerdo de (x1, y1) ate (x2, y2), coordenadas da ultima screenshot. Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "x1": {"type": "integer", "minimum": 0},
                "y1": {"type": "integer", "minimum": 0},
                "x2": {"type": "integer", "minimum": 0},
                "y2": {"type": "integer", "minimum": 0},
                "screenshot_after": after_props()["screenshot_after"],
                "settle_ms": after_props()["settle_ms"]
            },
            "required": ["x1", "y1", "x2", "y2"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "test_start",
        "description": "Abre um teste de tela e cria a pasta do relatorio (.muse-tests/<data>-<nome>/ com report.md e report.json). Use test_step para cada passo. Exige o nivel 'Observar e agir'.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1},
                "dir": {"type": "string", "description": "pasta (dentro da pasta de trabalho do servidor) onde criar .muse-tests; padrao: a propria pasta de trabalho"}
            },
            "required": ["name"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "test_step",
        "description": "Abre um passo do teste: diz o que vai fazer e o que espera ver. Guarda a captura de antes. Repetir a mesma 'description' conta como nova tentativa do mesmo passo. Feche com test_result.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "description": {"type": "string", "minLength": 1},
                "expected": {"type": "string", "minLength": 1}
            },
            "required": ["description", "expected"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "test_result",
        "description": "Fecha o passo aberto: 'pass' ou 'fail', com o que foi realmente observado. Guarda a captura de depois, o tempo e as acoes do passo. Se falhou, tente de novo com test_step de mesma description.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "status": {"type": "string", "enum": ["pass", "fail"]},
                "observed": {"type": "string"}
            },
            "required": ["status"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "test_finish",
        "description": "Encerra o teste e grava o relatorio final, com um resumo opcional.",
        "inputSchema": {
            "type": "object",
            "properties": {"summary": {"type": "string"}},
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "wait",
        "description": "Espera a tela assentar (ate 10000 ms), por exemplo depois de abrir um programa. Nao mexe em nada.",
        "inputSchema": {
            "type": "object",
            "properties": {"ms": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_MS}},
            "required": ["ms"],
            "additionalProperties": false
        }
    }));
    tools.push(json!({
        "name": "zoom",
        "description": "Recorte da tela em resolucao cheia (para ler texto pequeno). Regiao nas coordenadas da ultima screenshot; os cliques seguintes continuam nelas.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "x": {"type": "integer", "minimum": 0},
                "y": {"type": "integer", "minimum": 0},
                "width": {"type": "integer", "minimum": 1},
                "height": {"type": "integer", "minimum": 1}
            },
            "required": ["x", "y", "width", "height"],
            "additionalProperties": false
        }
    }));

    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeCapture {
        width: u32,
        height: u32,
        origin: (i32, i32),
        /// Posicao "atual" da janela ativa no momento do clique: difere de
        /// `origin` quando a janela se moveu depois da screenshot.
        fresh_origin: Option<(i32, i32)>,
    }

    impl ScreenCapture for FakeCapture {
        fn capture(&mut self, _target: CaptureTarget) -> Result<RgbaImage, ScreenError> {
            Ok(RgbaImage::from_pixel(
                self.width,
                self.height,
                image::Rgba([20, 40, 60, 255]),
            ))
        }
        fn origin(&self) -> (i32, i32) {
            self.origin
        }
        fn active_origin(&mut self) -> Option<(i32, i32)> {
            self.fresh_origin
        }
    }

    #[derive(Default)]
    struct FakeInput {
        clicks: Vec<(i32, i32, MouseButton)>,
        typed: Vec<String>,
        keys: Vec<KeyCombo>,
        held: Vec<(Vec<HoldKey>, u64)>,
        moves: Vec<(i32, i32)>,
        holds: Vec<(i32, i32, u64)>,
    }

    impl InputDriver for FakeInput {
        fn mouse_move(&mut self, x: i32, y: i32) -> Result<(), ScreenError> {
            self.moves.push((x, y));
            Ok(())
        }
        fn mouse_hold(&mut self, x: i32, y: i32, _b: MouseButton, ms: u64) -> Result<(), ScreenError> {
            self.holds.push((x, y, ms));
            Ok(())
        }
        fn key_hold(&mut self, keys: &[HoldKey], ms: u64, _k: &dyn Fn() -> bool) -> Result<(), ScreenError> {
            self.held.push((keys.to_vec(), ms));
            Ok(())
        }
        fn mouse_click(&mut self, x: i32, y: i32, button: MouseButton) -> Result<(), ScreenError> {
            self.clicks.push((x, y, button));
            Ok(())
        }
        fn type_text(
            &mut self,
            text: &str,
            keep_going: &dyn Fn() -> bool,
        ) -> Result<usize, ScreenError> {
            let mut done = 0usize;
            for ch in text.chars() {
                if !keep_going() {
                    break;
                }
                done += 1;
                self.typed.push(ch.to_string());
            }
            Ok(done)
        }
        fn key_press(&mut self, combo: &KeyCombo) -> Result<(), ScreenError> {
            self.keys.push(combo.clone());
            Ok(())
        }
    }

    /// Driver de teste: apos a primeira tecla, revoga o nivel (escreve
    /// "observe" no level-file), simulando o usuario desligando "Observar e
    /// agir" no meio de uma digitacao longa.
    struct RevokingInput {
        typed: Vec<String>,
        level_file: PathBuf,
        revoked: bool,
    }

    impl InputDriver for RevokingInput {
        fn mouse_click(
            &mut self,
            _x: i32,
            _y: i32,
            _button: MouseButton,
        ) -> Result<(), ScreenError> {
            Ok(())
        }
        fn type_text(
            &mut self,
            text: &str,
            keep_going: &dyn Fn() -> bool,
        ) -> Result<usize, ScreenError> {
            let mut done = 0usize;
            for ch in text.chars() {
                if !keep_going() {
                    break;
                }
                done += 1;
                self.typed.push(ch.to_string());
                if !self.revoked {
                    self.revoked = true;
                    let _ = std::fs::write(&self.level_file, "observe");
                }
            }
            Ok(done)
        }
        fn key_press(&mut self, _combo: &KeyCombo) -> Result<(), ScreenError> {
            Ok(())
        }
    }

    fn make_server(
        level: SafetyLevel,
        level_file: Option<PathBuf>,
        w: u32,
        h: u32,
    ) -> ScreenMcpServer<FakeCapture, FakeInput> {
        ScreenMcpServer::new(
            ScreenServerConfig {
                initial_level: level,
                level_file,
            },
            FakeCapture {
                width: w,
                height: h,
                origin: (0, 0),
                fresh_origin: None,
            },
            FakeInput::default(),
        )
    }

    #[test]
    fn initialize_ping_and_unknown_method() {
        let mut srv = make_server(SafetyLevel::ObserveOnly, None, 800, 600);

        let init = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2024-11-05"}
            }))
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(init["result"]["serverInfo"]["name"], MCP_SERVER_NAME);

        // notifications/initialized nao retorna resposta
        assert!(srv
            .handle_frame(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .is_none());

        let ping = srv
            .handle_frame(json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}))
            .unwrap();
        assert_eq!(ping["result"], json!({}));

        let unknown = srv
            .handle_frame(json!({"jsonrpc": "2.0", "id": 3, "method": "foo/bar"}))
            .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn request_without_method_gets_invalid_request_instead_of_silence() {
        let mut srv = make_server(SafetyLevel::ObserveOnly, None, 800, 600);
        // Request com `id` mas sem `method`: antes nao devolvia nada e o host
        // ficaria esperando; agora responde -32600.
        let r = srv
            .handle_frame(json!({"jsonrpc": "2.0", "id": 9, "params": {}}))
            .unwrap();
        assert_eq!(r["error"]["code"], -32600);
        assert_eq!(r["id"], 9);
        // Sem `id` e sem `method` valido continua sendo notificacao: sem resposta.
        assert!(srv
            .handle_frame(json!({"jsonrpc": "2.0", "method": 42}))
            .is_none());
    }

    #[test]
    fn tools_list_is_the_same_at_every_level_and_calls_enforce_it() {
        let mut off = make_server(SafetyLevel::Off, None, 800, 600);
        let r_off = off
            .handle_frame(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .unwrap();
        assert_eq!(r_off["result"]["tools"].as_array().unwrap().len(), 14);

        let mut obs = make_server(SafetyLevel::ObserveOnly, None, 800, 600);
        let r_obs = obs
            .handle_frame(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .unwrap();
        let obs_names: Vec<&str> = r_obs["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            obs_names,
            vec![
                "take_screenshot",
                "mouse_click",
                "type_text",
                "key_press",
                "mouse_move",
                "key_hold",
                "mouse_scroll",
                "mouse_drag",
                "test_start",
                "test_step",
                "test_result",
                "test_finish",
                "wait",
                "zoom"
            ]
        );

        let mut act = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        let r_act = act
            .handle_frame(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .unwrap();
        assert_eq!(r_act["result"]["tools"].as_array().unwrap().len(), 14);
    }

    #[test]
    fn input_tools_blocked_in_off_and_observe() {
        let mut off = make_server(SafetyLevel::Off, None, 800, 600);
        let r = off
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "take_screenshot", "arguments": {}}
            }))
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("desligado"));

        let mut obs = make_server(SafetyLevel::ObserveOnly, None, 800, 600);
        let r_click = obs
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "mouse_click", "arguments": {"x": 10, "y": 10}}
            }))
            .unwrap();
        assert_eq!(r_click["result"]["isError"], true);
    }

    #[test]
    fn resize_downscales_large_and_preserves_small() {
        let big = RgbaImage::new(2560, 1440);
        let (_, info_big) = resize_for_screenshot(big, 1280);
        assert_eq!(info_big.width, 1280);
        assert_eq!(info_big.height, 720);
        assert!((info_big.scale - 0.5).abs() < 1e-6);

        let small = RgbaImage::new(800, 600);
        let (_, info_small) = resize_for_screenshot(small, 1280);
        assert_eq!(info_small.width, 800);
        assert_eq!(info_small.height, 600);
        assert!((info_small.scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn coordinate_mapping_rescales_from_last_screenshot() {
        let mut srv = make_server(SafetyLevel::ObserveAndAct, None, 2560, 1440);
        let shot = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "take_screenshot", "arguments": {}}
            }))
            .unwrap();
        assert_eq!(shot["result"]["isError"], false);
        assert!(shot["result"]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("1280x720 original=2560x1440"));

        let click = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "mouse_click", "arguments": {"x": 640, "y": 360, "button": "right"}}
            }))
            .unwrap();
        assert_eq!(click["result"]["isError"], false);
        assert_eq!(srv.input.clicks, vec![(1280, 720, MouseButton::Right)]);

        // Fora dos limites da screenshot da erro
        let oob = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "mouse_click", "arguments": {"x": 2000, "y": 100}}
            }))
            .unwrap();
        assert_eq!(oob["result"]["isError"], true);
    }

    #[test]
    fn parse_key_combo_parses_single_and_modifiers() {
        let c1 = parse_key_combo("ctrl+shift+t").unwrap();
        assert_eq!(c1.modifiers, vec![ModifierKey::Ctrl, ModifierKey::Shift]);
        assert_eq!(c1.key, KeyToken::Char('t'));

        let c2 = parse_key_combo("alt+f4").unwrap();
        assert_eq!(c2.modifiers, vec![ModifierKey::Alt]);
        assert_eq!(c2.key, KeyToken::Function(4));

        let c3 = parse_key_combo("Enter").unwrap();
        assert!(c3.modifiers.is_empty());
        assert_eq!(c3.key, KeyToken::Enter);

        assert!(parse_key_combo("").is_err());
        assert!(parse_key_combo("ctrl+").is_err());
        assert!(parse_key_combo("bogus+a").is_err());
    }

    #[test]
    fn level_file_updates_dynamically_and_fails_closed() {
        let tmp = std::env::temp_dir().join(format!(
            "muse_cowork_level_test_{}.txt",
            uuid::Uuid::now_v7()
        ));
        std::fs::write(&tmp, "observe\n").unwrap();

        let mut srv = make_server(SafetyLevel::ObserveAndAct, Some(tmp.clone()), 800, 600);
        // level-file vence initial_level: bloqueia click em observe
        let r1 = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "mouse_click", "arguments": {"x": 10, "y": 20}}
            }))
            .unwrap();
        assert_eq!(r1["result"]["isError"], true);

        // Muda arquivo para act sem reiniciar o servidor
        std::fs::write(&tmp, "act").unwrap();
        // O clique exige screenshot anterior: sem ela, coordenadas nao tem escala.
        let shot = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "take_screenshot", "arguments": {}}
            }))
            .unwrap();
        assert_eq!(shot["result"]["isError"], false);
        let r2 = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "mouse_click", "arguments": {"x": 10, "y": 20}}
            }))
            .unwrap();
        assert_eq!(r2["result"]["isError"], false);

        // Conteudo invalido -> fail-closed para Off
        std::fs::write(&tmp, "invalid_garbage").unwrap();
        let r3 = srv
            .handle_frame(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))
            .unwrap();
        assert_eq!(r3["result"]["tools"].as_array().unwrap().len(), 14);
        let r4 = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {"name": "take_screenshot", "arguments": {}}
            }))
            .unwrap();
        assert_eq!(r4["result"]["isError"], true);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn type_text_stops_when_level_is_revoked_mid_typing() {
        let tmp = std::env::temp_dir().join(format!(
            "muse_cowork_level_revoke_test_{}.txt",
            uuid::Uuid::now_v7()
        ));
        std::fs::write(&tmp, "act").unwrap();

        let mut srv = ScreenMcpServer::new(
            ScreenServerConfig {
                initial_level: SafetyLevel::ObserveAndAct,
                level_file: Some(tmp.clone()),
            },
            FakeCapture {
                width: 800,
                height: 600,
                origin: (0, 0),
                fresh_origin: None,
            },
            RevokingInput {
                typed: Vec::new(),
                level_file: tmp.clone(),
                revoked: false,
            },
        );

        // O nivel e reconferido antes de cada tecla: a revogacao acontece
        // depois da 1a tecla, entao so ela sai; o erro diz o progresso.
        let text = "a".repeat(120);
        let r = srv
            .handle_frame(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "type_text", "arguments": {"text": text}}
            }))
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        let msg = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            msg.contains("interrompida apos 1 de 120 caracteres"),
            "mensagem inesperada: {msg}"
        );
        assert_eq!(srv.input.typed, vec!["a".to_string()]);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn stale_level_file_means_the_app_died_so_level_is_off() {
        let tmp = std::env::temp_dir().join(format!(
            "muse_cowork_stale_test_{}.txt",
            uuid::Uuid::now_v7()
        ));
        std::fs::write(&tmp, "act").unwrap();
        assert_eq!(
            read_level_file_fail_closed(&tmp),
            SafetyLevel::ObserveAndAct
        );

        let old =
            std::time::SystemTime::now() - LEVEL_FILE_STALE - std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(read_level_file_fail_closed(&tmp), SafetyLevel::Off);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn click_stamp_roundtrips_and_rejects_garbage() {
        assert_eq!(
            parse_click("2284 672 1796487569935"),
            Some((2284, 672, 1796487569935))
        );
        assert_eq!(
            parse_click(
                "-5 10 99
"
            ),
            Some((-5, 10, 99))
        );
        assert_eq!(parse_click(""), None);
        assert_eq!(parse_click("1 2"), None);
        assert_eq!(parse_click("a b c"), None);
        assert_eq!(parse_click("1 2 3 4"), None);
    }

    #[test]
    fn mouse_click_leaves_its_position_for_the_ui() {
        let tmp =
            std::env::temp_dir().join(format!("muse_click_test_{}.txt", uuid::Uuid::now_v7()));
        std::fs::write(&tmp, "act").unwrap();
        let mut srv = make_server(SafetyLevel::ObserveAndAct, Some(tmp.clone()), 800, 600);
        let shot = srv
            .handle_frame(json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "take_screenshot", "arguments": {}}
            }))
            .unwrap();
        assert_eq!(shot["result"]["isError"], false);
        let r = srv
            .handle_frame(json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "mouse_click", "arguments": {"x": 10, "y": 20}}
            }))
            .unwrap();
        assert_eq!(r["result"]["isError"], false);
        let stamp = std::fs::read_to_string(click_file_path(&tmp)).unwrap();
        let (x, y, at) = parse_click(&stamp).unwrap();
        assert_eq!((x, y), (10, 20));
        assert!(now_unix_ms().saturating_sub(at) < 5_000);
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(click_file_path(&tmp));
    }

    #[test]
    fn click_without_screenshot_is_rejected() {
        let mut srv = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        // Sem take_screenshot antes, o agente nao tem escala: recusar em vez
        // de chutar pixels reais.
        let r = srv
            .handle_frame(json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "mouse_click", "arguments": {"x": 10, "y": 20}}
            }))
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("screenshot"));
        assert!(srv.input.clicks.is_empty());
    }

    #[test]
    fn plus_key_combos() {
        assert!(parse_key_combo("+").is_ok());
        let c = parse_key_combo("ctrl++").unwrap();
        assert_eq!(c.modifiers, vec![ModifierKey::Ctrl]);
        assert!(parse_key_combo("ctrl+").is_err());
    }

    fn call(srv: &mut ScreenMcpServer<FakeCapture, FakeInput>, name: &str, args: Value) -> Value {
        srv.handle_frame(json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": args}
        }))
        .unwrap()
    }

    #[test]
    fn screen_test_flow_records_steps_attempts_and_actions() {
        // O servidor so escreve dentro da pasta de trabalho: o teste roda dentro dela (target/).
        let base = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("muse-flow-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&base).unwrap();
        // Fora da pasta de trabalho: recusado.
        let outside = std::env::temp_dir();
        let mut other = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        assert_eq!(call(&mut other, "test_start", json!({"name": "x", "dir": outside.to_str().unwrap()}))["result"]["isError"], true);
        let mut srv = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        // Sem teste aberto, passo e resultado sao recusados.
        assert_eq!(call(&mut srv, "test_step", json!({"description": "a", "expected": "b"}))["result"]["isError"], true);
        let r = call(&mut srv, "test_start", json!({"name": "fluxo", "dir": base.to_str().unwrap()}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(call(&mut srv, "test_result", json!({"status": "pass"}))["result"]["isError"], true);
        call(&mut srv, "take_screenshot", json!({}));
        call(&mut srv, "test_step", json!({"description": "clicar", "expected": "algo"}));
        call(&mut srv, "mouse_click", json!({"x": 1, "y": 1, "screenshot_after": false}));
        call(&mut srv, "type_text", json!({"text": "segredo"}));
        call(&mut srv, "test_result", json!({"status": "fail", "observed": "nada"}));
        call(&mut srv, "test_step", json!({"description": "clicar", "expected": "algo"}));
        call(&mut srv, "test_result", json!({"status": "pass", "observed": "ok"}));
        assert_eq!(call(&mut srv, "test_result", json!({"status": "maybe"}))["result"]["isError"], true);
        let r = call(&mut srv, "test_finish", json!({"summary": "fim"}));
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("1 passaram"));
        let dir = std::fs::read_dir(base.join(".muse-tests")).unwrap().next().unwrap().unwrap().path();
        let report: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("report.json")).unwrap()).unwrap();
        assert_eq!(report["steps"].as_array().unwrap().len(), 1);
        let first = &report["steps"][0]["attempts"][0];
        assert_eq!(first["status"], "fail");
        let actions = first["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 2);
        // O texto digitado nao entra no relatorio.
        assert!(!report.to_string().contains("segredo"));
        // Observar nao escreve em disco.
        let mut obs = make_server(SafetyLevel::ObserveOnly, None, 800, 600);
        assert_eq!(call(&mut obs, "test_start", json!({"name": "x"}))["result"]["isError"], true);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn env_argument_only_accepts_display_variables() {
        assert_eq!(parse_display_env("DISPLAY=:0"), Some(("DISPLAY", ":0")));
        assert_eq!(
            parse_display_env("XDG_RUNTIME_DIR=/run/user/1000"),
            Some(("XDG_RUNTIME_DIR", "/run/user/1000"))
        );
        assert_eq!(parse_display_env("PATH=/tmp/x"), None);
        assert_eq!(parse_display_env("LD_PRELOAD=/x.so"), None);
        assert_eq!(parse_display_env("DISPLAY="), None);
        assert_eq!(parse_display_env("DISPLAY"), None);
    }

    #[test]
    fn hold_key_parsing_takes_one_key_at_a_time() {
        assert_eq!(parse_hold_key("W").unwrap(), HoldKey::Key(KeyToken::Char('w')));
        assert_eq!(parse_hold_key("up").unwrap(), HoldKey::Key(KeyToken::Up));
        assert_eq!(parse_hold_key("Shift").unwrap(), HoldKey::Modifier(ModifierKey::Shift));
        assert!(parse_hold_key("ctrl+w").is_err());
        assert!(parse_hold_key("").is_err());
    }

    #[test]
    fn key_hold_mouse_move_and_click_hold_reach_the_driver_and_need_act() {
        let mut act = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        let r = call(&mut act, "key_hold", json!({"keys": ["w", "shift"], "ms": 700, "screenshot_after": false}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(act.input.held.len(), 1);
        assert_eq!(act.input.held[0].1, 700);
        assert_eq!(act.input.held[0].0.len(), 2);
        // Sem teclas, teclas demais e tecla invalida sao recusadas antes de apertar qualquer coisa.
        for bad in [json!({}), json!({"keys": []}), json!({"keys": ["a","b","c","d","e","f","g"]}), json!({"keys": ["ctrl+w"]})] {
            assert_eq!(call(&mut act, "key_hold", bad)["result"]["isError"], true);
        }
        assert_eq!(act.input.held.len(), 1);
        // Tempo acima do teto e limitado, nao aceito como esta.
        call(&mut act, "key_hold", json!({"keys": ["up"], "ms": 999_999, "screenshot_after": false}));
        assert_eq!(act.input.held[1].1, MAX_WAIT_MS);

        call(&mut act, "take_screenshot", json!({}));
        let r = call(&mut act, "mouse_move", json!({"x": 10, "y": 20, "screenshot_after": false}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(act.input.moves.len(), 1);
        let r = call(&mut act, "mouse_click", json!({"x": 10, "y": 20, "hold_ms": 800, "screenshot_after": false}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(act.input.holds[0].2, 800);
        // Duplo clique segurado nao existe.
        let r = call(&mut act, "mouse_click", json!({"x": 1, "y": 1, "double": true, "hold_ms": 100}));
        assert_eq!(r["result"]["isError"], true);

        let mut obs = make_server(SafetyLevel::ObserveOnly, None, 800, 600);
        call(&mut obs, "take_screenshot", json!({}));
        for (tool, args) in [("key_hold", json!({"keys": ["w"]})), ("mouse_move", json!({"x": 1, "y": 1}))] {
            assert_eq!(call(&mut obs, tool, args)["result"]["isError"], true);
        }
        assert!(obs.input.held.is_empty() && obs.input.moves.is_empty());
    }

    #[test]
    fn click_returns_a_fresh_screenshot_unless_turned_off() {
        let mut srv = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        call(&mut srv, "take_screenshot", json!({}));
        let r = call(&mut srv, "mouse_click", json!({"x": 10, "y": 20, "settle_ms": 0}));
        let kinds: Vec<&str> = r["result"]["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, vec!["text", "image", "text"]);
        let r = call(
            &mut srv,
            "mouse_click",
            json!({"x": 10, "y": 20, "screenshot_after": false}),
        );
        assert_eq!(r["result"]["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn scroll_drag_and_double_click_need_act_and_a_screenshot() {
        let mut obs = make_server(SafetyLevel::ObserveOnly, None, 800, 600);
        call(&mut obs, "take_screenshot", json!({}));
        let r = call(&mut obs, "mouse_scroll", json!({"x": 5, "y": 5}));
        assert_eq!(r["result"]["isError"], true);
        let r = call(&mut obs, "mouse_drag", json!({"x1": 1, "y1": 1, "x2": 9, "y2": 9}));
        assert_eq!(r["result"]["isError"], true);

        let mut act = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        // Sem screenshot anterior nao ha escala: recusa em vez de adivinhar.
        let r = call(&mut act, "mouse_scroll", json!({"x": 5, "y": 5}));
        assert_eq!(r["result"]["isError"], true);
        call(&mut act, "take_screenshot", json!({}));
        let r = call(&mut act, "mouse_scroll", json!({"x": 5, "y": 5, "direction": "diagonal"}));
        assert_eq!(r["result"]["isError"], true);
        // O driver de teste nao implementa estas acoes: o erro chega ao agente, sem panico.
        let r = call(&mut act, "mouse_drag", json!({"x1": 1, "y1": 1, "x2": 9, "y2": 9}));
        assert_eq!(r["result"]["isError"], true);
        let r = call(&mut act, "mouse_click", json!({"x": 5, "y": 5, "double": true, "button": "right"}));
        assert_eq!(r["result"]["isError"], true);
    }

    #[test]
    fn wait_and_zoom_work_at_observe_level() {
        let mut srv = make_server(SafetyLevel::ObserveOnly, None, 800, 600);
        let r = call(&mut srv, "zoom", json!({"x": 0, "y": 0, "width": 100, "height": 50}));
        assert_eq!(r["result"]["isError"], true); // sem screenshot anterior
        call(&mut srv, "take_screenshot", json!({}));
        let r = call(&mut srv, "zoom", json!({"x": 10, "y": 10, "width": 100, "height": 50}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(r["result"]["content"][0]["type"], "image");
        let r = call(&mut srv, "zoom", json!({"x": 5000, "y": 0, "width": 10, "height": 10}));
        assert_eq!(r["result"]["isError"], true);
        let r = call(&mut srv, "wait", json!({"ms": 10}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(call(&mut srv, "wait", json!({}))["result"]["isError"], true);
    }

    #[test]
    fn click_adds_window_origin_of_last_screenshot() {
        let mut srv = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        srv.capture.origin = (500, 200);
        call(
            &mut srv,
            "take_screenshot",
            json!({"target": "active_window"}),
        );
        let r = call(&mut srv, "mouse_click", json!({"x": 50, "y": 50}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(srv.input.clicks[0].0, 550);
        assert_eq!(srv.input.clicks[0].1, 250);
    }

    #[test]
    fn click_uses_fresh_window_position_when_window_moved() {
        let mut srv = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        // Screenshot viu a janela em (500, 200), mas ela se moveu para
        // (700, 300) antes do clique: o clique usa a posicao atual.
        srv.capture.origin = (500, 200);
        srv.capture.fresh_origin = Some((700, 300));
        call(
            &mut srv,
            "take_screenshot",
            json!({"target": "active_window"}),
        );
        let r = call(&mut srv, "mouse_click", json!({"x": 50, "y": 50}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(srv.input.clicks[0].0, 750);
        assert_eq!(srv.input.clicks[0].1, 350);
        // O clique na tela inteira nao reconfere: a captura ja e a tela.
        srv.capture.origin = (0, 0);
        srv.capture.fresh_origin = Some((700, 300));
        call(&mut srv, "take_screenshot", json!({"target": "screen"}));
        let r = call(&mut srv, "mouse_click", json!({"x": 50, "y": 50}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(srv.input.clicks[1].0, 50);
        assert_eq!(srv.input.clicks[1].1, 50);
    }

    #[test]
    fn click_with_coordinate_beyond_i32_is_rejected_not_wrapped() {
        let mut srv = make_server(SafetyLevel::ObserveAndAct, None, 800, 600);
        // 2^32 + 100 viraria 100 com `as i32` e passaria na validacao.
        let r = call(
            &mut srv,
            "mouse_click",
            json!({"x": 4294967396_i64, "y": 100}),
        );
        assert_eq!(r["result"]["isError"], true);
        assert!(srv.input.clicks.is_empty());
    }

    #[test]
    fn activity_stamp_is_recent_only_inside_the_window() {
        assert!(activity_is_recent("10000", 11_000, 4_000));
        assert!(!activity_is_recent("10000", 14_000, 4_000));
        assert!(
            activity_is_recent(
                "20000
", 11_000, 4_000
            ),
            "relogio atras conta como recente"
        );
        assert!(!activity_is_recent("", 11_000, 4_000));
        assert!(!activity_is_recent("lixo", 11_000, 4_000));
    }
}
