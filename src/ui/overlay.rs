//! Aviso de que o agente esta usando a tela: um degrade azul suave nas bordas do monitor,
//! transparente para dentro, que respira devagar. No Windows e uma janela "em camadas" nativa
//! (alfa por pixel de verdade, sempre no topo, sem foco, o mouse passa por ela). Janela
//! transparente do egui/winit nao serve: o alfa nao chega ao compositor e o degrade sai preto.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Controle do overlay: `set_visible(true)` acende o degrade das bordas. O ponteiro azul que
/// mostra onde o agente clicou aparece sozinho, lendo o arquivo de clique do servidor de tela.
#[derive(Clone)]
pub struct AgentOverlay {
    visible: Arc<AtomicBool>,
}

impl AgentOverlay {
    pub fn spawn(click_file: PathBuf) -> Self {
        let visible = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        {
            let flag = visible.clone();
            std::thread::spawn(move || win::run(flag, click_file));
        }
        #[cfg(not(windows))]
        let _ = click_file;
        Self { visible }
    }

    pub fn set_visible(&self, on: bool) {
        self.visible.store(on, Ordering::Relaxed);
    }
}

// ---- Ponteiro do clique: desenho em software, sem depender de plataforma ----

/// Lado (px) do quadrado do ponteiro; a ponta da seta fica no centro.
pub(crate) const POINTER_SIZE: usize = 128;
const CENTER: f32 = POINTER_SIZE as f32 / 2.0;
/// Seta classica de cursor, em unidades de 1 px a escala 1, com a ponta em (0, 0).
const ARROW: [(f32, f32); 7] =
    [(0.0, 0.0), (0.0, 17.0), (4.5, 13.0), (7.5, 20.0), (10.0, 19.0), (7.0, 12.5), (13.0, 12.5)];
const ARROW_SCALE: f32 = 3.0;
/// Tempo (s) do glide ate o novo ponto, do anel e total do ponteiro na tela.
/// O ponteiro fica 3 s na tela depois do clique para dar tempo de ver onde
/// o agente clicou, importante nos testes precisos do Molaris e do uStudio.
pub(crate) const GLIDE_S: f32 = 0.30;
const RING_S: f32 = 0.9;
pub(crate) const TOTAL_S: f32 = 3.0;

pub(crate) fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

fn arrow_points() -> [(f32, f32); 7] {
    ARROW.map(|(x, y)| (CENTER + x * ARROW_SCALE, CENTER + y * ARROW_SCALE))
}

fn inside_polygon(p: (f32, f32), poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) };
    ((p.0 - (a.0 + t * dx)).powi(2) + (p.1 - (a.1 + t * dy)).powi(2)).sqrt()
}

/// Seta azul com contorno branco, BGRA com alfa premultiplicado (4x4 amostras por pixel).
pub(crate) fn render_arrow() -> Vec<u8> {
    const FILL: [f32; 3] = [59.0, 130.0, 246.0]; // R G B
    const EDGE: f32 = 1.8; // espessura do contorno branco, em px
    let poly = arrow_points();
    let mut out = vec![0u8; POINTER_SIZE * POINTER_SIZE * 4];
    for y in 0..POINTER_SIZE {
        for x in 0..POINTER_SIZE {
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0, 0.0, 0.0);
            for sy in 0..4 {
                for sx in 0..4 {
                    let p = (x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0);
                    let inside = inside_polygon(p, &poly);
                    let near_edge = (0..poly.len())
                        .any(|i| dist_to_segment(p, poly[i], poly[(i + 1) % poly.len()]) < EDGE);
                    if near_edge {
                        (r, g, b, a) = (r + 255.0, g + 255.0, b + 255.0, a + 1.0);
                    } else if inside {
                        (r, g, b, a) = (r + FILL[0], g + FILL[1], b + FILL[2], a + 1.0);
                    }
                }
            }
            let i = (y * POINTER_SIZE + x) * 4;
            // media dos 16 pontos; premultiplicado: rgb ja entra dividido pelo total de amostras
            out[i] = (b / 16.0) as u8;
            out[i + 1] = (g / 16.0) as u8;
            out[i + 2] = (r / 16.0) as u8;
            out[i + 3] = (a / 16.0 * 255.0) as u8;
        }
    }
    out
}

/// Quadro do anel que expande a partir da ponta, `t` segundos depois do clique. Premultiplicado BGRA.
pub(crate) fn render_ring(buf: &mut [u8], t: f32) {
    buf.fill(0);
    if !(0.0..RING_S + 0.25).contains(&t) {
        return;
    }
    // Dois aneis defasados: o segundo sai 0,2 s depois.
    let rings = [(t, 1.0f32), (t - 0.2, 0.6)];
    for y in 0..POINTER_SIZE {
        for x in 0..POINTER_SIZE {
            let d = ((x as f32 + 0.5 - CENTER).powi(2) + (y as f32 + 0.5 - CENTER).powi(2)).sqrt();
            let mut alpha = 0.0f32;
            for (rt, strength) in rings {
                if !(0.0..RING_S).contains(&rt) {
                    continue;
                }
                let p = rt / RING_S;
                let radius = 6.0 + 52.0 * ease_out(p);
                let thick = 3.0 * (1.0 - p) + 1.0;
                let cov = (thick / 2.0 + 0.5 - (d - radius).abs()).clamp(0.0, 1.0);
                alpha += cov * (1.0 - p) * strength * 0.9;
                // brilho suave dentro do anel
                if d < radius {
                    alpha += 0.12 * (1.0 - p) * strength;
                }
            }
            let a = alpha.clamp(0.0, 1.0);
            let i = (y * POINTER_SIZE + x) * 4;
            buf[i] = (250.0 * a) as u8;
            buf[i + 1] = (165.0 * a) as u8;
            buf[i + 2] = (96.0 * a) as u8;
            buf[i + 3] = (255.0 * a) as u8;
        }
    }
}

/// Poe a seta por cima do anel (ambos premultiplicados BGRA).
pub(crate) fn compose_pointer(frame: &mut [u8], arrow: &[u8]) {
    for (px, ar) in frame.chunks_exact_mut(4).zip(arrow.chunks_exact(4)) {
        let inv = 255 - ar[3] as u32;
        for k in 0..4 {
            px[k] = (ar[k] as u32 + px[k] as u32 * inv / 255).min(255) as u8;
        }
    }
}

/// Alfa (0-255) do degrade a `d` pixels da borda do monitor; some em `depth`.
pub(crate) fn gradient_alpha(d: u32, depth: u32, max: u8) -> u8 {
    if d >= depth {
        return 0;
    }
    let t = 1.0 - d as f32 / depth as f32;
    (max as f32 * t * t) as u8
}

#[cfg(windows)]
mod win {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        BLENDFUNCTION, DIB_RGB_COLORS,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
        PeekMessageW, RegisterClassW, ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG,
        PM_REMOVE, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    /// Largura do degrade e opacidade maxima na borda (a "respiracao" mexe so no multiplicador).
    const DEPTH_PX: u32 = 130;
    const MAX_ALPHA: u8 = 190;

    unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(h, m, w, l)
    }

    pub fn run(visible: Arc<AtomicBool>, click_file: std::path::PathBuf) {
        // SAFETY: chamadas Win32 numa thread propria; todo handle criado aqui e usado so aqui.
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            let instance = HINSTANCE(module.0);
            // Remonta se o monitor mudar de tamanho/resolucao no meio da sessao.
            loop {
                if !run_sized(&visible, &click_file, instance) {
                    return;
                }
            }
        }
    }

    /// Roda o overlay para o tamanho atual de tela. Devolve `true` para remontar
    /// (monitor mudou) e `false` para encerrar a thread (erro fatal).
    unsafe fn run_sized(
        visible: &Arc<AtomicBool>,
        click_file: &std::path::PathBuf,
        instance: HINSTANCE,
    ) -> bool {
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            if w <= 0 || h <= 0 {
                return false;
            }
            let class = w!("MuseCoworkAgentOverlay");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("Muse usando a tela"),
                WS_POPUP,
                0,
                0,
                w,
                h,
                None,
                None,
                Some(instance),
                None,
            ) else {
                return false;
            };

            // Bitmap BGRA com alfa premultiplicado: o degrade e desenhado uma vez so.
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // de cima para baixo
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(screen_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                return false;
            };
            if bits.is_null() {
                return false;
            }
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            let (wu, hu) = (w as u32, h as u32);
            for y in 0..hu {
                for x in 0..wu {
                    let d = x.min(y).min(wu - 1 - x).min(hu - 1 - y);
                    let a = super::gradient_alpha(d, DEPTH_PX, MAX_ALPHA) as u32;
                    let i = ((y * wu + x) * 4) as usize;
                    // Azul claro (96, 165, 250), premultiplicado pelo alfa, em ordem B G R A.
                    pixels[i] = (250 * a / 255) as u8;
                    pixels[i + 1] = (165 * a / 255) as u8;
                    pixels[i + 2] = (96 * a / 255) as u8;
                    pixels[i + 3] = a as u8;
                }
            }
            let old_bmp = SelectObject(mem_dc, bitmap.into());

            // Janela pequena do ponteiro do clique (segue o mesmo molde, tamanho fixo).
            let ps = super::POINTER_SIZE as i32;
            let Ok(pointer_hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("Muse ponteiro"),
                WS_POPUP,
                0,
                0,
                ps,
                ps,
                None,
                None,
                Some(instance),
                None,
            ) else {
                return false;
            };
            let pinfo = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: ps,
                    biHeight: -ps,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pbits: *mut std::ffi::c_void = std::ptr::null_mut();
            let Ok(pbitmap) =
                CreateDIBSection(Some(screen_dc), &pinfo, DIB_RGB_COLORS, &mut pbits, None, 0)
            else {
                return false;
            };
            if pbits.is_null() {
                return false;
            }
            let pmem_dc = CreateCompatibleDC(Some(screen_dc));
            let old_pbitmap = SelectObject(pmem_dc, pbitmap.into());
            let pframe =
                std::slice::from_raw_parts_mut(pbits as *mut u8, super::POINTER_SIZE * super::POINTER_SIZE * 4);
            let arrow = super::render_arrow();
            // Estado do ponteiro: clique atual, de onde ele veio e quando comecou.
            let mut last_stamp: u128 = 0;
            let mut target = (0i32, 0i32);
            let mut from: Option<(i32, i32)> = None;
            let mut began: Option<Instant> = None;
            let mut pointer_shown = false;

            let start = Instant::now();
            // O loop vive enquanto o app: a thread e o bitmap morrem com o processo.
            let mut shown = false;
            let mut msg = MSG::default();
            // A borda respira devagar: repintar a tela cheia a 60 fps queimaria
            // GPU/bateria a toa. O ponteiro continua a 60 fps (deslize suave).
            let mut frame: u64 = 0;
            loop {
                frame = frame.wrapping_add(1);
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                // Clique novo no arquivo do servidor de tela? Recente e diferente do ultimo visto
                // (vale coordenada nova com o mesmo carimbo: dois cliques no mesmo milissegundo).
                if let Some((x, y, at)) = std::fs::read_to_string(click_file)
                    .ok()
                    .and_then(|c| crate::mcp::screen_server::parse_click(&c))
                {
                    let age = crate::mcp::screen_server::now_unix_ms().saturating_sub(at);
                    if age < 2_000 && (at != last_stamp || (x, y) != target) {
                        last_stamp = at;
                        // So desliza se o ponteiro anterior ainda esta na tela.
                        from = if began.is_some_and(|b| b.elapsed().as_secs_f32() < super::TOTAL_S) {
                            Some(target)
                        } else {
                            None
                        };
                        target = (x, y);
                        began = Some(Instant::now());
                    }
                }
                let t = began.map(|b| b.elapsed().as_secs_f32());
                match t {
                    Some(t) if t < super::TOTAL_S => {
                        let (px, py) = match from {
                            Some((fx, fy)) if t < super::GLIDE_S => {
                                let k = super::ease_out(t / super::GLIDE_S);
                                (
                                    fx as f32 + (target.0 - fx) as f32 * k,
                                    fy as f32 + (target.1 - fy) as f32 * k,
                                )
                            }
                            _ => (target.0 as f32, target.1 as f32),
                        };
                        let ring_t = t - if from.is_some() { super::GLIDE_S } else { 0.0 };
                        super::render_ring(pframe, ring_t);
                        super::compose_pointer(pframe, &arrow);
                        // Some devagar no fim.
                        let fade = ((super::TOTAL_S - t) / 0.3).clamp(0.0, 1.0);
                        let blend = BLENDFUNCTION {
                            BlendOp: AC_SRC_OVER as u8,
                            BlendFlags: 0,
                            SourceConstantAlpha: (255.0 * fade) as u8,
                            AlphaFormat: AC_SRC_ALPHA as u8,
                        };
                        let size = SIZE { cx: ps, cy: ps };
                        let origin = POINT { x: px as i32 - ps / 2, y: py as i32 - ps / 2 };
                        let src = POINT { x: 0, y: 0 };
                        let _ = UpdateLayeredWindow(
                            pointer_hwnd,
                            Some(screen_dc),
                            Some(&origin),
                            Some(&size),
                            Some(pmem_dc),
                            Some(&src),
                            COLORREF(0),
                            Some(&blend),
                            ULW_ALPHA,
                        );
                        if !pointer_shown {
                            let _ = ShowWindow(pointer_hwnd, SW_SHOWNOACTIVATE);
                            pointer_shown = true;
                        }
                    }
                    _ => {
                        if pointer_shown {
                            let _ = ShowWindow(pointer_hwnd, SW_HIDE);
                            pointer_shown = false;
                        }
                    }
                }
                // Borda a ~10 fps: o pulso usa tempo decorrido, entao continua suave.
                let border_due = frame.is_multiple_of(6);
                if visible.load(Ordering::Relaxed) {
                    if border_due || !shown {
                        // Respira devagar entre ~45% e 100%.
                        let pulse = 0.5 + 0.5 * (start.elapsed().as_secs_f32() * 2.0).sin();
                        let blend = BLENDFUNCTION {
                            BlendOp: AC_SRC_OVER as u8,
                            BlendFlags: 0,
                            SourceConstantAlpha: (115.0 + 140.0 * pulse) as u8,
                            AlphaFormat: AC_SRC_ALPHA as u8,
                        };
                        let size = SIZE { cx: w, cy: h };
                        let (origin, src) = (POINT { x: 0, y: 0 }, POINT { x: 0, y: 0 });
                        let _ = UpdateLayeredWindow(
                            hwnd,
                            Some(screen_dc),
                            Some(&origin),
                            Some(&size),
                            Some(mem_dc),
                            Some(&src),
                            COLORREF(0),
                            Some(&blend),
                            ULW_ALPHA,
                        );
                    }
                    if !shown {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        shown = true;
                    }
                } else if shown {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    shown = false;
                }
                // Confere o tamanho uma vez por segundo: se mudou, desmonta e o
                // `run` monta de novo para o monitor novo.
                if frame.is_multiple_of(60) {
                    let (nw, nh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
                    if (nw, nh) != (w, h) {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            // Desmonta sem vazar handles GDI/janelas: a proxima volta do `run` recria.
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = ShowWindow(pointer_hwnd, SW_HIDE);
            let _ = DestroyWindow(pointer_hwnd);
            let _ = DestroyWindow(hwnd);
            SelectObject(mem_dc, old_bmp);
            SelectObject(pmem_dc, old_pbitmap);
            let _ = DeleteObject(pbitmap.into());
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(pmem_dc);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_is_drawn_at_the_tip_and_empty_far_away() {
        let arrow = render_arrow();
        let at = |x: usize, y: usize| arrow[(y * POINTER_SIZE + x) * 4 + 3];
        let c = POINTER_SIZE / 2;
        assert!(at(c + 3, c + 10) > 200, "corpo da seta deve ser opaco");
        assert_eq!(at(5, 5), 0);
        assert_eq!(at(POINTER_SIZE - 5, POINTER_SIZE - 5), 0);
    }

    #[test]
    fn ring_expands_then_vanishes_and_stays_inside_the_square() {
        let mut buf = vec![0u8; POINTER_SIZE * POINTER_SIZE * 4];
        let alpha_sum = |b: &[u8]| b.chunks_exact(4).map(|p| p[3] as u32).sum::<u32>();
        render_ring(&mut buf, 0.05);
        assert!(alpha_sum(&buf) > 0);
        render_ring(&mut buf, 0.8);
        // Borda do quadrado sempre limpa: o anel nao pode ser cortado.
        for i in 0..POINTER_SIZE {
            assert_eq!(buf[i * 4 + 3], 0);
            assert_eq!(buf[((POINTER_SIZE - 1) * POINTER_SIZE + i) * 4 + 3], 0);
        }
        render_ring(&mut buf, 2.0);
        assert_eq!(alpha_sum(&buf), 0);
    }

    #[test]
    fn ease_out_is_monotonic_from_zero_to_one() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
        assert_eq!(ease_out(7.0), 1.0);
    }

    #[test]
    fn gradient_is_strongest_at_the_edge_and_gone_inside() {
        assert_eq!(gradient_alpha(0, 100, 200), 200);
        assert!(gradient_alpha(50, 100, 200) < 100);
        assert_eq!(gradient_alpha(100, 100, 200), 0);
        assert_eq!(gradient_alpha(500, 100, 200), 0);
        // Sempre descendo para dentro, sem degraus para tras.
        let mut prev = 255;
        for d in 0..100 {
            let a = gradient_alpha(d, 100, 200);
            assert!(a <= prev);
            prev = a;
        }
    }
}
