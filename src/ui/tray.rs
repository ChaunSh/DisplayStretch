//! System-tray icon, its popup menu and the small Win32 plumbing around it.

use std::mem::size_of;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, HICON, IDI_APPLICATION, LoadIconW,
    MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow, TPM_RIGHTBUTTON, TrackPopupMenu,
    WM_NULL,
};
use windows::core::{PCWSTR, w};

/// Callback message the shell posts to the hidden tray window (legacy
/// NOTIFYICON_VERSION_0/3 callback: wParam = icon id, lParam = mouse message).
pub(crate) const WM_APP_TRAY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x31;

pub(crate) const TRAY_ID_OPEN: u32 = 0xE001;
pub(crate) const TRAY_ID_TOGGLE_OUTPUT: u32 = 0xE002;
pub(crate) const TRAY_ID_TOGGLE_CALIBRATION: u32 = 0xE003;
pub(crate) const TRAY_ID_EXIT: u32 = 0xE004;

const TRAY_ICON_ID: u32 = 1;

/// Owns the tray icon, its HICON and its popup menu. `added` tracks whether
/// the current shell instance knows about the icon (it is reset when Explorer
/// broadcasts `TaskbarCreated`).
pub(crate) struct Tray {
    hicon: HICON,
    hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    added: bool,
}

pub(super) fn app_icon() -> windows::core::Result<HICON> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    unsafe {
        let module = GetModuleHandleW(None)?;
        // winresource::set_icon uses resource ID 1 (MAKEINTRESOURCEW).
        LoadIconW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1)))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
    }
}

impl Tray {
    pub(crate) fn new() -> Result<Self> {
        let hicon = app_icon().context("加载托盘图标失败")?;
        let hmenu = unsafe { CreatePopupMenu() }.context("创建托盘菜单失败")?;
        let append = |flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
                      id: u32,
                      text: PCWSTR|
         -> Result<()> {
            unsafe { AppendMenuW(hmenu, flags, id as usize, text) }.context("填充托盘菜单失败")?;
            Ok(())
        };
        append(MF_STRING, TRAY_ID_OPEN, w!("打开控制面板"))?;
        append(MF_STRING, TRAY_ID_TOGGLE_OUTPUT, w!("开始或停止输出"))?;
        append(MF_STRING, TRAY_ID_TOGGLE_CALIBRATION, w!("进入或退出校准"))?;
        append(MF_SEPARATOR, 0, PCWSTR::null())?;
        append(MF_STRING, TRAY_ID_EXIT, w!("退出"))?;
        Ok(Self {
            hicon,
            hmenu,
            added: false,
        })
    }

    fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW::default();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = TRAY_ICON_ID;
        data
    }

    fn with_tip(mut data: NOTIFYICONDATAW, tip: &str) -> NOTIFYICONDATAW {
        write_fixed(&mut data.szTip, tip);
        data
    }

    /// Add the icon. On success the shell calls back with `WM_APP_TRAY`.
    pub(crate) fn add_icon(&mut self, hwnd: HWND, tooltip: &str) -> bool {
        let mut data = Self::with_tip(Self::base_data(hwnd), tooltip);
        data.uFlags = windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS(
            NIF_MESSAGE.0 | NIF_ICON.0 | NIF_TIP.0,
        );
        data.uCallbackMessage = WM_APP_TRAY;
        data.hIcon = self.hicon;
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
        if !ok {
            log::error!(
                "Shell_NotifyIconW(NIM_ADD) 失败，无法显示托盘图标（GetLastError={:?}）",
                unsafe { windows::Win32::Foundation::GetLastError() }
            );
        }
        self.added = ok;
        ok
    }

    /// Update the hover tooltip without touching the icon registration.
    pub(crate) fn update_tip(&mut self, hwnd: HWND, tooltip: &str) -> bool {
        if !self.added {
            return false;
        }
        let mut data = Self::with_tip(Self::base_data(hwnd), tooltip);
        data.uFlags = NIF_TIP;
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
    }

    /// Remove the icon from the notification area (NIM_DELETE). Safe to call
    /// repeatedly and when the icon was never added.
    pub(crate) fn remove_icon(&mut self, hwnd: HWND) {
        if self.added {
            let data = Self::base_data(hwnd);
            let ok = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) }.as_bool();
            if !ok {
                log::warn!(
                    "Shell_NotifyIconW(NIM_DELETE) 返回失败（托盘图标可能已被资源管理器移除）"
                );
            }
            self.added = false;
        }
    }

    pub(crate) fn is_added(&self) -> bool {
        self.added
    }

    /// Show a taskbar balloon notification through the existing tray icon.
    /// Returns false when the icon is not registered or the shell rejects it.
    pub(crate) fn notify(&self, hwnd: HWND, title: &str, text: &str, error: bool) -> bool {
        if !self.added {
            return false;
        }
        let mut data = Self::base_data(hwnd);
        data.uFlags = NIF_INFO;
        write_fixed(&mut data.szInfoTitle, title);
        write_fixed(&mut data.szInfo, text);
        data.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
    }

    /// Show the context menu at the cursor. `TrackPopupMenu` posts a
    /// `WM_COMMAND` to `hwnd` for the chosen item; the following `WM_NULL`
    /// post is the documented workaround for the foreground-window bug.
    pub(crate) fn show_menu(&self, hwnd: HWND) {
        let mut point = windows::Win32::Foundation::POINT::default();
        if unsafe { GetCursorPos(&mut point) }.is_err() {
            return;
        }
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                self.hmenu,
                TPM_RIGHTBUTTON,
                point.x,
                point.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.hmenu);
        }
    }
}

/// Copy `text` as UTF-16 into a fixed-size, NUL-terminated Win32 buffer.
pub(crate) fn write_fixed<const N: usize>(buffer: &mut [u16; N], text: &str) {
    buffer.fill(0);
    if N == 0 {
        return;
    }
    let mut index = 0;
    for unit in text.encode_utf16() {
        if index + 1 >= N {
            break;
        }
        buffer[index] = unit;
        index += 1;
    }
    buffer[index] = 0;
}
