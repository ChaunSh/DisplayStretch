//! Small safe wrappers for runtime window/pointer queries used by the engine
//! state machine. All raw Win32 calls stay inside this platform module.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LBUTTON, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowDisplayAffinity, GetWindowTextLengthW, GetWindowTextW, IsIconic,
    IsWindow, IsWindowVisible, MB_ICONERROR, MB_OK, MessageBoxW,
};
use windows::core::PCWSTR;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowRuntimeState {
    pub exists: bool,
    pub visible: bool,
    pub minimized: bool,
    pub title: String,
    /// True when the window declares capture exclusion or monitor-only affinity
    /// (`WDA_EXCLUDEFROMCAPTURE` / `WDA_MONITOR`).
    pub capture_protected: bool,
}

fn hwnd_from_isize(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

fn window_title(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0_u16; length as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..copied as usize])
}

/// Snapshot the state needed to detect closed/minimized/capture-protected
/// windows. Never panics on a stale handle.
pub fn window_state(raw_hwnd: isize) -> WindowRuntimeState {
    if raw_hwnd == 0 {
        return WindowRuntimeState::default();
    }
    let hwnd = hwnd_from_isize(raw_hwnd);
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return WindowRuntimeState::default();
    }
    let title = window_title(hwnd);
    let mut affinity = 0_u32;
    let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) };
    WindowRuntimeState {
        exists: true,
        visible: unsafe { IsWindowVisible(hwnd).as_bool() },
        minimized: unsafe { IsIconic(hwnd).as_bool() },
        title,
        // WDA_NONE = 0, WDA_MONITOR = 1, WDA_EXCLUDEFROMCAPTURE = 0x11.
        capture_protected: affinity == 1 || affinity == 0x11,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerState {
    pub screen_x: i32,
    pub screen_y: i32,
    pub left_down: bool,
    pub shift_down: bool,
    pub ctrl_down: bool,
    pub alt_down: bool,
}

fn key_down(vk: u16) -> bool {
    (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
}

/// Poll the cursor and relevant modifier keys. Used by the calibration overlay
/// to drag corner handles without taking focus from the control panel.
pub fn pointer_state() -> Option<PointerState> {
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return None;
    }
    Some(PointerState {
        screen_x: point.x,
        screen_y: point.y,
        left_down: key_down(VK_LBUTTON.0),
        shift_down: key_down(VK_SHIFT.0),
        ctrl_down: key_down(VK_CONTROL.0),
        alt_down: key_down(VK_MENU.0),
    })
}

/// Convert desktop coordinates to output-window client pixels.
pub fn screen_to_client(raw_hwnd: isize, x: i32, y: i32) -> Option<(i32, i32)> {
    if raw_hwnd == 0 {
        return None;
    }
    let mut point = POINT { x, y };
    if !unsafe { ScreenToClient(hwnd_from_isize(raw_hwnd), &mut point) }.as_bool() {
        return None;
    }
    Some((point.x, point.y))
}

/// Opt the process into Per-Monitor DPI Awareness V2 before any HWND exists.
/// The embedded manifest declares the same mode; this call makes diagnostics
/// and unusual host processes (where manifest activation is bypassed) behave
/// consistently.
pub fn init_process_dpi_awareness() {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Show a fatal startup error even in the windowless release build.
pub fn show_error_box(title: &str, text: &str) {
    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(text_wide.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}
