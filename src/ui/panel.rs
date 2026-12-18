//! On-demand Win32 control-panel window backed by its own SDR D3D11 device and
//! an `egui-directx11` renderer. The whole graphics stack is created here and
//! dropped when the window is closed; the tray-only state holds none of it.
//!
//! This is a hand-written Win32 ↔ egui bridge (no winit): messages become
//! `egui::RawInput` events and `egui::FullOutput` is rendered to a flip-discard
//! swap chain. A 16 ms timer owned by `ui/mod.rs` drives repaints.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::OnceLock;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{HBRUSH, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GetClientRect, GetSystemMetrics, GetWindowLongPtrW, IDC_ARROW,
    LoadCursorW, MINMAXINFO, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, WM_CHAR, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSEXW,
    WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, w};

use super::{UiState, live, theme, view};
use crate::model::{DeviceKind, DisplayInfo, EnginePhase, MonitorKey};
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

pub(crate) const TIMER_PANEL: usize = 1;
const PANEL_CLASS_NAME: PCWSTR = w!("DisplayStretchPanelWindow");
const WM_IME_CHAR: u32 = 0x0286;
const MIN_CLIENT_WIDTH: f32 = 780.0;
const MIN_CLIENT_HEIGHT: f32 = 560.0;

static PANEL_CLASS: OnceLock<std::result::Result<(), String>> = OnceLock::new();

pub(super) fn uncovered_desktop(
    displays: &[DisplayInfo],
    key: &MonitorKey,
) -> Option<(DisplayInfo, DisplayInfo)> {
    let target = displays.iter().find(|d| d.key.same_connector(key))?;
    let safe = displays
        .iter()
        .filter(|d| {
            d.has_desktop()
                && !d.key.same_connector(key)
                && !d.is_vdd
                && d.device_kind != DeviceKind::Virtual
        })
        .max_by_key(|d| (d.device_kind == DeviceKind::Internal, d.is_primary))?;
    Some((target.clone(), safe.clone()))
}

pub(super) fn keep_controls_visible(hwnd: HWND, target: &DisplayInfo, desktop: &DisplayInfo) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsIconic, IsZoomed, SW_RESTORE, ShowWindow,
    };
    let mut rect = RECT::default();
    unsafe {
        if IsIconic(hwnd).as_bool() || GetWindowRect(hwnd, &mut rect).is_err() {
            return;
        }
        let center_x = rect.left + (rect.right - rect.left) / 2;
        let center_y = rect.top + (rect.bottom - rect.top) / 2;
        if !(target.x..target.x + target.width as i32).contains(&center_x)
            || !(target.y..target.y + target.height as i32).contains(&center_y)
        {
            return;
        }
        if IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = GetWindowRect(hwnd, &mut rect);
        }
        let w = (rect.right - rect.left).min(desktop.width as i32);
        let h = (rect.bottom - rect.top).min((desktop.height as i32 - 64).max(1));
        let _ = SetWindowPos(
            hwnd,
            None,
            desktop.x + (desktop.width as i32 - w) / 2,
            desktop.y + (desktop.height as i32 - h) / 2,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn register_panel_class() -> std::result::Result<(), String> {
    let module = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let icon = super::tray::app_icon().unwrap_or_default();
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(
            CS_HREDRAW.0 | CS_VREDRAW.0,
        ),
        lpfnWndProc: Some(panel_wndproc),
        hInstance: hinstance,
        hIcon: icon,
        hCursor: cursor,
        hbrBackground: HBRUSH::default(),
        lpszClassName: PANEL_CLASS_NAME,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&class) };
    if atom == 0 {
        let error = unsafe { windows::Win32::Foundation::GetLastError() };
        if error.0 != 1410 {
            return Err(format!(
                "RegisterClassExW(DisplayStretchPanelWindow): {error:?}"
            ));
        }
    }
    Ok(())
}

fn ensure_panel_class() -> Result<()> {
    match PANEL_CLASS.get_or_init(register_panel_class) {
        Ok(()) => Ok(()),
        Err(error) => Err(anyhow!("无法注册控制面板窗口类：{error}")),
    }
}

unsafe extern "system" fn panel_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut UiState;
    if raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *raw };
    state.on_panel_message(hwnd, msg, wparam, lparam)
}

/// Enforce a readable minimum window size in physical pixels for the current
/// per-monitor DPI. Called by the parent module on `WM_GETMINMAXINFO`.
pub(crate) fn apply_min_track_size(hwnd: HWND, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
    let scale = dpi / 96.0;
    let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
    info.ptMinTrackSize.x = (MIN_CLIENT_WIDTH * scale) as i32;
    info.ptMinTrackSize.y = (MIN_CLIENT_HEIGHT * scale) as i32;
}

pub(crate) struct PanelState {
    pub(crate) hwnd: HWND,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    render_target: Option<ID3D11RenderTargetView>,
    egui_ctx: egui::Context,
    renderer: egui_directx11::Renderer,
    previews: live::Previews,
    excluded: bool,
    started: Instant,
    dpi_scale: f32,
    width: u32,
    height: u32,
    swap_width: u32,
    swap_height: u32,
    events: Vec<egui::Event>,
    pointer_pos: Option<egui::Pos2>,
    primary_down: bool,
    secondary_down: bool,
    middle_down: bool,
    pending_high_surrogate: Option<u16>,
    pending_primary_click: Option<egui::Pos2>,
}

impl PanelState {
    pub(crate) fn create(state: &mut UiState) -> Result<Self> {
        ensure_panel_class()?;
        let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
        let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
        let dpi = unsafe { GetDpiForSystem() }.max(96);
        let scale = dpi as f32 / 96.0;
        // Fit the initial window inside the primary screen, leaving room for
        // the taskbar. On small laptop screens the body scrolls; it never
        // starts larger than the usable desktop.
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(600);
        let outer_w = ((1110.0 * scale).round() as i32).min(screen_w - 48);
        let outer_h = ((782.0 * scale).round() as i32).min(screen_h - 96);
        let title = super::wide("DisplayStretch 控制面板");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                PANEL_CLASS_NAME,
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                outer_w,
                outer_h,
                None,
                None,
                Some(hinstance),
                Some(state as *const UiState as *const c_void),
            )
        }
        .context("CreateWindowExW(DisplayStretchPanelWindow)")?;

        match Self::create_for_window(hwnd, state) {
            Ok(panel) => Ok(panel),
            Err(error) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Err(error)
            }
        }
    }

    fn create_for_window(hwnd: HWND, state: &mut UiState) -> Result<Self> {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect) }.context("GetClientRect(panel)")?;
        let width = (rect.right - rect.left).max(1) as u32;
        let height = (rect.bottom - rect.top).max(1) as u32;

        let (device, context) = create_ui_device()?;
        let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .context("CreateDXGIFactory2(ui)")?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swap_chain =
            unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None) }
                .context("CreateSwapChainForHwnd(ui)")?;
        let render_target = create_render_target(&device, &swap_chain)?;

        let egui_ctx = egui::Context::default();
        theme::configure_style(&egui_ctx);
        let (fonts, font_warning) = theme::load_fonts();
        egui_ctx.set_fonts(fonts);
        state.ui.font_warning = font_warning;
        let renderer =
            egui_directx11::Renderer::new(&device).context("egui-directx11 Renderer::new")?;

        log::info!(
            "控制面板渲染资源已创建：独立 SDR D3D11 设备，{}×{}，flip-discard 2 缓冲，DPI scale={dpi}",
            width,
            height
        );

        Ok(Self {
            hwnd,
            device,
            context,
            swap_chain,
            render_target: Some(render_target),
            egui_ctx,
            renderer,
            previews: live::Previews::default(),
            excluded: false,
            started: Instant::now(),
            dpi_scale: dpi / 96.0,
            width,
            height,
            swap_width: width,
            swap_height: height,
            events: Vec::new(),
            pointer_pos: None,
            primary_down: false,
            secondary_down: false,
            middle_down: false,
            pending_high_surrogate: None,
            pending_primary_click: None,
        })
    }

    fn logical_size(&self) -> egui::Vec2 {
        egui::vec2(
            self.width as f32 / self.dpi_scale.max(0.25),
            self.height as f32 / self.dpi_scale.max(0.25),
        )
    }

    fn local_pos(&self, lparam: LPARAM) -> egui::Pos2 {
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        egui::pos2(x / self.dpi_scale.max(0.25), y / self.dpi_scale.max(0.25))
    }

    fn modifiers(&self) -> egui::Modifiers {
        let down = |vk: u16| (unsafe { GetKeyState(i32::from(vk)) } as u16 & 0x8000) != 0;
        let ctrl = down(VK_CONTROL.0);
        egui::Modifiers {
            alt: down(VK_MENU.0),
            ctrl,
            shift: down(VK_SHIFT.0),
            mac_cmd: false,
            command: ctrl || down(VK_LWIN.0) || down(VK_RWIN.0),
        }
    }

    fn push_pointer_button(&mut self, button: egui::PointerButton, pos: egui::Pos2, pressed: bool) {
        let modifiers = self.modifiers();
        self.pointer_pos = Some(pos);
        // Windows normally sends WM_MOUSEMOVE before a button message, but it
        // is not guaranteed (and a synthetic/window-directed click may omit
        // it). Always update egui's hover position before the button edge so
        // hit-testing never uses a stale pointer location.
        self.events.push(egui::Event::PointerMoved(pos));
        self.events.push(egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers,
        });
    }

    fn push_text_char(&mut self, raw: u16) {
        if raw == 0 {
            return;
        }
        // Control characters (Enter, Tab, Backspace, Escape) are handled by
        // Key events; never insert them as text.
        if raw < 0x20 || raw == 0x7F {
            self.pending_high_surrogate = None;
            return;
        }
        if (0xD800..=0xDBFF).contains(&raw) {
            self.pending_high_surrogate = Some(raw);
            return;
        }
        let scalar = if (0xDC00..=0xDFFF).contains(&raw) {
            match self.pending_high_surrogate.take() {
                Some(high) => {
                    let combined =
                        0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(raw) - 0xDC00);
                    char::from_u32(combined)
                }
                None => None,
            }
        } else {
            self.pending_high_surrogate = None;
            char::from_u32(u32::from(raw))
        };
        if let Some(character) = scalar {
            let modifiers = self.modifiers();
            // With Ctrl or Alt held, WM_CHAR can carry shortcut control codes;
            // egui's shortcut handling reads Key events, not Text.
            if !modifiers.ctrl && !modifiers.alt {
                self.events.push(egui::Event::Text(character.to_string()));
            }
        }
    }

    fn key_event(&mut self, vk: u32, pressed: bool, repeat: bool) -> bool {
        let Some(key) = egui_key_from_vk(vk) else {
            return false;
        };
        let modifiers = self.modifiers();
        self.events.push(egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers,
        });
        true
    }

    pub(crate) fn on_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if std::env::var_os("DISPLAYSTRETCH_INPUT_DEBUG").is_some()
            && matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEWHEEL)
        {
            log::info!(
                "input debug: msg=0x{msg:04X} wparam=0x{:X} pos={:?} primary_down={} events_before={}",
                wparam.0,
                self.local_pos(lparam),
                self.primary_down,
                self.events.len()
            );
        }
        match msg {
            WM_MOUSEMOVE => {
                let pos = self.local_pos(lparam);
                self.pointer_pos = Some(pos);
                self.events.push(egui::Event::PointerMoved(pos));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                self.primary_down = true;
                let pos = self.local_pos(lparam);
                unsafe {
                    // A real click may arrive on a panel that was reopened from
                    // the tray while Windows' foreground lock was active.
                    // Receiving the click itself grants foreground rights.
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(Some(hwnd));
                    SetCapture(hwnd);
                }
                self.push_pointer_button(egui::PointerButton::Primary, pos, true);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if self.primary_down {
                    let _ = unsafe { ReleaseCapture() };
                }
                self.primary_down = false;
                let pos = self.local_pos(lparam);
                self.push_pointer_button(egui::PointerButton::Primary, pos, false);
                self.pending_primary_click = Some(pos);
                LRESULT(0)
            }
            WM_RBUTTONDOWN | WM_RBUTTONUP => {
                let pressed = msg == WM_RBUTTONDOWN;
                self.secondary_down = pressed;
                let pos = self.local_pos(lparam);
                self.push_pointer_button(egui::PointerButton::Secondary, pos, pressed);
                LRESULT(0)
            }
            WM_MBUTTONDOWN | WM_MBUTTONUP => {
                let pressed = msg == WM_MBUTTONDOWN;
                self.middle_down = pressed;
                let pos = self.local_pos(lparam);
                self.push_pointer_button(egui::PointerButton::Middle, pos, pressed);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let wheel_ticks = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / 120.0;
                let modifiers = self.modifiers();
                self.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, wheel_ticks),
                    phase: egui::TouchPhase::Move,
                    modifiers,
                });
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam.0 as u32;
                let repeat = (lparam.0 & (1 << 30)) != 0;
                if self.key_event(vk, true, repeat) {
                    LRESULT(0)
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_KEYUP | WM_SYSKEYUP => {
                let vk = wparam.0 as u32;
                if self.key_event(vk, false, false) {
                    LRESULT(0)
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_CHAR | WM_IME_CHAR => {
                self.push_text_char((wparam.0 & 0xFFFF) as u16);
                LRESULT(0)
            }
            WM_SETFOCUS => LRESULT(0),
            WM_KILLFOCUS => {
                let pos = self.pointer_pos.unwrap_or_else(|| egui::pos2(0.0, 0.0));
                for (down, button) in [
                    (self.primary_down, egui::PointerButton::Primary),
                    (self.secondary_down, egui::PointerButton::Secondary),
                    (self.middle_down, egui::PointerButton::Middle),
                ] {
                    if down {
                        self.push_pointer_button(button, pos, false);
                    }
                }
                self.primary_down = false;
                self.secondary_down = false;
                self.middle_down = false;
                self.pending_high_surrogate = None;
                LRESULT(0)
            }
            WM_SIZE => {
                let width = (lparam.0 & 0xFFFF) as u32;
                let height = ((lparam.0 >> 16) & 0xFFFF) as u32;
                self.width = width;
                self.height = height;
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi > 0 {
                    self.dpi_scale = new_dpi as f32 / 96.0;
                }
                if lparam.0 != 0 {
                    let suggested = unsafe { &*(lparam.0 as *const RECT) };
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            suggested.left,
                            suggested.top,
                            suggested.right - suggested.left,
                            suggested.bottom - suggested.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                }
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn resize_swap_chain(&mut self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Ok(());
        }
        if self.width == self.swap_width
            && self.height == self.swap_height
            && self.render_target.is_some()
        {
            return Ok(());
        }
        self.render_target = None;
        unsafe {
            self.swap_chain
                .ResizeBuffers(
                    2,
                    self.width,
                    self.height,
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )
                .context("ResizeBuffers(ui)")?;
        }
        self.render_target = Some(create_render_target(&self.device, &self.swap_chain)?);
        self.swap_width = self.width;
        self.swap_height = self.height;
        Ok(())
    }

    pub(crate) fn render(&mut self, state: &mut UiState) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            self.previews.stop(&mut self.renderer);
            return Ok(());
        }
        self.resize_swap_chain()?;
        let Some(render_target) = self.render_target.clone() else {
            return Ok(());
        };

        // Resolve the theme each frame so follow-system reacts to Windows
        // setting changes. Palette visuals for both themes were installed once.
        let settings = state.settings();
        let snapshot = state.snapshot();
        let live = state.ui.page == view::Page::Output
            && !settings.preview_paused
            && !matches!(
                snapshot.phase,
                EnginePhase::Starting | EnginePhase::Stopping | EnginePhase::Calibrating
            );
        // Excluding just our panel removes recursive mirrors on either desktop.
        let exclude = live || snapshot.phase.is_active();
        if self.excluded != exclude {
            let affinity = if exclude {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            };
            if let Err(error) = unsafe { SetWindowDisplayAffinity(self.hwnd, affinity) } {
                log::warn!("无法更改控制面板捕获排除状态：{error}");
            }
            self.excluded = exclude;
        }
        if live {
            self.previews
                .update(&self.device, &mut self.renderer, &settings, &snapshot);
        } else {
            self.previews.stop(&mut self.renderer);
        }
        let dark = match settings.theme {
            crate::model::ThemePreference::Light => false,
            crate::model::ThemePreference::Dark => true,
            crate::model::ThemePreference::System => {
                !theme::system_prefers_light_theme().unwrap_or(true)
            }
        };
        self.egui_ctx.set_theme(if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });

        let logical = self.logical_size();
        let focused = unsafe { GetFocus() } == self.hwnd;
        let modifiers = self.modifiers();
        let events = std::mem::take(&mut self.events);
        let debug_events =
            if std::env::var_os("DISPLAYSTRETCH_INPUT_DEBUG").is_some() && !events.is_empty() {
                Some(events.clone())
            } else {
                None
            };
        let mut events = events;
        // Some synthetic-input / accessibility drivers restore the cursor in
        // the same frame as the click, producing [down, up, move-away]. A real
        // user can also flick the mouse away within one 16 ms frame. Pin this
        // frame's pointer to the click position so egui's widget hit-test sees
        // the completed click; the next real mouse move repositions hover.
        if let Some(click_pos) = self.pending_primary_click.take() {
            if self.pointer_pos != Some(click_pos) {
                events.push(egui::Event::PointerMoved(click_pos));
                self.pointer_pos = Some(click_pos);
            }
        }
        let mut raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(logical.x.max(1.0), logical.y.max(1.0)),
            )),
            time: Some(self.started.elapsed().as_secs_f64()),
            modifiers,
            events,
            focused,
            system_theme: theme::system_prefers_light_theme().map(|light| {
                if light {
                    egui::Theme::Light
                } else {
                    egui::Theme::Dark
                }
            }),
            ..Default::default()
        };
        if let Some(viewport) = raw_input.viewports.get_mut(&egui::ViewportId::ROOT) {
            viewport.native_pixels_per_point = Some(self.dpi_scale);
        }
        let output = self.egui_ctx.run_ui(raw_input, |ui| {
            view::show(ui, state, &self.previews, &settings, &snapshot);
        });
        let (renderer_output, _platform_output, _viewport_output) =
            egui_directx11::split_output(output);
        if let Some(debug_events) = debug_events {
            let (hover, down, interact_pos) = self.egui_ctx.input(|input| {
                (
                    input.pointer.hover_pos(),
                    input.pointer.any_down(),
                    input.pointer.interact_pos(),
                )
            });
            log::info!(
                "egui input debug: events={debug_events:?} hover={hover:?} down={down} interact={interact_pos:?}"
            );
        }

        unsafe {
            self.context
                .ClearRenderTargetView(&render_target, &[0.11, 0.11, 0.11, 1.0]);
            self.renderer
                .render(
                    &self.context,
                    &render_target,
                    &self.egui_ctx,
                    renderer_output,
                )
                .context("egui-directx11 render")?;
            self.context.PSSetShaderResources(0, Some(&[None]));
        }
        let present = unsafe { self.swap_chain.Present(1, DXGI_PRESENT(0)) };
        if present.is_err() {
            bail!("Present(ui) 失败：{present:?}（设备可能已移除）");
        }
        Ok(())
    }
}

impl Drop for PanelState {
    fn drop(&mut self) {
        self.previews.stop(&mut self.renderer);
        self.render_target = None;
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        // Resources drop here: renderer, egui context (font bytes), device
        // context, device, swap chain. The HWND itself was destroyed by the
        // caller before this value was dropped.
        log::info!("控制面板 D3D11 设备/交换链/Renderer/egui 上下文已释放");
        let _ = &self.device;
    }
}

fn create_ui_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let try_create =
        |driver: D3D_DRIVER_TYPE| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut feature = D3D_FEATURE_LEVEL::default();
            unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    windows::Win32::Foundation::HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(D3D11_CREATE_DEVICE_BGRA_SUPPORT.0),
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    Some(&mut feature),
                    Some(&mut context),
                )?;
            }
            Ok((
                device.ok_or_else(|| {
                    windows::core::Error::from(windows::Win32::Foundation::E_FAIL)
                })?,
                context.ok_or_else(|| {
                    windows::core::Error::from(windows::Win32::Foundation::E_FAIL)
                })?,
            ))
        };
    try_create(D3D_DRIVER_TYPE_HARDWARE)
        .or_else(|_| try_create(D3D_DRIVER_TYPE_WARP))
        .context("无法创建控制面板 SDR D3D11 设备（硬件与 WARP 均失败）")
}

fn create_render_target(
    device: &ID3D11Device,
    swap_chain: &IDXGISwapChain1,
) -> Result<ID3D11RenderTargetView> {
    let back_buffer: ID3D11Texture2D =
        unsafe { swap_chain.GetBuffer(0) }.context("GetBuffer(ui)")?;
    let mut view: Option<ID3D11RenderTargetView> = None;
    unsafe { device.CreateRenderTargetView(&back_buffer, None, Some(&mut view)) }
        .context("CreateRenderTargetView(ui)")?;
    view.ok_or_else(|| anyhow!("控制面板渲染目标视图为空"))
}

#[test]
fn panel_prefers_an_internal_desktop_over_an_active_virtual_one() {
    fn screen(id: u32, device_kind: DeviceKind) -> DisplayInfo {
        DisplayInfo {
            key: MonitorKey {
                adapter_luid: 11,
                target_id: id,
                gdi_device: id.to_string(),
            },
            width: 1920,
            height: 1080,
            device_kind,
            ..Default::default()
        }
    }
    let monitors = [
        screen(1, DeviceKind::External),
        screen(2, DeviceKind::Virtual),
        screen(3, DeviceKind::Internal),
    ];
    let target = &monitors[0].key;
    assert!(uncovered_desktop(&monitors[..2], target).is_none());
    assert_eq!(uncovered_desktop(&monitors, target).unwrap().1, monitors[2]);
}

#[test]
#[ignore = "requires two independent physical desktops and Windows Graphics Capture"]
fn live_previews_receive_both_desktops_and_release_frames() {
    use crate::model::{AppSettings, EngineSnapshot};
    use crate::platform::{display_topo, runtime};
    use std::time::Duration;
    runtime::init_process_dpi_awareness();
    let settings = AppSettings::default();
    let snapshot = EngineSnapshot {
        displays: display_topo::connected_displays(),
        ..Default::default()
    };
    let src = settings.mirror_display(&snapshot.displays).unwrap();
    let dst = settings.output_display(&snapshot.displays).unwrap();
    assert!(src.has_desktop() && dst.has_desktop());
    assert_ne!(src.key, dst.key);
    let (device, context) = create_ui_device().unwrap();
    let mut renderer = egui_directx11::Renderer::new(&device).unwrap();
    // Exercise the actual egui shader and SRV lifetime on an offscreen
    // target. Never read back or store the desktop's pixels.
    use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC};
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 640,
        Height: 180,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        MipLevels: 1,
        ArraySize: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    let mut target: Option<ID3D11RenderTargetView> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .unwrap();
        device
            .CreateRenderTargetView(texture.as_ref().unwrap(), None, Some(&mut target))
            .unwrap();
    }
    let ctx = egui::Context::default();
    let target = target.unwrap();
    let mut previews = live::Previews::default();
    for _ in 0..2 {
        let start = Instant::now();
        let mut texture_ids = std::collections::HashSet::new();
        while start.elapsed() < Duration::from_secs(5) {
            previews.update(&device, &mut renderer, &settings, &snapshot);
            if previews.0.iter().all(|f| f.image().is_some()) {
                let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(640., 180.),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        for (i, feed) in previews.0.iter().enumerate() {
                            let (id, _) = feed.image().unwrap();
                            texture_ids.insert(id);
                            let dst = egui::Rect::from_min_size(
                                egui::pos2(i as f32 * 320., 0.),
                                egui::vec2(320., 180.),
                            );
                            ui.painter().image(
                                id,
                                dst,
                                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                                egui::Color32::WHITE,
                            );
                        }
                    },
                );
                renderer
                    .render(
                        &context,
                        &target,
                        &ctx,
                        egui_directx11::split_output(output).0,
                    )
                    .unwrap();
                unsafe {
                    context.PSSetShaderResources(0, Some(&[None]));
                }
                if texture_ids.len() > 2 && start.elapsed() > Duration::from_millis(500) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for (feed, expected) in previews.0.iter().zip([src, dst]) {
            assert_eq!(feed.error(), None);
            let (_, size) = feed.image().expect("expected a live WGC texture");
            assert_eq!(size, (expected.width, expected.height));
            println!(
                "{} {}: {size:?}",
                expected.device_kind.label(),
                expected.short_name()
            );
        }
        println!("Rendered {} distinct frame textures", texture_ids.len());
        assert!(texture_ids.len() > 2, "neither feed updated");
        previews.stop(&mut renderer);
        assert!(previews.0.iter().all(|f| f.image().is_none()));
    }
}

fn egui_key_from_vk(vk: u32) -> Option<egui::Key> {
    use egui::Key;
    Some(match vk {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::ArrowLeft,
        0x26 => Key::ArrowUp,
        0x27 => Key::ArrowRight,
        0x28 => Key::ArrowDown,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x30 => Key::Num0,
        0x31 => Key::Num1,
        0x32 => Key::Num2,
        0x33 => Key::Num3,
        0x34 => Key::Num4,
        0x35 => Key::Num5,
        0x36 => Key::Num6,
        0x37 => Key::Num7,
        0x38 => Key::Num8,
        0x39 => Key::Num9,
        0x41 => Key::A,
        0x42 => Key::B,
        0x43 => Key::C,
        0x44 => Key::D,
        0x45 => Key::E,
        0x46 => Key::F,
        0x47 => Key::G,
        0x48 => Key::H,
        0x49 => Key::I,
        0x4A => Key::J,
        0x4B => Key::K,
        0x4C => Key::L,
        0x4D => Key::M,
        0x4E => Key::N,
        0x4F => Key::O,
        0x50 => Key::P,
        0x51 => Key::Q,
        0x52 => Key::R,
        0x53 => Key::S,
        0x54 => Key::T,
        0x55 => Key::U,
        0x56 => Key::V,
        0x57 => Key::W,
        0x58 => Key::X,
        0x59 => Key::Y,
        0x5A => Key::Z,
        0x60 => Key::Num0,
        0x61 => Key::Num1,
        0x62 => Key::Num2,
        0x63 => Key::Num3,
        0x64 => Key::Num4,
        0x65 => Key::Num5,
        0x66 => Key::Num6,
        0x67 => Key::Num7,
        0x68 => Key::Num8,
        0x69 => Key::Num9,
        0x70 => Key::F1,
        0x71 => Key::F2,
        0x72 => Key::F3,
        0x73 => Key::F4,
        0x74 => Key::F5,
        0x75 => Key::F6,
        0x76 => Key::F7,
        0x77 => Key::F8,
        0x78 => Key::F9,
        0x79 => Key::F10,
        0x7A => Key::F11,
        0x7B => Key::F12,
        _ => return None,
    })
}
