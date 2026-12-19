//! Display topology, active display enumeration, capture-window listing and
//! the "flash monitor numbers" on-screen identification overlay.
//!
//! Every `unsafe` Win32 / DisplayConfig / DXGI call in this file is behind the
//! safe `pub fn` API below. Data crossing the boundary is plain
//! [`crate::model`] data; no handles are exposed except the opaque `isize`
//! `HMONITOR` values that callers explicitly ask for.

use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_MODE_INFO_TYPE_TARGET, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPONENT_VIDEO,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPOSITE_VIDEO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_D_JPN,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_OTHER, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDI,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDTVDONGLE, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SVIDEO,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_PATH_SOURCE_INFO, DISPLAYCONFIG_PATH_TARGET_INFO,
    DISPLAYCONFIG_ROTATION, DISPLAYCONFIG_ROTATION_IDENTITY, DISPLAYCONFIG_ROTATION_ROTATE90,
    DISPLAYCONFIG_ROTATION_ROTATE180, DISPLAYCONFIG_ROTATION_ROTATE270,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DISPLAYCONFIG_TARGET_MODE,
    DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS, QueryDisplayConfig,
    SDC_APPLY, SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE,
    SetDisplayConfig,
};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GetLastError,
    HINSTANCE, HWND, LPARAM, LRESULT, LUID, POINT, POINTL, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_ERROR_NOT_FOUND, IDXGIFactory6,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CDS_NORESET, CDS_TYPE, CDS_UPDATEREGISTRY, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    ChangeDisplaySettingsExW, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    DEVMODEW, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, DM_BITSPERPEL, DM_DISPLAYFREQUENCY,
    DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, DT_CENTER, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
    EndPaint, EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, FF_SWISS, FW_HEAVY,
    FW_SEMIBOLD, FillRect, FrameRect, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFOEXW, MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, EnumWindows, GWLP_USERDATA, GetClassNameW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, IsIconic, IsWindowVisible,
    LoadCursorW, MA_NOACTIVATE, MSG, PostQuitMessage, RegisterClassExW, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW, SetWindowPos, TranslateMessage,
    WINDOW_EX_STYLE, WM_DESTROY, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCCREATE, WM_NCHITTEST,
    WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR};

use crate::model::{CaptureWindowInfo, DeviceKind, DisplayInfo, MonitorKey};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Enumerate the active displays, one entry per GDI monitor.
///
/// The display identity is resolved through DisplayConfig: a GDI monitor is
/// joined to its active target path by the source GDI device name (falling
/// back to the source-mode desktop rectangle and finally a sole leftover
/// pairing when the names differ). Targets that cannot be mapped to a GDI
/// monitor are skipped, and GDI monitors that DisplayConfig did not describe
/// are still returned as best-effort entries (`DeviceKind::Unknown`).
///
/// Entries are sorted deterministically by desktop position, so the numbering
/// used by [`flash_monitor_numbers`] matches exactly.
pub fn enumerate_displays() -> Vec<DisplayInfo> {
    build_topology()
        .displays
        .into_iter()
        .map(|resolved| resolved.info)
        .collect()
}

/// Also expose physical targets that Windows currently clones or has disabled.
/// QDC_ALL_PATHS can return dozens of possible sources per connector. Never
/// treat one of those hypothetical sources as a usable HMONITOR.
pub fn connected_displays() -> Vec<DisplayInfo> {
    let mut displays = enumerate_displays();
    let Some((paths, _)) = query_paths_and_modes(QDC_ALL_PATHS) else {
        return displays;
    };
    let mut seen: HashSet<_> = displays
        .iter()
        .map(|d| (d.key.adapter_luid, d.key.target_id))
        .collect();
    for path in paths {
        let t = path.targetInfo;
        let luid = luid_to_u64(t.adapterId);
        if !t.targetAvailable.as_bool() || !seen.insert((luid, t.id)) {
            continue;
        }
        let Some(name) = target_name(&t) else {
            continue;
        };
        let friendly_name = from_wide(&name.monitorFriendlyDeviceName);
        let device_path = from_wide(&name.monitorDevicePath);
        let tech = name.outputTechnology;
        let (device_kind, is_vdd) = classify_display(tech, &friendly_name, &device_path);
        if is_vdd
            || !matches!(device_kind, DeviceKind::Internal | DeviceKind::External)
            || (device_path.is_empty() && friendly_name.is_empty())
        {
            continue;
        }
        displays.push(DisplayInfo {
            key: MonitorKey {
                gdi_device: format!("待扩展屏 {}", t.id),
                adapter_luid: luid,
                target_id: t.id,
            },
            friendly_name,
            device_kind,
            output_technology: output_technology_label(tech).into(),
            ..Default::default()
        });
    }
    displays
}

fn target_name(
    target: &DISPLAYCONFIG_PATH_TARGET_INFO,
) -> Option<DISPLAYCONFIG_TARGET_DEVICE_NAME> {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    name.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    name.header.adapterId = target.adapterId;
    name.header.id = target.id;
    (unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0).then_some(name)
}

fn cloned_paths(paths: &[DISPLAYCONFIG_PATH_INFO], modes: &[DISPLAYCONFIG_MODE_INFO]) -> bool {
    let mut sources = HashSet::new();
    let mut origins = HashSet::new();
    paths.iter().any(|path| {
        let s = &path.sourceInfo;
        !sources.insert((luid_to_u64(s.adapterId), s.id))
            || find_source_mode(modes, s)
                .is_some_and(|mode| !origins.insert((mode.position.x, mode.position.y)))
    })
}

/// The engine holds this only if it actually switched the Windows topology.
pub(crate) struct DesktopRestore {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
    applied: Option<Vec<DesktopEntry>>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct DesktopEntry(u64, u32, i32, i32, u32, u32, u32);

fn desktop_layout(displays: &[DisplayInfo]) -> Vec<DesktopEntry> {
    let mut layout: Vec<_> = displays
        .iter()
        .filter(|d| d.has_desktop() && !d.is_vdd)
        .map(|d| {
            DesktopEntry(
                d.key.adapter_luid,
                d.key.target_id,
                d.x,
                d.y,
                d.width,
                d.height,
                d.rotation_deg,
            )
        })
        .collect();
    layout.sort_unstable();
    layout
}

impl DesktopRestore {
    /// Check the active paths, not just EnumDisplayMonitors, which collapses clones.
    pub(crate) fn extend_if_needed(needs_desktop: bool) -> Result<Option<Self>, String> {
        let (paths, modes) = query_paths_and_modes(QDC_ONLY_ACTIVE_PATHS)
            .filter(|(p, m)| !p.is_empty() && !m.is_empty())
            .ok_or("无法读取 Windows 显示配置，已取消输出。")?;
        if !needs_desktop && !cloned_paths(&paths, &modes) {
            return Ok(None);
        }
        let validate = unsafe {
            SetDisplayConfig(
                Some(&paths),
                Some(&modes),
                SDC_VALIDATE | SDC_USE_SUPPLIED_DISPLAY_CONFIG,
            )
        };
        if validate != 0 {
            return Err(format!(
                "原显示配置无法通过恢复校验（错误 {validate}），未切换模式。"
            ));
        }
        let result = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
        if result != 0 {
            return Err(format!(
                "Windows 未能切换到扩展模式（错误 {result}）。请检查连接并重试。"
            ));
        }
        Ok(Some(Self {
            paths,
            modes,
            applied: None,
        }))
    }

    pub(crate) fn remember(&mut self, displays: &[DisplayInfo]) {
        self.applied = Some(desktop_layout(displays));
    }

    pub(crate) fn restore(self) -> Result<(), String> {
        if self
            .applied
            .is_some_and(|layout| layout != desktop_layout(&enumerate_displays()))
        {
            return Err("显示器连接或布局已另行更改，已保留当前布局。".into());
        }
        let result = unsafe {
            SetDisplayConfig(
                Some(&self.paths),
                Some(&self.modes),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG,
            )
        };
        if result != 0 {
            return Err(format!(
                "无法恢复原显示模式（错误 {result}），请用 Win + P 检查。"
            ));
        }
        Ok(())
    }
}

pub(crate) fn independent_desktops() -> bool {
    query_paths_and_modes(QDC_ONLY_ACTIVE_PATHS)
        .is_some_and(|(p, m)| !p.is_empty() && !cloned_paths(&p, &m))
}

/// Enumerate visible, titled, non-cloaked top-level application windows in
/// EnumWindows Z order (topmost first). Minimized windows are kept so the UI
/// can explain why capture is not possible. Windows of this process, known
/// shell/system classes and DisplayStretch's own windows are skipped.
pub fn list_capture_windows() -> Vec<CaptureWindowInfo> {
    let mut state = WindowEnumState {
        own_pid: unsafe { GetCurrentProcessId() },
        seen: HashSet::new(),
        out: Vec::new(),
    };
    let lparam = LPARAM((&mut state as *mut WindowEnumState) as isize);
    unsafe {
        if let Err(error) = EnumWindows(Some(enum_capture_window), lparam) {
            log::debug!("EnumWindows failed: {error}");
        }
    }
    state.out
}

/// `HMONITOR` of the primary monitor, or 0 when none can be obtained.
/// The handle must never be persisted; use [`MonitorKey`] for that.
pub fn primary_monitor_handle() -> isize {
    let handle = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if !handle.0.is_null() {
        return handle.0 as isize;
    }
    // Very unusual, but do not give up while the GDI monitor list still knows
    // a primary. `MonitorFromPoint` itself never fails for DEFAULTTOPRIMARY.
    enumerate_gdi_monitors()
        .iter()
        .find(|monitor| monitor.primary)
        .map(|monitor| monitor.hmonitor)
        .unwrap_or(0)
}

/// Resolve a persisted [`MonitorKey`] to the current `HMONITOR`.
///
/// The GDI device name, adapter LUID and target id must all match the freshly
/// resolved topology. A legacy key that carries only the GDI device name (zero
/// LUID and zero target id) resolves by that name alone. Returns `None` when
/// the display is no longer present or its identity changed.
pub fn monitor_handle_for_key(key: &MonitorKey) -> Option<isize> {
    let wanted = key.gdi_device.trim();
    if wanted.is_empty() {
        return None;
    }
    let topology = build_topology();
    if let Some(resolved) = topology.displays.iter().find(|resolved| {
        resolved.info.key.gdi_device.eq_ignore_ascii_case(wanted)
            && resolved.info.key.adapter_luid == key.adapter_luid
            && resolved.info.key.target_id == key.target_id
    }) {
        return Some(resolved.hmonitor);
    }
    if key.adapter_luid == 0 && key.target_id == 0 {
        return topology
            .displays
            .iter()
            .find(|resolved| resolved.info.key.gdi_device.eq_ignore_ascii_case(wanted))
            .map(|resolved| resolved.hmonitor);
    }
    None
}

/// "Flash monitor numbers": show a large high-contrast number on every active
/// monitor for `duration_ms` (clamped to 200 ms .. 60 s).
///
/// A background thread creates borderless, topmost, non-activating popup
/// windows; this function returns as soon as the thread has been spawned.
/// Numbers follow [`enumerate_displays`] order (1..=N). Calling it again
/// supersedes any overlay still showing: old windows are torn down, and all
/// windows close automatically at the deadline. The window class is registered
/// once and deliberately never unregistered so repeated calls are safe.
pub fn flash_monitor_numbers(duration_ms: u64) -> Result<(), String> {
    let duration_ms = duration_ms.clamp(200, 60_000);
    // The caller increments the generation synchronously, so the newest call
    // always wins even when two calls race.
    let generation = FLASH_GENERATION
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1);
    thread::Builder::new()
        .name("ds-monitor-flash".to_string())
        .spawn(move || {
            if let Err(error) = run_flash_overlay(duration_ms, generation) {
                log::warn!("monitor number overlay failed: {error}");
            }
        })
        .map(|_| ())
        .map_err(|error| format!("failed to spawn the monitor number overlay thread: {error}"))
}

/// Attach (extend) an installed VDD virtual display to the Windows desktop at
/// the requested resolution and refresh rate without requiring elevation,
/// provided the VDD driver already advertises that exact mode.
///
/// The monitor is placed to the right of all currently active non-VDD monitors
/// as an **independent extended display** (never duplicate/clone). Returns:
/// - `Ok(Some(gdi_device))` when a VDD display advertised the requested mode
///   and was attached / switched to it;
/// - `Ok(None)` when no VDD device is present or it does not advertise the
///   requested resolution/refresh (caller must update `vdd_settings.xml` first).
pub fn try_attach_vdd_display(
    width: u32,
    height: u32,
    refresh_hz: u32,
) -> Result<Option<String>, String> {
    let vdd_devices = enumerate_vdd_gdi_devices();
    if vdd_devices.is_empty() {
        return Ok(None);
    }
    // Prefer a device with a connected virtual monitor (e.g. MONITOR\MTT1337).
    let chosen = vdd_devices
        .iter()
        .find(|d| d.monitor_connected)
        .unwrap_or(&vdd_devices[0]);

    let Some(matched_refresh) = find_advertised_mode(&chosen.gdi_device, width, height, refresh_hz)
    else {
        return Ok(None);
    };

    // Place to the right of all currently active non-VDD monitors so we never
    // overlap or clone any existing display.
    let active = enumerate_displays();
    let pos_x = active
        .iter()
        .filter(|d| !d.is_vdd && !d.key.gdi_device.eq_ignore_ascii_case(&chosen.gdi_device))
        .map(|d| d.x.saturating_add(d.width as i32))
        .max()
        .unwrap_or(1920);

    let device_w = wide(&chosen.gdi_device);
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmFields: DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY,
        dmBitsPerPel: 32,
        dmPelsWidth: width,
        dmPelsHeight: height,
        dmDisplayFrequency: matched_refresh,
        ..Default::default()
    };
    dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: pos_x, y: 0 };

    let stage = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(device_w.as_ptr()),
            Some(&dm),
            None,
            CDS_UPDATEREGISTRY | CDS_NORESET,
            None,
        )
    };
    if stage != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "ChangeDisplaySettingsExW 预配置 {} ({width}×{height}@{matched_refresh}Hz) 失败（DISP_CHANGE={}）",
            chosen.gdi_device, stage.0
        ));
    }
    let commit = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    if commit != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "ChangeDisplaySettingsExW 应用扩展屏 {} 失败（DISP_CHANGE={}）",
            chosen.gdi_device, commit.0
        ));
    }
    log::info!(
        "VDD: 已通过用户态扩展显示附加虚拟屏 {} ({width}×{height}@{matched_refresh}Hz, pos=({pos_x}, 0))",
        chosen.gdi_device
    );
    Ok(Some(chosen.gdi_device.clone()))
}

/// Detach any currently attached, non-primary VDD virtual display from the
/// Windows desktop. The adapter remains visible in Windows display settings.
///
/// Physical monitors, primary monitors, and third-party virtual displays
/// (Parsec, GameViewer, Oculus, ...) are never touched.
pub fn detach_vdd_displays() -> Result<usize, String> {
    let vdd_devices: Vec<VddGdiDevice> = enumerate_vdd_gdi_devices()
        .into_iter()
        .filter(|d| d.attached && !d.primary)
        .collect();
    if vdd_devices.is_empty() {
        return Ok(0);
    }
    let mut staged = 0usize;
    for device in &vdd_devices {
        let device_w = wide(&device.gdi_device);
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            dmFields: DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT,
            dmPelsWidth: 0,
            dmPelsHeight: 0,
            ..Default::default()
        };
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: 0, y: 0 };
        let res = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(device_w.as_ptr()),
                Some(&dm),
                None,
                CDS_UPDATEREGISTRY | CDS_NORESET,
                None,
            )
        };
        if res == DISP_CHANGE_SUCCESSFUL {
            staged += 1;
        } else {
            log::warn!(
                "VDD: 预分离虚拟屏 {} 失败（DISP_CHANGE={}）",
                device.gdi_device,
                res.0
            );
        }
    }
    if staged == 0 {
        return Err("未能预分离任何活动 VDD 虚拟屏".to_string());
    }
    let commit = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    if commit != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "ChangeDisplaySettingsExW 提交分离 VDD 虚拟屏失败（DISP_CHANGE={}）",
            commit.0
        ));
    }
    log::info!("VDD: 已从桌面分离 {staged} 个虚拟屏，设备仍处于启用状态");
    Ok(staged)
}

#[derive(Clone, Debug)]
struct VddGdiDevice {
    gdi_device: String,
    attached: bool,
    primary: bool,
    monitor_connected: bool,
}

fn enumerate_vdd_gdi_devices() -> Vec<VddGdiDevice> {
    let mut out = Vec::new();
    for index in 0..128u32 {
        let mut adapter = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut adapter, 0) };
        if !ok.as_bool() {
            break;
        }
        let gdi_device = from_wide(&adapter.DeviceName);
        if gdi_device.is_empty() {
            continue;
        }
        let adapter_desc = from_wide(&adapter.DeviceString);
        let device_w = wide(&gdi_device);
        let mut monitor = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let monitor_connected =
            unsafe { EnumDisplayDevicesW(PCWSTR(device_w.as_ptr()), 0, &mut monitor, 0) }.as_bool();
        let monitor_id = if monitor_connected {
            from_wide(&monitor.DeviceID)
        } else {
            String::new()
        };
        // Topology classification also recognises USBMMIDD and IddSample.
        // Never apply desktop changes to those other virtual display drivers.
        let adapter_id = from_wide(&adapter.DeviceID).to_ascii_lowercase();
        if !adapter_id.starts_with(r"root\mttvdd")
            && !monitor_id
                .to_ascii_lowercase()
                .starts_with(r"monitor\mtt1337")
            && !adapter_desc.eq_ignore_ascii_case("Virtual Display Driver")
            && !adapter_desc.eq_ignore_ascii_case("MttVDD")
        {
            continue;
        }
        let attached = adapter.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 != 0;
        let primary = adapter.StateFlags.0 & DISPLAY_DEVICE_PRIMARY_DEVICE.0 != 0;
        out.push(VddGdiDevice {
            gdi_device,
            attached,
            primary,
            monitor_connected,
        });
    }
    out
}

fn find_advertised_mode(
    gdi_device: &str,
    want_w: u32,
    want_h: u32,
    want_refresh: u32,
) -> Option<u32> {
    let device_w = wide(gdi_device);
    let mut best_refresh: Option<u32> = None;
    let mut best_diff = u32::MAX;
    for index in 0..512u32 {
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(device_w.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(index),
                &mut dm,
            )
        };
        if !ok.as_bool() {
            break;
        }
        if dm.dmBitsPerPel != 32 || dm.dmPelsWidth != want_w || dm.dmPelsHeight != want_h {
            continue;
        }
        let diff = dm.dmDisplayFrequency.abs_diff(want_refresh);
        if diff <= 1 && diff < best_diff {
            best_diff = diff;
            best_refresh = Some(dm.dmDisplayFrequency);
            if diff == 0 {
                break;
            }
        }
    }
    best_refresh
}

// ---------------------------------------------------------------------------
// GDI monitors
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct GdiMonitor {
    hmonitor: isize,
    device: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    primary: bool,
}

fn enumerate_gdi_monitors() -> Vec<GdiMonitor> {
    let mut monitors: Vec<GdiMonitor> = Vec::new();
    let lparam = LPARAM((&mut monitors as *mut Vec<GdiMonitor>) as isize);
    unsafe {
        let ok = EnumDisplayMonitors(None, None, Some(monitor_enum_proc), lparam);
        if !ok.as_bool() {
            log::debug!(
                "EnumDisplayMonitors returned FALSE (Win32 error {})",
                GetLastError().0
            );
        }
    }
    monitors
}

unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // This runs inside the Win32 enumeration: no unwraps, no panics.
    let monitors = unsafe { &mut *(lparam.0 as *mut Vec<GdiMonitor>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe { GetMonitorInfoW(hmonitor, &mut info.monitorInfo) };
    if ok.as_bool() {
        let rect = info.monitorInfo.rcMonitor;
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        let device = from_wide(&info.szDevice);
        if !device.is_empty() && width > 0 && height > 0 {
            monitors.push(GdiMonitor {
                hmonitor: hmonitor.0 as isize,
                device,
                x: rect.left,
                y: rect.top,
                width,
                height,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY_FLAG != 0,
            });
        }
    }
    BOOL(1)
}

// ---------------------------------------------------------------------------
// DisplayConfig active paths
// ---------------------------------------------------------------------------

const SDR_WHITE_FALLBACK_NITS: f32 = 80.0;
/// `MONITORINFOF_PRIMARY` (wingdi.h); the windows crate does not export it.
const MONITORINFOF_PRIMARY_FLAG: u32 = 0x0000_0001;

/// Everything we learned about one active DisplayConfig target path.
#[derive(Clone, Debug)]
struct ActivePath {
    adapter_luid: u64,
    target_id: u32,
    friendly_name: String,
    device_path: String,
    source_gdi: String,
    output_technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
    rotation_deg: u32,
    refresh_hz: f64,
    hdr_supported: bool,
    hdr_enabled: bool,
    bits_per_color: u32,
    sdr_white_nits: f32,
    /// Desktop rectangle of the source mode, used as a join fallback.
    source_rect: Option<(i32, i32, u32, u32)>,
}

fn query_paths_and_modes(
    flags: QUERY_DISPLAY_CONFIG_FLAGS,
) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    // The topology can change between the size query and the data query, so
    // retry a few times on ERROR_INSUFFICIENT_BUFFER.
    for _attempt in 0..4 {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        let status =
            unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) };
        if status != ERROR_SUCCESS {
            log::warn!(
                "GetDisplayConfigBufferSizes failed (Win32 error {})",
                status.0
            );
            return None;
        }
        if path_count == 0 {
            return Some((Vec::new(), Vec::new()));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let mut actual_paths = path_count;
        let mut actual_modes = mode_count;
        let status = unsafe {
            QueryDisplayConfig(
                flags,
                &mut actual_paths,
                paths.as_mut_ptr(),
                &mut actual_modes,
                modes.as_mut_ptr(),
                None,
            )
        };
        if status == ERROR_SUCCESS {
            paths.truncate(actual_paths.min(paths.len() as u32) as usize);
            modes.truncate(actual_modes.min(modes.len() as u32) as usize);
            return Some((paths, modes));
        }
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        log::warn!(
            "QueryDisplayConfig failed (Win32 error {}); falling back to GDI display info",
            status.0
        );
        return None;
    }
    log::warn!(
        "QueryDisplayConfig kept reporting ERROR_INSUFFICIENT_BUFFER; using GDI-only display info"
    );
    None
}

fn query_active_paths() -> Vec<ActivePath> {
    let Some((paths, modes)) = query_paths_and_modes(QDC_ONLY_ACTIVE_PATHS) else {
        return Vec::new();
    };
    let mut active = Vec::with_capacity(paths.len());
    for path in &paths {
        let source = &path.sourceInfo;
        let target = &path.targetInfo;
        let adapter_luid = luid_to_u64(target.adapterId);

        // Refresh rate: prefer the active target mode's video signal, then the
        // path's own target refresh rate.
        let mut refresh_hz =
            rational_hz(target.refreshRate.Numerator, target.refreshRate.Denominator);
        if let Some(target_mode) = find_target_mode(&modes, target) {
            let vsync = target_mode.targetVideoSignalInfo.vSyncFreq;
            let signal_hz = rational_hz(vsync.Numerator, vsync.Denominator);
            if signal_hz > 0.0 {
                refresh_hz = signal_hz;
            }
        }

        // Friendly target name + device path (used for virtual-display hints).
        let (friendly_name, device_path) = if let Some(target_name) = target_name(target) {
            (
                from_wide(&target_name.monitorFriendlyDeviceName),
                from_wide(&target_name.monitorDevicePath),
            )
        } else {
            (String::new(), String::new())
        };

        // Source GDI device name (usually `\\.\DISPLAYn`).
        let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source_name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source_name.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source_name.header.adapterId = source.adapterId;
        source_name.header.id = source.id;
        let source_gdi = if unsafe { DisplayConfigGetDeviceInfo(&mut source_name.header) } == 0 {
            from_wide(&source_name.viewGdiDeviceName)
        } else {
            String::new()
        };

        // Advanced color (HDR) info. The anonymous union's `value` word is:
        // bit 0 advancedColorSupported, bit 1 advancedColorEnabled,
        // bit 2 wideColorEnforced, bit 3 advancedColorForceDisabled.
        let mut advanced_color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
        advanced_color.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
        advanced_color.header.size = size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
        advanced_color.header.adapterId = target.adapterId;
        advanced_color.header.id = target.id;
        let mut hdr_supported = false;
        let mut hdr_enabled = false;
        let mut bits_per_color = 8u32;
        if unsafe { DisplayConfigGetDeviceInfo(&mut advanced_color.header) } == 0 {
            let (supported, enabled) =
                advanced_color_flags(unsafe { advanced_color.Anonymous.value });
            hdr_supported = supported;
            hdr_enabled = enabled;
            if advanced_color.bitsPerColorChannel > 0 {
                bits_per_color = advanced_color.bitsPerColorChannel;
            }
        }

        // SDR white level in nits (the API reports nits * 1000).
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
        white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
        white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
        white.header.adapterId = target.adapterId;
        white.header.id = target.id;
        let sdr_white_nits = if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 {
            sdr_white_from_raw(white.SDRWhiteLevel)
        } else {
            SDR_WHITE_FALLBACK_NITS
        };

        let source_rect = find_source_mode(&modes, source).and_then(|mode| {
            let width = mode.width;
            let height = mode.height;
            (width > 0 && height > 0).then_some((mode.position.x, mode.position.y, width, height))
        });

        active.push(ActivePath {
            adapter_luid,
            target_id: target.id,
            friendly_name,
            device_path,
            source_gdi,
            output_technology: target.outputTechnology,
            rotation_deg: rotation_degrees(target.rotation),
            refresh_hz,
            hdr_supported,
            hdr_enabled,
            bits_per_color,
            sdr_white_nits,
            source_rect,
        });
    }
    active
}

fn find_target_mode(
    modes: &[DISPLAYCONFIG_MODE_INFO],
    target: &DISPLAYCONFIG_PATH_TARGET_INFO,
) -> Option<DISPLAYCONFIG_TARGET_MODE> {
    modes
        .iter()
        .find(|mode| {
            mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
                && mode.id == target.id
                && luid_to_u64(mode.adapterId) == luid_to_u64(target.adapterId)
        })
        .map(|mode| unsafe { mode.Anonymous.targetMode })
}

fn find_source_mode(
    modes: &[DISPLAYCONFIG_MODE_INFO],
    source: &DISPLAYCONFIG_PATH_SOURCE_INFO,
) -> Option<DISPLAYCONFIG_SOURCE_MODE> {
    modes
        .iter()
        .find(|mode| {
            mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                && mode.id == source.id
                && luid_to_u64(mode.adapterId) == luid_to_u64(source.adapterId)
        })
        .map(|mode| unsafe { mode.Anonymous.sourceMode })
}

// ---------------------------------------------------------------------------
// Join, assembly and classification
// ---------------------------------------------------------------------------

struct ResolvedDisplay {
    info: DisplayInfo,
    hmonitor: isize,
}

struct Topology {
    displays: Vec<ResolvedDisplay>,
}

fn build_topology() -> Topology {
    let monitors = enumerate_gdi_monitors();
    let adapters = enumerate_adapters();
    let paths = query_active_paths();

    let mut used = vec![false; monitors.len()];
    let mut displays: Vec<ResolvedDisplay> = Vec::with_capacity(monitors.len());
    for (path_index, path) in paths.iter().enumerate() {
        let remaining_paths = paths.len().saturating_sub(path_index);
        let Some(monitor_index) = pick_monitor(&monitors, &used, path, remaining_paths) else {
            log::debug!(
                "no GDI monitor matches DisplayConfig target {} (source '{}'); skipping it",
                path.target_id,
                path.source_gdi
            );
            continue;
        };
        used[monitor_index] = true;
        let monitor = &monitors[monitor_index];
        let adapter_name = adapters
            .iter()
            .find(|(luid, _)| *luid == path.adapter_luid)
            .map(|(_, name)| name.clone())
            .unwrap_or_default();
        if adapter_name.is_empty() {
            log::debug!(
                "no DXGI adapter description for LUID {}",
                format_luid(path.adapter_luid)
            );
        }
        let friendly_name = if path.friendly_name.is_empty() {
            monitor.device.clone()
        } else {
            path.friendly_name.clone()
        };
        let (device_kind, is_vdd) = classify_display(
            path.output_technology,
            &path.friendly_name,
            &path.device_path,
        );
        displays.push(ResolvedDisplay {
            hmonitor: monitor.hmonitor,
            info: DisplayInfo {
                key: MonitorKey {
                    gdi_device: monitor.device.clone(),
                    adapter_luid: path.adapter_luid,
                    target_id: path.target_id,
                },
                friendly_name,
                adapter_name,
                x: monitor.x,
                y: monitor.y,
                width: monitor.width,
                height: monitor.height,
                refresh_hz: path.refresh_hz,
                rotation_deg: path.rotation_deg,
                is_primary: monitor.primary,
                device_kind,
                is_vdd,
                output_technology: output_technology_label(path.output_technology).to_string(),
                hdr_supported: path.hdr_supported,
                hdr_enabled: path.hdr_enabled,
                bits_per_color: path.bits_per_color,
                sdr_white_nits: path.sdr_white_nits,
            },
        });
    }

    // Best effort: a GDI monitor that no active DisplayConfig path described
    // (for example because the query failed or returned partial data) is
    // still shown, with an honest `Unknown` classification.
    for (index, monitor) in monitors.iter().enumerate() {
        if !used[index] {
            displays.push(ResolvedDisplay {
                info: fallback_display_info(monitor),
                hmonitor: monitor.hmonitor,
            });
        }
    }

    displays.sort_by(|a, b| {
        a.info
            .x
            .cmp(&b.info.x)
            .then_with(|| a.info.y.cmp(&b.info.y))
            .then_with(|| a.info.key.gdi_device.cmp(&b.info.key.gdi_device))
            .then_with(|| a.info.key.target_id.cmp(&b.info.key.target_id))
    });
    Topology { displays }
}

/// Choose the GDI monitor for one active target path.
///
/// 1. Case-insensitive match on the source GDI device name reported by
///    DisplayConfig.
/// 2. Match on the source mode's desktop rectangle (position and size).
/// 3. If exactly one unused monitor and one path remain, they must belong
///    together even if the names differ.
///
/// A monitor already claimed by another target path is never reused.
fn pick_monitor(
    monitors: &[GdiMonitor],
    used: &[bool],
    path: &ActivePath,
    remaining_paths: usize,
) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }
    if !path.source_gdi.is_empty() {
        if let Some(index) = monitors.iter().enumerate().position(|(index, monitor)| {
            !used[index] && monitor.device.eq_ignore_ascii_case(&path.source_gdi)
        }) {
            return Some(index);
        }
    }
    if let Some((x, y, width, height)) = path.source_rect {
        if let Some(index) = monitors.iter().enumerate().position(|(index, monitor)| {
            !used[index]
                && monitor.x == x
                && monitor.y == y
                && monitor.width == width
                && monitor.height == height
        }) {
            return Some(index);
        }
    }
    let unused: Vec<usize> = monitors
        .iter()
        .enumerate()
        .filter_map(|(index, _)| (!used[index]).then_some(index))
        .collect();
    if unused.len() == 1 && remaining_paths == 1 {
        return Some(unused[0]);
    }
    None
}

/// Best-effort entry from GDI data only. `DeviceKind::Unknown` is deliberate:
/// without a target path we cannot honestly say internal / external / virtual.
fn fallback_display_info(monitor: &GdiMonitor) -> DisplayInfo {
    let mut refresh_hz = 0.0f64;
    let mut rotation_deg = 0u32;
    if let Some(mode) = gdi_current_mode(&monitor.device) {
        if mode.dmDisplayFrequency > 1 {
            refresh_hz = mode.dmDisplayFrequency as f64;
        }
        // DMDO_DEFAULT=0, DMDO_90=1, DMDO_180=2, DMDO_270=3.
        rotation_deg = match unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation.0 } {
            1 => 90,
            2 => 180,
            3 => 270,
            _ => 0,
        };
    }
    DisplayInfo {
        key: MonitorKey {
            gdi_device: monitor.device.clone(),
            adapter_luid: 0,
            target_id: 0,
        },
        friendly_name: monitor.device.clone(),
        adapter_name: String::new(),
        x: monitor.x,
        y: monitor.y,
        width: monitor.width,
        height: monitor.height,
        refresh_hz,
        rotation_deg,
        is_primary: monitor.primary,
        device_kind: DeviceKind::Unknown,
        is_vdd: false,
        output_technology: "Unknown".to_string(),
        hdr_supported: false,
        hdr_enabled: false,
        // DEVMODE's dmBitsPerPel is bits per pixel, not per channel; without
        // advanced color info we assume the conventional 8-bit SDR channel.
        bits_per_color: 8,
        sdr_white_nits: SDR_WHITE_FALLBACK_NITS,
    }
}

fn gdi_current_mode(device: &str) -> Option<DEVMODEW> {
    let name = wide(device);
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok =
        unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };
    ok.as_bool().then_some(mode)
}

/// Human-readable output technology. Unknown values fall back to "Unknown".
fn output_technology_label(technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> &'static str {
    match technology {
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL => "Internal",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15 => "VGA (HD15)",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SVIDEO => "S-Video",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPOSITE_VIDEO => "Composite video",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPONENT_VIDEO => "Component video",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI => "DVI",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI => "HDMI",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS => "LVDS (embedded)",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_D_JPN => "D-Jpn",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDI => "SDI",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL => "DisplayPort",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED => "DisplayPort (embedded)",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL => "UDI (external)",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED => "UDI (embedded)",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDTVDONGLE => "SDTV dongle",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST => "Miracast (wireless)",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED => "Indirect wired (virtual)",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL => "Indirect virtual",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL => "DisplayPort over USB",
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_OTHER => "Other",
        _ => "Unknown",
    }
}

// ---------------------------------------------------------------------------
// Pure helpers: numbers, identity, classification
// ---------------------------------------------------------------------------

fn luid_to_u64(luid: LUID) -> u64 {
    ((luid.HighPart as u32) as u64) << 32 | (luid.LowPart as u64)
}

fn format_luid(luid: u64) -> String {
    format!("{:08X}:{:08X}", (luid >> 32) as u32, luid as u32)
}

fn rational_hz(numerator: u32, denominator: u32) -> f64 {
    if numerator == 0 || denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

fn rotation_degrees(rotation: DISPLAYCONFIG_ROTATION) -> u32 {
    match rotation {
        DISPLAYCONFIG_ROTATION_IDENTITY => 0,
        DISPLAYCONFIG_ROTATION_ROTATE90 => 90,
        DISPLAYCONFIG_ROTATION_ROTATE180 => 180,
        DISPLAYCONFIG_ROTATION_ROTATE270 => 270,
        _ => 0,
    }
}

/// Decode the `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO` flags word.
/// Returns `(advancedColorSupported, advancedColorEnabled)`.
fn advanced_color_flags(value: u32) -> (bool, bool) {
    (value & 0x1 != 0, value & 0x2 != 0)
}

/// Convert `DISPLAYCONFIG_SDR_WHITE_LEVEL::SDRWhiteLevel` to nits.
///
/// Per Microsoft's documentation the raw value is "specified as a multiplier
/// of 80 nits, multiplied by 1000" (raw 1000 = 80 nits, raw 2000 = 160 nits),
/// so nits = raw / 1000 * 80. On this project's reference machine an SDR
/// desktop reports raw 1000, i.e. the usual 80-nit SDR white.
fn sdr_white_from_raw(raw: u32) -> f32 {
    if raw == 0 {
        SDR_WHITE_FALLBACK_NITS
    } else {
        raw as f32 / 1000.0 * 80.0
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decode a NUL-terminated UTF-16 buffer into a trimmed `String`.
fn from_wide(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end]).trim().to_string()
}

/// `true` when `token` occurs in the (already lower-case) ASCII haystack as a
/// whole alphanumeric token: `vdd` matches `vdd #1` / `foo-vdd` but not
/// `mttvdd` or `vdd123`.
fn contains_token(haystack_lower: &str, token: &str) -> bool {
    if token.is_empty() || !token.is_ascii() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let mut offset = 0usize;
    while let Some(found) = haystack_lower[offset..].find(token) {
        let start = offset + found;
        let end = start + token.len();
        let before_boundary = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let after_boundary = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_boundary && after_boundary {
            return true;
        }
        // `token` is ASCII, so `start + 1` is always a UTF-8 boundary.
        offset = start + 1;
    }
    false
}

/// VDD (Virtual Display Driver / MTT VDD / IddSampleDriver and friends).
/// Deliberately does not treat Parsec, Oculus, Meta or GameViewer as VDD: they
/// are virtual displays, but they are not the VDD that DisplayStretch drives.
fn looks_like_vdd(lower: &str) -> bool {
    const VDD_DRIVERS: &[&str] = &[
        "virtual display driver",
        "mttvdd",
        "mtt vdd",
        "mtt1337",
        "iddsampledriver",
        "usbmmidd",
        "virtual display driver (vdd)",
    ];
    if VDD_DRIVERS.iter().any(|driver| lower.contains(driver)) {
        return true;
    }
    if lower.contains("parsec") {
        return false;
    }
    // Device paths often use tokens such as `DISPLAY\VDD...`; a broad contains
    // is intentional here because VDD hardware ids embed the token in digits.
    lower.contains("vdd")
}

/// Virtual-display hints from the friendly name / device path.
fn looks_like_virtual_name(lower: &str) -> bool {
    const PHRASES: &[&str] = &[
        "vdd",
        "virtual display",
        "virtualdisplay",
        "virtual monitor",
        "virtual screen",
        "virtual desktop",
        "virtual video",
        "indirect display",
        "iddsampledriver",
        "usbmmidd",
        "spacedesk",
        "parsec",
        "gameviewer",
        "oculus",
        "meta quest",
        "metaxr",
        "vive",
        "valve index",
    ];
    if PHRASES.iter().any(|phrase| lower.contains(phrase)) {
        return true;
    }
    const PRODUCT_TOKENS: &[&str] = &["meta", "vive", "pico", "parsec", "oculus", "gameviewer"];
    PRODUCT_TOKENS
        .iter()
        .any(|token| contains_token(lower, token))
}

fn is_internal_technology(technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    matches!(
        technology,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
    )
}

/// Classify one active target path. Virtual wins over internal / external:
/// a virtual display is never reported as external physical hardware.
fn classify_display(
    technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
    friendly_name: &str,
    device_path: &str,
) -> (DeviceKind, bool) {
    let mut haystack = String::with_capacity(friendly_name.len() + device_path.len() + 1);
    haystack.push_str(friendly_name);
    haystack.push(' ');
    haystack.push_str(device_path);
    let lower = haystack.to_ascii_lowercase();
    let is_vdd = looks_like_vdd(&lower);
    let virtual_technology = matches!(
        technology,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
    );
    let kind = if virtual_technology || is_vdd || looks_like_virtual_name(&lower) {
        DeviceKind::Virtual
    } else if is_internal_technology(technology) {
        DeviceKind::Internal
    } else {
        DeviceKind::External
    };
    (kind, is_vdd)
}

// ---------------------------------------------------------------------------
// DXGI adapters
// ---------------------------------------------------------------------------

/// Enumerate DXGI adapters as `(LUID as u64, description)`.
fn enumerate_adapters() -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let factory: Result<IDXGIFactory6, _> =
        unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) };
    let factory = match factory {
        Ok(factory) => factory,
        Err(error) => {
            log::warn!("CreateDXGIFactory2 failed: {error}");
            return out;
        }
    };
    for index in 0..128u32 {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(error) => {
                if error.code() != DXGI_ERROR_NOT_FOUND {
                    log::debug!("EnumAdapters1 stopped at index {index}: {error}");
                }
                break;
            }
        };
        match unsafe { adapter.GetDesc1() } {
            Ok(description) => {
                let name = from_wide(&description.Description);
                let name = if name.is_empty() {
                    format!("Adapter {index}")
                } else {
                    name
                };
                out.push((luid_to_u64(description.AdapterLuid), name));
            }
            Err(error) => log::debug!("IDXGIAdapter1::GetDesc1 failed at index {index}: {error}"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Capture window enumeration
// ---------------------------------------------------------------------------

const MAX_CAPTURE_WINDOWS: usize = 200;

struct WindowEnumState {
    own_pid: u32,
    seen: HashSet<isize>,
    out: Vec<CaptureWindowInfo>,
}

/// Shell / system top-level window classes that must never be offered as a
/// capture source. App classes (ConsoleWindowClass, ApplicationFrameWindow,
/// Chrome_WidgetWin_1, ...) stay.
fn is_system_window_class(class_name: &str) -> bool {
    const IGNORED: &[&str] = &[
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "DV2ControlHost",
        "SysShadow",
        "Windows.UI.Core.CoreWindow",
        "ApplicationManager_DesktopShellWindow",
        "MultitaskingViewFrame",
        "TaskSwitcherWnd",
        "TaskListThumbnailWnd",
        "ForegroundStaging",
        "XamlExplorerHostIslandWindow",
        "Windows.UI.Composition.DesktopWindowContentBridge",
        "TopLevelWindowForOverflowXamlIsland",
        "Shell_InputSwitchTopLevelWindow",
        "EdgeUiInputTopWndClass",
        "tooltips_class32",
        "CicMarshalWndClass",
        "CicCmdWndClass",
        "MSCTFIME UI",
        "IME",
        "DummyDWMListenerWindow",
        "WakeupWindow",
        "NotifyIconOverflowWindow",
        "IconSweepWnd",
        "OleMainThreadWndClass",
        "Windows.Internal.Shell.TabProxyWindow",
    ];
    if IGNORED
        .iter()
        .any(|ignored| ignored.eq_ignore_ascii_case(class_name))
    {
        return true;
    }
    // DisplayStretch's own windows (main window, overlay, monitor-number popup).
    const OWN_CLASS_PREFIX: &[u8] = b"DisplayStretch";
    class_name
        .as_bytes()
        .get(..OWN_CLASS_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(OWN_CLASS_PREFIX))
}

unsafe extern "system" fn enum_capture_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // Runs inside EnumWindows: no unwraps and no panics across the FFI edge.
    let state = unsafe { &mut *(lparam.0 as *mut WindowEnumState) };
    if state.out.len() >= MAX_CAPTURE_WINDOWS {
        return BOOL(1);
    }
    let key = hwnd.0 as isize;
    if !state.seen.insert(key) {
        return BOOL(1);
    }
    let mut owner_pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) };
    if owner_pid == state.own_pid || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }

    // Cloaked windows (suspended UWP apps, other virtual desktops, hidden
    // shell surfaces) are not capturable. If DWM is unavailable, keep going.
    let mut cloaked = 0u32;
    let cloaked_result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
    };
    if cloaked_result.is_ok() && cloaked != 0 {
        return BOOL(1);
    }

    let mut class_buffer = [0u16; 256];
    let class_len = unsafe { GetClassNameW(hwnd, &mut class_buffer) };
    if class_len > 0 {
        let class_name = from_wide(&class_buffer[..class_len as usize]);
        if is_system_window_class(&class_name) {
            return BOOL(1);
        }
    }

    let text_len = unsafe { GetWindowTextLengthW(hwnd) };
    if text_len <= 0 {
        return BOOL(1);
    }
    let capacity = (text_len as usize).saturating_add(1).min(1025);
    let mut text_buffer = vec![0u16; capacity];
    let copied = unsafe { GetWindowTextW(hwnd, &mut text_buffer) };
    if copied <= 0 {
        return BOOL(1);
    }
    let used = (copied as usize).min(text_buffer.len());
    let title: String = String::from_utf16_lossy(&text_buffer[..used])
        .trim()
        .chars()
        .take(512)
        .collect();
    if title.is_empty() {
        return BOOL(1);
    }

    let minimized = unsafe { IsIconic(hwnd) }.as_bool();
    let (mut width, mut height) = client_area(hwnd);
    if width == 0 || height == 0 {
        let (window_width, window_height) = window_area(hwnd);
        width = window_width;
        height = window_height;
    }
    // Minimized windows often have no live client area; keep them so the UI
    // can say "this window is minimized" instead of silently losing it.
    if !minimized && (width == 0 || height == 0) {
        return BOOL(1);
    }

    state.out.push(CaptureWindowInfo {
        hwnd: key as i64,
        title,
        width,
        height,
        minimized,
    });
    BOOL(1)
}

fn client_area(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
        return (0, 0);
    }
    (
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    )
}

fn window_area(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return (0, 0);
    }
    (
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    )
}

// ---------------------------------------------------------------------------
// "Flash monitor numbers" overlay
// ---------------------------------------------------------------------------

const OVERLAY_CLASS: &str = "DisplayStretch.MonitorNumberFlash";
const MAGIC_SESSION: u32 = 0x4453_5346; // "DSSF"
const MAGIC_OVERLAY: u32 = 0x4453_4F31; // "DSO1"
const FLASH_TIMER_ID: usize = 1;
const FLASH_TIMER_TICK_MS: u32 = 100;

static FLASH_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Per-overlay-window data reachable from the window procedure through
/// `GWLP_USERDATA`. Owned by `run_flash_overlay`'s `Vec<Box<..>>` for the whole
/// lifetime of the thread, so the window procedure only ever reads it.
struct OverlayData {
    magic: u32,
    number: u32,
    width: u32,
    height: u32,
}

/// Controller-window data: generation + deadline. Owned by the thread's stack
/// frame; the controller window is destroyed before that frame unwinds.
struct FlashSession {
    magic: u32,
    generation: u64,
    deadline: Instant,
}

fn run_flash_overlay(duration_ms: u64, generation: u64) -> Result<(), String> {
    let displays = enumerate_displays();
    if displays.is_empty() {
        return Err("no active displays to annotate".to_string());
    }
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(PCWSTR::null())
            .map_err(|error| format!("GetModuleHandleW failed: {error}"))?
            .into();
        let class_name = wide(OVERLAY_CLASS);
        let window_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(overlay_wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // Register on every call. A later call on another thread gets
        // ERROR_CLASS_ALREADY_EXISTS, which is fine: the class (same WndProc,
        // same module) is intentionally never unregistered so it can be reused.
        if RegisterClassExW(&window_class) == 0 {
            let error = GetLastError();
            if error != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW failed (Win32 error {})", error.0));
            }
        }

        // Hidden, never-shown owner window. It receives the timer, anchors the
        // owned popup overlays (destroying it destroys all of them) and is the
        // one window whose GWLP_USERDATA holds the session.
        let controller = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|error| format!("CreateWindowExW(controller) failed: {error}"))?;

        let session = Box::new(FlashSession {
            magic: MAGIC_SESSION,
            generation,
            deadline: Instant::now() + Duration::from_millis(duration_ms),
        });
        let session_ptr = &*session as *const FlashSession as isize;
        SetWindowLongPtrW(controller, GWLP_USERDATA, session_ptr);

        if SetTimer(Some(controller), FLASH_TIMER_ID, FLASH_TIMER_TICK_MS, None) == 0 {
            let error = GetLastError();
            let _ = DestroyWindow(controller);
            return Err(format!("SetTimer failed (Win32 error {})", error.0));
        }

        let mut overlay_data: Vec<Box<OverlayData>> = Vec::with_capacity(displays.len());
        let mut overlay_count = 0usize;
        for (index, display) in displays.iter().enumerate() {
            if display.width == 0 || display.height == 0 {
                continue;
            }
            let data = Box::new(OverlayData {
                magic: MAGIC_OVERLAY,
                number: index as u32 + 1,
                width: display.width,
                height: display.height,
            });
            let data_ptr = &*data as *const OverlayData;
            overlay_data.push(data);

            let (x, y, width, height) = (
                display.x,
                display.y,
                display.width as i32,
                display.height as i32,
            );
            let overlay = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                width,
                height,
                Some(controller),
                None,
                Some(hinstance),
                Some(data_ptr as *const c_void),
            ) {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    log::debug!("could not create overlay window for display {index}: {error}");
                    continue;
                }
            };
            overlay_count += 1;
            // Ex style already requests topmost; this also makes sure a topmost
            // window of another app (taskbar, etc.) cannot sit on top of it.
            if let Err(error) = SetWindowPos(
                overlay,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            ) {
                log::debug!("SetWindowPos for overlay {index}: {error}");
            }
        }
        if overlay_count == 0 {
            let _ = DestroyWindow(controller);
            return Err("could not create any overlay window".to_string());
        }

        // Pump messages until WM_DESTROY of the controller posts WM_QUIT.
        let mut message = MSG::default();
        loop {
            let result = GetMessageW(&mut message, None, 0, 0);
            if result.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            let _ = DispatchMessageW(&message);
        }
        let _ = DestroyWindow(controller);
        drop(overlay_data);
        drop(session);
        Ok(())
    }
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            // Stash the CREATESTRUCT's lpCreateParams (our OverlayData, or null
            // for the controller) before any WM_PAINT can be delivered.
            let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize) };
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_PAINT => {
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut paint);
                if !hdc.0.is_null() {
                    paint_overlay_window(hwnd, hdc);
                    let _ = EndPaint(hwnd, &paint);
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // Let mouse input fall through to whatever is beneath the overlay and
        // never activate it.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => {
            let data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const FlashSession;
            let mut expired = false;
            if !data.is_null() {
                let session = unsafe { &*data };
                if session.magic == MAGIC_SESSION {
                    expired = FLASH_GENERATION.load(Ordering::SeqCst) != session.generation
                        || Instant::now() >= session.deadline;
                }
            }
            if expired {
                // Destroys the owned overlays too. WM_DESTROY below posts WM_QUIT.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const FlashSession;
            if !data.is_null() && unsafe { (*data).magic } == MAGIC_SESSION {
                // Only the controller's WM_DESTROY ends the thread's loop.
                unsafe { PostQuitMessage(0) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// `COLORREF` is `0x00BBGGRR`.
const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF(red as u32 | (green as u32) << 8 | (blue as u32) << 16)
}

unsafe fn paint_overlay_window(hwnd: HWND, hdc: HDC) {
    let data_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const OverlayData;
    if data_ptr.is_null() {
        return;
    }
    let data = unsafe { &*data_ptr };
    if data.magic != MAGIC_OVERLAY {
        return;
    }
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return;
    }
    unsafe {
        // Full client-area background plus a double amber frame: unmistakable
        // against any desktop wallpaper or app.
        let background = CreateSolidBrush(rgb(10, 13, 20));
        FillRect(hdc, &rect, background);
        let _ = DeleteObject(background.into());
        let accent = CreateSolidBrush(rgb(255, 196, 0));
        FrameRect(hdc, &rect, accent);
        let inner = RECT {
            left: rect.left + 2,
            top: rect.top + 2,
            right: rect.right - 2,
            bottom: rect.bottom - 2,
        };
        FrameRect(hdc, &inner, accent);
        let _ = DeleteObject(accent.into());

        SetBkMode(hdc, TRANSPARENT);

        // Big number: centred in the upper ~2/3 of the monitor.
        let number_height = ((height as f32) * 0.48).round() as i32;
        let number_height = number_height.clamp(24, 1400);
        let mut number_rect = RECT {
            left: rect.left,
            top: rect.top + height * 6 / 100,
            right: rect.right,
            bottom: rect.top + height * 70 / 100,
        };
        draw_centered_text(
            hdc,
            &data.number.to_string(),
            &mut number_rect,
            -number_height,
            FW_HEAVY.0 as i32,
            rgb(255, 212, 0),
        );

        // Resolution underneath, e.g. "1920 × 1080".
        let info_height = ((height as f32) * 0.085).round() as i32;
        let info_height = info_height.clamp(14, 160);
        let mut info_rect = RECT {
            left: rect.left,
            top: rect.top + height * 73 / 100,
            right: rect.right,
            bottom: rect.top + height * 93 / 100,
        };
        draw_centered_text(
            hdc,
            &format!("{} × {}", data.width, data.height),
            &mut info_rect,
            -info_height,
            FW_SEMIBOLD.0 as i32,
            rgb(236, 241, 248),
        );
    }
}

/// Draw one line of text centred (horizontally and vertically) in `rect` with
/// a freshly created Segoe UI font. `height` is passed negative to CreateFontW
/// (character height in pixels rather than logical units).
unsafe fn draw_centered_text(
    hdc: HDC,
    text: &str,
    rect: &mut RECT,
    height: i32,
    weight: i32,
    color: COLORREF,
) {
    let face = wide("Segoe UI");
    let font = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 as u32) | (FF_SWISS.0 as u32),
            PCWSTR(face.as_ptr()),
        )
    };
    let old_font = if font.0.is_null() {
        None
    } else {
        Some(unsafe { SelectObject(hdc, font.into()) })
    };
    unsafe {
        SetTextColor(hdc, color);
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let format = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP | DT_NOPREFIX;
    let _ = unsafe { DrawTextW(hdc, &mut units, rect, format) };
    if let Some(old_font) = old_font {
        unsafe {
            SelectObject(hdc, old_font);
        }
    }
    if !font.0.is_null() {
        unsafe {
            let _ = DeleteObject(font.into());
        }
    }
}

// ---------------------------------------------------------------------------
// Tests (pure helpers only; no Win32 calls)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn path(source_gdi: &str, source_rect: Option<(i32, i32, u32, u32)>) -> ActivePath {
        ActivePath {
            adapter_luid: 0x0000_0001_0000_0002,
            target_id: 7,
            friendly_name: "Test Panel".to_string(),
            device_path: String::new(),
            source_gdi: source_gdi.to_string(),
            output_technology: DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI,
            rotation_deg: 0,
            refresh_hz: 60.0,
            hdr_supported: false,
            hdr_enabled: false,
            bits_per_color: 8,
            sdr_white_nits: 80.0,
            source_rect,
        }
    }

    fn monitor(device: &str, x: i32, y: i32, width: u32, height: u32, primary: bool) -> GdiMonitor {
        GdiMonitor {
            hmonitor: 0x1000,
            device: device.to_string(),
            x,
            y,
            width,
            height,
            primary,
        }
    }

    #[test]
    #[ignore = "read-only Windows display topology and restore validation (no SDC_APPLY)"]
    fn windows_accepts_saved_desktop_for_restore() {
        let (paths, modes) = query_paths_and_modes(QDC_ONLY_ACTIVE_PATHS).expect("active paths");
        assert!(!paths.is_empty());
        let status = unsafe {
            SetDisplayConfig(
                Some(&paths),
                Some(&modes),
                SDC_VALIDATE | SDC_USE_SUPPLIED_DISPLAY_CONFIG,
            )
        };
        assert_eq!(status, 0);
        println!(
            "Validated {} active paths and {} modes",
            paths.len(),
            modes.len()
        );
    }

    #[test]
    fn cloned_paths_match_source_identity_or_coincident_desktop_origins() {
        let mut paths = [DISPLAYCONFIG_PATH_INFO::default(); 2];
        paths[1].targetInfo.id = 30;
        assert!(cloned_paths(&paths, &[]));
        paths[1].sourceInfo.id = 1;
        assert!(!cloned_paths(&paths, &[]));
        let mut modes = [DISPLAYCONFIG_MODE_INFO::default(); 2];
        for (id, mode) in modes.iter_mut().enumerate() {
            mode.infoType = DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE;
            mode.id = id as u32;
            mode.Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE::default();
        }
        assert!(cloned_paths(&paths, &modes));
        modes[1].Anonymous.sourceMode.position.x = -1920;
        assert!(!cloned_paths(&paths, &modes));
        paths[1].sourceInfo.id = 0;
        paths[1].sourceInfo.adapterId.LowPart = 2;
        assert!(!cloned_paths(&paths, &[]));
    }

    #[test]
    fn desktop_signature_ignores_vdd_but_detects_manual_rearrangement() {
        let screen = DisplayInfo {
            width: 1920,
            height: 1080,
            ..Default::default()
        };
        let mut devices = vec![
            screen.clone(),
            DisplayInfo {
                is_vdd: true,
                ..screen.clone()
            },
        ];
        let before = desktop_layout(&[screen]);
        assert!(before == desktop_layout(&devices));
        devices[0].x = -100;
        assert!(before != desktop_layout(&devices));
    }

    #[test]
    fn hdmi_panel_is_external_physical_not_vdd() {
        let (kind, is_vdd) =
            classify_display(DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI, "DELL U2720Q", "");
        assert_eq!(kind, DeviceKind::External);
        assert!(!is_vdd);
        assert_eq!(
            output_technology_label(DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI),
            "HDMI"
        );
    }

    #[test]
    fn displayport_and_usb_tunnel_are_external() {
        for technology in [
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI,
        ] {
            let (kind, is_vdd) =
                classify_display(technology, "Generic PnP Monitor", "\\\\?\\DISPLAY#DEL1234");
            assert_eq!(kind, DeviceKind::External, "{technology:?}");
            assert!(!is_vdd);
        }
        assert_eq!(
            output_technology_label(DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL),
            "DisplayPort"
        );
    }

    #[test]
    fn embedded_and_internal_technologies_are_internal() {
        for technology in [
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
        ] {
            let (kind, is_vdd) = classify_display(technology, "BOE NV140FHM", "");
            assert_eq!(kind, DeviceKind::Internal, "{technology:?}");
            assert!(!is_vdd);
        }
    }

    #[test]
    fn indirect_technologies_are_virtual_and_not_vdd_by_technology_alone() {
        for technology in [
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL,
        ] {
            let (kind, is_vdd) = classify_display(technology, "Generic PnP Monitor", "");
            assert_eq!(kind, DeviceKind::Virtual);
            assert!(!is_vdd);
        }
    }

    #[test]
    fn virtual_display_driver_names_are_vdd() {
        for name in [
            "Virtual Display Driver",
            "Virtual Display Driver (VDD)",
            "MttVDD",
            "MTT VDD Device",
            "IddSampleDriver Device",
            "USBMMIDD Virtual Display",
            "VDD",
        ] {
            let (kind, is_vdd) = classify_display(DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI, name, "");
            assert_eq!(kind, DeviceKind::Virtual, "{name}");
            assert!(is_vdd, "{name}");
        }
        // VDD in the device path only.
        assert!(looks_like_vdd("generic monitor display\\vdd0001"));
    }

    #[test]
    fn streaming_and_vr_virtual_displays_are_virtual_but_not_vdd() {
        for (name, path) in [
            ("Parsec Virtual Display Adapter", "\\\\?\\DISPLAY#PSCC0001"),
            ("Oculus Virtual Monitor", "\\\\?\\DISPLAY#OCULUS"),
            ("Meta Quest 3", "\\\\?\\DISPLAY#METAQUEST"),
            ("GameViewer Virtual Display", "\\\\?\\DISPLAY#GAMEVIEWER"),
            ("VIVE Virtual Display", "\\\\?\\DISPLAY#VIVE"),
            ("spacedesk Display", "\\\\?\\DISPLAY#SPACEDESK"),
        ] {
            let (kind, is_vdd) = classify_display(DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI, name, path);
            assert_eq!(kind, DeviceKind::Virtual, "{name}");
            assert!(!is_vdd, "{name}");
        }
        // Parsec's virtual path must not be mistaken for VDD even if a path
        // happens to carry vdd-ish letters.
        assert!(!looks_like_vdd(
            "parsec virtual display adapter display\\vdd"
        ));
    }

    #[test]
    fn vdd_wins_over_internal_technology_and_virtual_is_never_external() {
        let (kind, is_vdd) = classify_display(
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
            "Virtual Display Driver",
            "",
        );
        assert_eq!(kind, DeviceKind::Virtual);
        assert!(is_vdd);
    }

    #[test]
    fn token_matching_respects_alphanumeric_boundaries() {
        assert!(contains_token("vdd #1", "vdd"));
        assert!(contains_token("foo-vdd", "vdd"));
        assert!(contains_token("meta quest 3", "meta"));
        assert!(!contains_token("mttvdd", "vdd"));
        assert!(!contains_token("metadata", "meta"));
        assert!(!contains_token("", "vdd"));
        assert!(!contains_token("anything", ""));
    }

    #[test]
    fn rotations_map_to_degrees() {
        assert_eq!(rotation_degrees(DISPLAYCONFIG_ROTATION_IDENTITY), 0);
        assert_eq!(rotation_degrees(DISPLAYCONFIG_ROTATION_ROTATE90), 90);
        assert_eq!(rotation_degrees(DISPLAYCONFIG_ROTATION_ROTATE180), 180);
        assert_eq!(rotation_degrees(DISPLAYCONFIG_ROTATION_ROTATE270), 270);
        assert_eq!(rotation_degrees(DISPLAYCONFIG_ROTATION(99)), 0);
    }

    #[test]
    fn rational_refresh_handles_ntsc_rates_and_zero_denominators() {
        assert!((rational_hz(60_000, 1001) - 59.940_059_940).abs() < 1e-6);
        assert_eq!(rational_hz(60, 1), 60.0);
        assert_eq!(rational_hz(60, 0), 0.0);
        assert_eq!(rational_hz(0, 1), 0.0);
    }

    #[test]
    fn advanced_color_bits_and_sdr_white() {
        assert_eq!(advanced_color_flags(0), (false, false));
        assert_eq!(advanced_color_flags(0b011), (true, true));
        assert_eq!(advanced_color_flags(0b001), (true, false));
        assert_eq!(advanced_color_flags(0b100), (false, false));
        // Raw value is a multiplier of 80 nits, multiplied by 1000.
        assert_eq!(sdr_white_from_raw(1_000), 80.0);
        assert_eq!(sdr_white_from_raw(2_000), 160.0);
        assert_eq!(sdr_white_from_raw(0), 80.0);
        assert!((sdr_white_from_raw(1_500) - 120.0).abs() < 1e-6);
    }

    #[test]
    fn luid_is_high_word_then_low_word() {
        let luid = LUID {
            LowPart: 0x89AB_CDEF,
            HighPart: 0x0123_4567,
        };
        assert_eq!(luid_to_u64(luid), 0x0123_4567_89AB_CDEF);
        assert_eq!(format_luid(0x0123_4567_89AB_CDEF), "01234567:89ABCDEF");
    }

    #[test]
    fn joins_by_gdi_name_case_insensitively() {
        let monitors = vec![
            monitor("\\\\.\\DISPLAY1", 0, 0, 1920, 1080, true),
            monitor("\\\\.\\DISPLAY2", 1920, 0, 2560, 1440, false),
        ];
        let used = [false, false];
        let active = path("\\\\.\\display2", None);
        assert_eq!(pick_monitor(&monitors, &used, &active, 2), Some(1));
    }

    #[test]
    fn joins_by_geometry_when_names_differ() {
        let monitors = vec![
            monitor("\\\\.\\DISPLAY1", 0, 0, 1920, 1080, true),
            monitor("\\\\.\\DISPLAY2", 1920, 0, 2560, 1440, false),
        ];
        let used = [false, false];
        let active = path("\\\\.\\DISPLAY9", Some((1920, 0, 2560, 1440)));
        assert_eq!(pick_monitor(&monitors, &used, &active, 2), Some(1));
    }

    #[test]
    fn joins_the_sole_leftover_pair_when_names_and_geometry_disagree() {
        let monitors = vec![
            monitor("\\\\.\\DISPLAY1", 0, 0, 1920, 1080, true),
            monitor("\\\\.\\DISPLAY2", 1920, 0, 1920, 1080, false),
        ];
        let active = path("", Some((0, 0, 1280, 720)));
        // First path grabs nothing by name/geometry, but there are two paths
        // left: no guess is made.
        assert_eq!(pick_monitor(&monitors, &[false, false], &active, 2), None);
        // After the other path claimed DISPLAY1, exactly one monitor + one path
        // remain, so DISPLAY2 is joined even though names/geometry disagree.
        assert_eq!(pick_monitor(&monitors, &[true, false], &active, 1), Some(1));
    }

    #[test]
    fn never_reuses_an_already_claimed_monitor() {
        let monitors = vec![monitor("\\\\.\\DISPLAY1", 0, 0, 1920, 1080, true)];
        let active = path("\\\\.\\DISPLAY1", Some((0, 0, 1920, 1080)));
        assert_eq!(pick_monitor(&monitors, &[true], &active, 2), None);
        // Even with one path and one monitor left, a used monitor is not reused.
        assert_eq!(pick_monitor(&monitors, &[true], &active, 1), None);
    }

    #[test]
    fn system_window_classes_are_filtered_but_app_classes_survive() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Windows.UI.Core.CoreWindow",
            "tooltips_class32",
            "DisplayStretch.MonitorNumberFlash",
            "displaystretch_main",
        ] {
            assert!(is_system_window_class(class), "{class}");
        }
        for class in [
            "ConsoleWindowClass",
            "ApplicationFrameWindow",
            "Chrome_WidgetWin_1",
            "Notepad",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        ] {
            assert!(!is_system_window_class(class), "{class}");
        }
    }
}
