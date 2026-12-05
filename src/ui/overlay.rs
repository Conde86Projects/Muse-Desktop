//! Aviso de que o agente esta usando a tela: um degrade azul suave nas bordas do monitor,
//! transparente para dentro, que respira devagar. No Windows e uma janela "em camadas" nativa
//! (alfa por pixel de verdade, sempre no topo, sem foco, o mouse passa por ela). Janela
//! transparente do egui/winit nao serve: o alfa nao chega ao compositor e o degrade sai preto.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Controle do overlay: `set_visible(true)` acende, `false` apaga.
#[derive(Clone)]
pub struct AgentOverlay {
    visible: Arc<AtomicBool>,
}

impl AgentOverlay {
    pub fn spawn() -> Self {
        let visible = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        {
            let flag = visible.clone();
            std::thread::spawn(move || win::run(flag));
        }
        Self { visible }
    }

    pub fn set_visible(&self, on: bool) {
        self.visible.store(on, Ordering::Relaxed);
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
        CreateCompatibleDC, CreateDIBSection, GetDC, SelectObject,
        AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
        DIB_RGB_COLORS,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetSystemMetrics, PeekMessageW,
        RegisterClassW, ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG, PM_REMOVE,
        SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    /// Largura do degrade e opacidade maxima na borda (a "respiracao" mexe so no multiplicador).
    const DEPTH_PX: u32 = 130;
    const MAX_ALPHA: u8 = 190;

    unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(h, m, w, l)
    }

    pub fn run(visible: Arc<AtomicBool>) {
        // SAFETY: chamadas Win32 numa thread propria; todo handle criado aqui e usado so aqui.
        unsafe {
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            if w <= 0 || h <= 0 {
                return;
            }
            let Ok(module) = GetModuleHandleW(None) else { return };
            let instance = HINSTANCE(module.0);
            let class = w!("MuseCoworkAgentOverlay");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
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
                return;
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
                return;
            };
            if bits.is_null() {
                return;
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
            SelectObject(mem_dc, bitmap.into());

            let start = Instant::now();
            // O loop vive enquanto o app: a thread e o bitmap morrem com o processo.
            let mut shown = false;
            let mut msg = MSG::default();
            loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if visible.load(Ordering::Relaxed) {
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
                    if !shown {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        shown = true;
                    }
                } else if shown {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    shown = false;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::gradient_alpha;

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
