//! Sistema de design do app: tema claro/escuro, cores e botoes.
//!
//! Toda tela usa as tres variantes (`primary_button` / `secondary_button` /
//! `ghost_button`) em vez de montar o botao na mao, para que todos os botoes
//! tenham a mesma altura, o mesmo raio e o mesmo respiro.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;

// Fundos monocromaticos, claro ou escuro. A unica cor de destaque para acoes e o azul
// do Muse (#3B82F6, sempre com letra branca por cima). Cor so para significado (estado, erro,
// aviso), em tons que passam 4.5:1 sobre o fundo do tema. O tema vive num atomico
// para as funcoes de cor nao precisarem de contexto.
static DARK_THEME: AtomicBool = AtomicBool::new(false);

pub(crate) fn pick(light: (u8, u8, u8), dark: (u8, u8, u8)) -> egui::Color32 {
    let (r, g, b) = if DARK_THEME.load(Ordering::Relaxed) {
        dark
    } else {
        light
    };
    egui::Color32::from_rgb(r, g, b)
}

pub(crate) fn bg_root() -> egui::Color32 {
    pick((0xff, 0xff, 0xff), (0x0b, 0x0b, 0x0c))
}
pub(crate) fn bg_panel() -> egui::Color32 {
    pick((0xf7, 0xf6, 0xf3), (0x13, 0x13, 0x14))
}
pub(crate) fn bg_elevated() -> egui::Color32 {
    pick((0xff, 0xff, 0xff), (0x1a, 0x1a, 0x1c))
}
/// Borda de campos e botoes: suave, para o campo nao gritar contra o fundo.
/// A borda forte deixava os inputs com cara de moldura cinza no tema escuro.
pub(crate) fn border_control() -> egui::Color32 {
    pick((0xc8, 0xc8, 0xc2), (0x3f, 0x3f, 0x43))
}
pub(crate) fn border_subtle() -> egui::Color32 {
    pick((0xe5, 0xe4, 0xe0), (0x2a, 0x2a, 0x2d))
}
pub(crate) fn text_primary() -> egui::Color32 {
    pick((0x11, 0x11, 0x11), (0xee, 0xee, 0xef))
}
pub(crate) fn text_muted() -> egui::Color32 {
    pick((0x6b, 0x6b, 0x67), (0xa1, 0xa1, 0xa6))
}
/// Tinta principal: botoes primarios (texto na cor do fundo) e titulos.
pub(crate) fn accent_ink() -> egui::Color32 {
    pick((0x11, 0x11, 0x11), (0xee, 0xee, 0xef))
}
/// Azul do Muse, a unica cor de destaque para acoes. O mesmo azul nos dois temas, sempre com
/// letra branca por cima, como o Adrian pediu; #2563EB da 5,17:1 com o branco (o #3B82F6 dava 3,68:1).
pub(crate) fn accent_blue() -> egui::Color32 {
    pick((0x25, 0x63, 0xeb), (0x25, 0x63, 0xeb))
}
/// Azul para texto e tracos sobre o fundo do app: #2563EB no claro (5,17:1) e #3B82F6 no escuro
/// (5,35:1; o #2563EB so daria 3,81:1 sobre o preto).
pub(crate) fn accent_link() -> egui::Color32 {
    pick((0x25, 0x63, 0xeb), (0x3b, 0x82, 0xf6))
}
/// Texto sobre o azul do Muse: sempre branco.
pub(crate) fn on_accent() -> egui::Color32 {
    egui::Color32::WHITE
}

/// Variantes de botao do sistema de design (skill ui_design_system). Toda tela
/// usa uma destas tres funcoes em vez de montar o botao na mao, para que todos
/// os botoes tenham a mesma altura, o mesmo raio e o mesmo respiro.
pub(crate) fn primary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(on_accent()).strong())
        .fill(accent_blue())
        .corner_radius(egui::CornerRadius::same(8))
}
pub(crate) fn secondary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(text_primary()))
        .corner_radius(egui::CornerRadius::same(8))
}
pub(crate) fn ghost_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(accent_link()))
        .frame(false)
        .corner_radius(egui::CornerRadius::same(8))
}
pub(crate) fn accent_emerald() -> egui::Color32 {
    pick((0x34, 0x65, 0x38), (0x6f, 0xcf, 0x8a))
}
pub(crate) fn danger_red() -> egui::Color32 {
    pick((0x9f, 0x2f, 0x2d), (0xf2, 0x8b, 0x82))
}
pub(crate) fn warn_amber() -> egui::Color32 {
    pick((0x95, 0x64, 0x00), (0xe3, 0xb3, 0x41))
}
pub(crate) fn danger_tint() -> egui::Color32 {
    pick((0xfd, 0xeb, 0xec), (0x2a, 0x15, 0x17))
}
pub(crate) fn hover_fill() -> egui::Color32 {
    pick((0xef, 0xee, 0xea), (0x24, 0x24, 0x27))
}
pub(crate) fn press_fill() -> egui::Color32 {
    pick((0xe3, 0xe2, 0xde), (0x2e, 0x2e, 0x32))
}

/// Largura maxima do conteudo central (conversa e campo de mensagem).
pub(crate) const CONTENT_MAX_W: f32 = 560.0;

pub(crate) const APPROVAL_SUMMARY_MAX_CHARS: usize = 200;
pub(crate) const TOOL_OUTPUT_PREVIEW_CHARS: usize = 600;

pub(crate) fn apply_theme(ctx: &egui::Context, dark: bool) {
    DARK_THEME.store(dark, Ordering::Relaxed);
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = bg_panel();
    visuals.window_fill = bg_elevated();
    visuals.window_stroke = egui::Stroke::new(1.0_f32, border_subtle());
    visuals.extreme_bg_color = bg_root();
    visuals.faint_bg_color = bg_panel();
    visuals.override_text_color = Some(text_primary());
    visuals.hyperlink_color = accent_link();
    visuals.selection.bg_fill = press_fill();
    visuals.selection.stroke = egui::Stroke::new(2.0_f32, accent_link());
    visuals.widgets.noninteractive.bg_fill = bg_panel();
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, border_subtle());
    visuals.widgets.inactive.bg_fill = bg_elevated();
    visuals.widgets.inactive.weak_bg_fill = bg_elevated();
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, border_control());
    visuals.widgets.hovered.bg_fill = hover_fill();
    visuals.widgets.hovered.weak_bg_fill = hover_fill();
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, accent_link());
    visuals.widgets.active.bg_fill = press_fill();
    visuals.widgets.active.weak_bg_fill = press_fill();
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, accent_link());
    visuals.window_corner_radius = egui::CornerRadius::same(8);
    for w in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        w.corner_radius = egui::CornerRadius::same(8);
    }
    // Janelas e menus flutuam sobre a pagina: sombra suave (mais forte no escuro) separa as camadas.
    let shadow_alpha = if dark { 110 } else { 22 };
    let shadow = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: egui::Color32::from_black_alpha(shadow_alpha),
    };
    visuals.window_shadow = shadow;
    visuals.popup_shadow = shadow;
    visuals.menu_corner_radius = egui::CornerRadius::same(8);
    ctx.set_visuals(visuals);
    // Escala propria: o padrao do egui tem texto "small" de 9 px, pequeno demais para ler.
    ctx.style_mut(|style| {
        use egui::{
            FontFamily::{Monospace, Proportional},
            FontId, TextStyle,
        };
        style.text_styles = [
            (TextStyle::Heading, FontId::new(20.0, Proportional)),
            (TextStyle::Body, FontId::new(14.0, Proportional)),
            (TextStyle::Button, FontId::new(14.0, Proportional)),
            (TextStyle::Small, FontId::new(12.0, Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, Monospace)),
        ]
        .into();
        // Respiro proprio: o padrao do egui deixa botoes apertados e janelas/menus
        // colados nas bordas. Escala do sistema de design: altura de botao 36,
        // com respiro lateral 16 e vertical 11.
        style.spacing.button_padding = egui::vec2(16.0, 11.0);
        style.spacing.interact_size.y = 36.0;
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.window_margin = egui::Margin::same(16);
        style.spacing.menu_margin = egui::Margin::same(8);
        style.spacing.indent = 16.0;
        // Transicoes um pouco mais rapidas que o padrao do egui (0,083 s), sem pular.
        style.animation_time = 0.18;
    });
}
