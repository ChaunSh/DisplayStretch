//! Palette, egui styling, runtime-loaded system fonts and a few Windows shell
//! helpers used by the control panel. No font file is ever embedded.

use std::mem::size_of;
use std::path::Path;
use std::sync::Arc;

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke,
    TextStyle, Visuals,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HINSTANCE};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

/// Canonical install/config directory of the upstream Virtual Display Driver.
pub(crate) const VDD_DIRECTORY: &str = "C:\\VirtualDisplayDriver";

/// Colours of one resolved theme (light or dark). The UI never reads colours
/// from egui's default visuals directly, which keeps contrast predictable.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(crate) struct Palette {
    pub(crate) dark: bool,
    pub(crate) window_bg: Color32,
    pub(crate) card: Color32,
    pub(crate) card_alt: Color32,
    pub(crate) border: Color32,
    pub(crate) divider: Color32,
    pub(crate) text: Color32,
    pub(crate) text_secondary: Color32,
    pub(crate) text_muted: Color32,
    pub(crate) accent: Color32,
    pub(crate) accent_hover: Color32,
    pub(crate) accent_soft: Color32,
    pub(crate) on_accent: Color32,
    pub(crate) success: Color32,
    pub(crate) success_soft: Color32,
    pub(crate) warning: Color32,
    pub(crate) warning_soft: Color32,
    pub(crate) danger: Color32,
    pub(crate) danger_soft: Color32,
    pub(crate) neutral_soft: Color32,
    pub(crate) neutral_fg: Color32,
    pub(crate) input_bg: Color32,
    pub(crate) hover_bg: Color32,
    pub(crate) pressed_bg: Color32,
}

impl Palette {
    pub(crate) fn for_dark(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                window_bg: Color32::from_rgb(0x10, 0x17, 0x24),
                card: Color32::from_rgb(0x19, 0x23, 0x34),
                card_alt: Color32::from_rgb(0x1F, 0x2D, 0x42),
                border: Color32::from_rgb(0x34, 0x42, 0x58),
                divider: Color32::from_rgb(0x2C, 0x3A, 0x50),
                text: Color32::from_rgb(0xF1, 0xF5, 0xFC),
                text_secondary: Color32::from_rgb(0xC0, 0xCE, 0xE2),
                text_muted: Color32::from_rgb(0xA1, 0xB1, 0xC8),
                accent: Color32::from_rgb(0x8C, 0xB9, 0xFF),
                accent_hover: Color32::from_rgb(0xA5, 0xCE, 0xFF),
                accent_soft: Color32::from_rgb(0x1B, 0x38, 0x5E),
                on_accent: Color32::from_rgb(0x06, 0x1C, 0x38),
                success: Color32::from_rgb(0x6C, 0xCB, 0x5F),
                success_soft: Color32::from_rgb(0x1E, 0x33, 0x20),
                warning: Color32::from_rgb(0xF5, 0xD3, 0x6B),
                warning_soft: Color32::from_rgb(0x3C, 0x33, 0x1F),
                danger: Color32::from_rgb(0xFF, 0x99, 0xA4),
                danger_soft: Color32::from_rgb(0x45, 0x26, 0x2A),
                neutral_soft: Color32::from_rgb(0x35, 0x48, 0x63),
                neutral_fg: Color32::from_rgb(0xDE, 0xDE, 0xDE),
                input_bg: Color32::from_rgb(0x13, 0x1C, 0x2B),
                hover_bg: Color32::from_rgb(0x35, 0x48, 0x63),
                pressed_bg: Color32::from_rgb(0x44, 0x44, 0x44),
            }
        } else {
            Self {
                dark: false,
                window_bg: Color32::from_rgb(0xF1, 0xF5, 0xFB),
                card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                card_alt: Color32::from_rgb(0xF7, 0xF9, 0xFD),
                border: Color32::from_rgb(0xD6, 0xDF, 0xEC),
                divider: Color32::from_rgb(0xE5, 0xEA, 0xF2),
                text: Color32::from_rgb(0x15, 0x24, 0x3E),
                text_secondary: Color32::from_rgb(0x40, 0x55, 0x74),
                text_muted: Color32::from_rgb(0x57, 0x69, 0x83),
                accent: Color32::from_rgb(0x20, 0x5F, 0xD6),
                accent_hover: Color32::from_rgb(0x19, 0x4D, 0xBA),
                accent_soft: Color32::from_rgb(0xE9, 0xF1, 0xFF),
                on_accent: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                success: Color32::from_rgb(0x0F, 0x7B, 0x0F),
                success_soft: Color32::from_rgb(0xE6, 0xF4, 0xE2),
                warning: Color32::from_rgb(0x7A, 0x4B, 0x00),
                warning_soft: Color32::from_rgb(0xFF, 0xF4, 0xCE),
                danger: Color32::from_rgb(0xB4, 0x23, 0x18),
                danger_soft: Color32::from_rgb(0xFD, 0xE7, 0xE9),
                neutral_soft: Color32::from_rgb(0xE8, 0xEE, 0xF7),
                neutral_fg: Color32::from_rgb(0x35, 0x48, 0x63),
                input_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                hover_bg: Color32::from_rgb(0xEC, 0xF2, 0xFD),
                pressed_bg: Color32::from_rgb(0xE2, 0xE2, 0xE2),
            }
        }
    }

    /// Restrained Fluent-like egui visuals: flat fills, thin borders, small
    /// corner radii and a single accent colour. No gradients or animations.
    pub(crate) fn visuals(&self) -> Visuals {
        let mut v = if self.dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        // Selected rows need the foreground from selection.stroke.
        v.override_text_color = None;
        v.weak_text_color = Some(self.text_muted);
        v.panel_fill = self.window_bg;
        v.window_fill = self.card;
        v.window_stroke = Stroke::new(1.0, self.border);
        v.window_corner_radius = CornerRadius::same(8);
        v.window_shadow = Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(if self.dark { 96 } else { 36 }),
        };
        v.menu_corner_radius = CornerRadius::same(8);
        v.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(if self.dark { 110 } else { 44 }),
        };
        v.extreme_bg_color = self.input_bg;
        v.text_edit_bg_color = Some(self.input_bg);
        v.code_bg_color = self.card_alt;
        v.faint_bg_color = self.card_alt;
        v.warn_fg_color = self.warning;
        v.error_fg_color = self.danger;
        v.hyperlink_color = self.accent;
        v.selection.bg_fill = self.accent;
        v.selection.stroke = Stroke::new(1.0, self.on_accent);
        v.button_frame = true;
        v.collapsing_header_frame = false;
        v.indent_has_left_vline = false;
        v.striped = false;
        v.interact_cursor = Some(egui::CursorIcon::PointingHand);
        v.disabled_alpha = 0.5;
        v.slider_trailing_fill = true;

        let radius = CornerRadius::same(6);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = self.card;
        w.noninteractive.weak_bg_fill = self.card;
        w.noninteractive.bg_stroke = Stroke::new(1.0, self.border);
        w.noninteractive.fg_stroke = Stroke::new(1.0, self.text);
        w.noninteractive.corner_radius = radius;

        w.inactive.bg_fill = self.card_alt;
        w.inactive.weak_bg_fill = self.card_alt;
        w.inactive.bg_stroke = Stroke::new(1.0, self.border);
        w.inactive.fg_stroke = Stroke::new(1.0, self.text);
        w.inactive.corner_radius = radius;
        w.inactive.expansion = 0.0;

        w.hovered.bg_fill = self.hover_bg;
        w.hovered.weak_bg_fill = self.hover_bg;
        w.hovered.bg_stroke = Stroke::new(1.0, self.accent);
        w.hovered.fg_stroke = Stroke::new(1.0, self.text);
        w.hovered.corner_radius = radius;
        w.hovered.expansion = 0.0;

        w.active.bg_fill = self.pressed_bg;
        w.active.weak_bg_fill = self.pressed_bg;
        w.active.bg_stroke = Stroke::new(1.0, self.accent);
        w.active.fg_stroke = Stroke::new(1.0, self.text);
        w.active.corner_radius = radius;
        w.active.expansion = 0.0;

        w.open.bg_fill = self.hover_bg;
        w.open.weak_bg_fill = self.hover_bg;
        w.open.bg_stroke = Stroke::new(1.0, self.border);
        w.open.fg_stroke = Stroke::new(1.0, self.text);
        w.open.corner_radius = radius;
        w.open.expansion = 0.0;
        v
    }
}

/// Apply the fixed typography / spacing once when the panel is created. The
/// visuals for both egui themes are installed here as well; the per-frame code
/// only switches `ctx.set_theme(...)` when the resolved theme changes.
pub(crate) fn configure_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.0;
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.menu_margin = egui::Margin::same(6);
        style.spacing.window_margin = egui::Margin::same(12);
        style.spacing.interact_size = egui::vec2(40.0, 30.0);
        style.spacing.slider_width = 180.0;
        style.spacing.slider_rail_height = 4.0;
        style.spacing.combo_width = 180.0;
        style.spacing.text_edit_width = 160.0;
        style.spacing.icon_width = 14.0;
        style.spacing.icon_width_inner = 8.0;
        style.spacing.indent = 14.0;
        style.spacing.scroll.bar_width = 9.0;
        style.spacing.scroll.floating = false;
        style.spacing.tooltip_width = 420.0;
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(12.5, FontFamily::Proportional),
        );
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(14.5, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(21.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        );
    });
    let light = Palette::for_dark(false);
    let dark = Palette::for_dark(true);
    ctx.set_visuals_of(egui::Theme::Light, light.visuals());
    ctx.set_visuals_of(egui::Theme::Dark, dark.visuals());
}

/// Load a system Chinese font at runtime. Returns the definitions plus a
/// human-readable warning when no usable CJK font file was found.
pub(crate) fn load_fonts() -> (FontDefinitions, Option<String>) {
    let mut fonts = FontDefinitions::default();
    let mut chinese: Option<(&'static str, &'static str)> = None;
    for (key, path) in [
        ("msyh", "C:\\Windows\\Fonts\\msyh.ttc"),
        ("msyh", "C:\\Windows\\Fonts\\msyh.ttf"),
        ("simhei", "C:\\Windows\\Fonts\\simhei.ttf"),
        ("simsun", "C:\\Windows\\Fonts\\simsun.ttc"),
    ] {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if bytes.len() < 4 {
            continue;
        }
        // Cheap sanity check: TrueType/OpenType collections and single fonts
        // start with one of these four-byte tags. Refuse anything else instead
        // of feeding a malformed blob to the font backend (which panics).
        let tag = &bytes[..4];
        let looks_like_font =
            tag == b"ttcf" || tag == b"OTTO" || tag == b"true" || tag == [0x00, 0x01, 0x00, 0x00];
        if !looks_like_font {
            log::warn!("字体文件 {path} 头部不是可识别的 TrueType/OpenType 格式，已跳过");
            continue;
        }
        fonts
            .font_data
            .insert(key.to_owned(), Arc::new(FontData::from_owned(bytes)));
        chinese = Some((key, path));
        break;
    }

    let mut monospace_prefix: Option<&'static str> = None;
    let consolas = "C:\\Windows\\Fonts\\consola.ttf";
    if let Ok(bytes) = std::fs::read(consolas) {
        let tag = bytes.get(..4).unwrap_or(&[]);
        if tag == b"true" || tag == [0x00, 0x01, 0x00, 0x00] || tag == b"OTTO" {
            fonts
                .font_data
                .insert("consola".to_owned(), Arc::new(FontData::from_owned(bytes)));
            monospace_prefix = Some("consola");
        }
    }

    if let Some((key, path)) = chinese {
        log::info!("控制面板已加载系统字体：{path}");
        let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
        proportional.insert(0, key.to_owned());
        let monospace = fonts.families.entry(FontFamily::Monospace).or_default();
        let mut index = 0;
        if let Some(prefix) = monospace_prefix {
            monospace.insert(0, prefix.to_owned());
            index = 1;
        }
        // Append the CJK face behind Consolas so ASCII stays monospaced while
        // Chinese log text still has glyphs.
        monospace.insert(index.min(monospace.len()), key.to_owned());
        (fonts, None)
    } else {
        log::warn!(
            "未找到系统中文字体（msyh.ttc/msyh.ttf/simhei.ttf/simsun.ttc），控制面板中文可能显示为方块"
        );
        if let Some(prefix) = monospace_prefix {
            let monospace = fonts.families.entry(FontFamily::Monospace).or_default();
            monospace.insert(0, prefix.to_owned());
        }
        (
            fonts,
            Some(
                "未找到系统中文字体（msyh.ttc / msyh.ttf / simhei.ttf / simsun.ttc）。\
                 界面仍可运行，但中文可能显示为方块；请确认 Windows 已安装东亚语言字体。"
                    .to_owned(),
            ),
        )
    }
}

/// `HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\\AppsUseLightTheme`
/// — `Some(true)` means the Windows app theme is light, `None` when unknown.
pub(crate) fn system_prefers_light_theme() -> Option<bool> {
    let mut value: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status == ERROR_SUCCESS {
        Some(value != 0)
    } else {
        None
    }
}

/// Open `C:\\VirtualDisplayDriver` in Explorer. Returns a user-readable error
/// when the directory does not exist or the shell refuses to open it.
pub(crate) fn open_vdd_config_directory() -> std::result::Result<(), String> {
    let path = Path::new(VDD_DIRECTORY);
    if !path.is_dir() {
        return Err(format!(
            "未找到 {VDD_DIRECTORY} 目录。请先安装 Virtual Display Driver（VDD），安装后再试；\
             若你的 VDD 安装在别处，请在上方“配置路径”中查看驱动自行报告的实际路径。"
        ));
    }
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("C:\\VirtualDisplayDriver"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!(
            "无法打开 {VDD_DIRECTORY}（ShellExecuteW 返回 {}）。请手动用资源管理器打开该目录。",
            result.0 as isize
        ))
    }
}

#[allow(dead_code)]
fn _unused_import_anchor(_: Option<HINSTANCE>) {}
