//! Tray icon and on-demand egui control panel.
//!
//! The UI runs on the process main thread. A hidden Win32 window owns the
//! notification-area icon and a second, *on demand* Win32 window hosts an
//! egui 0.35 UI rendered by a private SDR D3D11 device / flip-discard swap
//! chain. No egui-winit: window messages are translated to `egui::RawInput` by
//! hand. Closing the panel destroys its window and drops the whole egui + D3D11
//! stack; the tray hidden window keeps the message loop alive until “退出”.

mod live;
pub(crate) mod logic;
mod panel;
mod preview;
mod theme;
mod tray;
mod view;

use std::mem::size_of;
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use windows::Win32::Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::WM_CONTEXTMENU;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, IDC_ARROW, KillTimer, LoadCursorW, MB_ICONERROR, MB_ICONWARNING, MB_OK,
    MESSAGEBOX_STYLE, MessageBoxW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSEXW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use crate::calibration::Calibration;
use crate::hotkey::{HotkeyController, HotkeyStatus, parse_hotkey};
use crate::model::{
    AppSettings, DisplayInfo, EngineCommand, EnginePhase, EngineSnapshot, HotkeySettings, LogLevel,
    OutputMode, Profile, SharedControl,
};
use crate::profile_store::{
    ProfileStore, StorePaths, export_profiles, import_profiles, normalize_profile_name,
    save_profiles, save_settings,
};

#[allow(unused_imports)]
pub(crate) use logic as ui_logic;

/// Everything the UI needs from the rest of the application. Constructed and
/// passed by `main`; the exact field list is part of the agreed public API.
pub struct UiContext {
    pub shared: SharedControl,
    pub command_tx: Sender<EngineCommand>,
    pub store: ProfileStore,
    pub paths: StorePaths,
    pub startup_warnings: Vec<String>,
    pub open_panel_on_start: bool,
}

/// Returned once the user exits the app (tray 退出 or the in-panel exit button).
/// `main` remains responsible for shutting down and joining the engine.
pub struct UiExit {
    pub store: ProfileStore,
    pub exit_code: i32,
}

const TRAY_CLASS_NAME: PCWSTR = w!("DisplayStretchTrayWindow");
const TRAY_TITLE: PCWSTR = w!("DisplayStretch 托盘");
const TIMER_TRAY: usize = 2;
const TRAY_TIMER_MS: u32 = 750;
/// How long a settings change must stay quiet before it is written to disk.
const SETTINGS_DEBOUNCE: Duration = Duration::from_millis(650);
const TASKBAR_CREATED_MESSAGE: &str = "TaskbarCreated";

pub(crate) fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// NUL-terminated UTF-16 for a dynamically built Win32 string.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn show_message_box(text: &str, title: &str, error: bool) {
    let text_w = wide(text);
    let title_w = wide(title);
    let style = MESSAGEBOX_STYLE(
        MB_OK.0
            | if error {
                MB_ICONERROR.0
            } else {
                MB_ICONWARNING.0
            },
    );
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
        );
    }
}

// ---------------------------------------------------------------------------
// Ephemeral UI model (never persisted)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Info,
    Success,
    Error,
}

pub(crate) struct Toast {
    pub(crate) kind: ToastKind,
    pub(crate) text: String,
    pub(crate) expires_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfirmAction {
    Start(OutputMode),
    Calibration,
    Exit,
}

#[derive(Clone)]
pub(crate) struct PendingConfirm {
    pub(crate) action: ConfirmAction,
    target: Option<crate::model::MonitorKey>,
    pub(crate) heading: String,
    pub(crate) body: String,
    pub(crate) confirm_label: String,
}

#[derive(Clone)]
pub(crate) struct Feedback {
    pub(crate) error: bool,
    pub(crate) text: String,
}

pub(crate) struct UiModel {
    page: view::Page,
    was_calibrating: bool,
    pub(crate) confirm: Option<PendingConfirm>,
    pub(crate) toast: Option<Toast>,
    pub(crate) show_perf_overlay: bool,
    pub(crate) warnings_dismissed: bool,
    pub(crate) font_warning_dismissed: bool,
    pub(crate) profile_name: String,
    pub(crate) delete_confirm: Option<String>,
    pub(crate) profile_path: String,
    pub(crate) profile_feedback: Option<Feedback>,
    pub(crate) cal_param: logic::CalParam,
    pub(crate) quad_error: Option<String>,
    pub(crate) b_width_draft: u32,
    pub(crate) b_height_draft: u32,
    pub(crate) b_baseline: (u32, u32),
    pub(crate) hotkey_draft: HotkeySettings,
    pub(crate) hotkey_baseline: HotkeySettings,
    pub(crate) pending_hotkeys: Option<HotkeySettings>,
    pub(crate) hotkey_errors: Vec<String>,
    pub(crate) font_warning: Option<String>,
}

impl UiModel {
    fn new(settings: &AppSettings) -> Self {
        Self {
            confirm: None,
            toast: None,
            show_perf_overlay: false,
            page: view::Page::default(),
            was_calibrating: false,
            warnings_dismissed: false,
            font_warning_dismissed: false,
            profile_name: settings.selected_profile.clone().unwrap_or_default(),
            delete_confirm: None,
            profile_path: default_profile_path(),
            profile_feedback: None,
            cal_param: logic::CalParam::Left,
            quad_error: None,
            b_width_draft: settings.virtual_display.b_width,
            b_height_draft: settings.virtual_display.b_height,
            b_baseline: (
                settings.virtual_display.b_width,
                settings.virtual_display.b_height,
            ),
            hotkey_draft: settings.hotkeys.clone(),
            hotkey_baseline: settings.hotkeys.clone(),
            pending_hotkeys: None,
            hotkey_errors: Vec::new(),
            font_warning: None,
        }
    }
}

fn default_profile_path() -> String {
    let home = std::env::var_os("USERPROFILE")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from);
    match home {
        Some(home) => home
            .join("Documents")
            .join("DisplayStretch-profiles.json")
            .display()
            .to_string(),
        None => "DisplayStretch-profiles.json".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Main-thread UI state
// ---------------------------------------------------------------------------

pub(crate) struct UiState {
    shared: SharedControl,
    command_tx: Sender<EngineCommand>,
    store: ProfileStore,
    paths: StorePaths,
    /// Raw pointer to the caller-owned controller. It outlives `run_ui`
    /// because the caller borrows it for the whole call.
    hotkeys: *const HotkeyController,
    tray_hwnd: HWND,
    tray: Option<tray::Tray>,
    panel: Option<panel::PanelState>,
    /// Kept separately from `panel` so it is known even while `panel` is
    /// temporarily taken out for rendering.
    panel_hwnd: Option<HWND>,
    checked_output: Option<crate::model::MonitorKey>,
    topology_dirty: bool,
    needs_panel_recreate: Option<String>,
    panel_failure_count: u32,
    last_panel_failure: Option<Instant>,
    close_panel_requested: bool,
    exit_requested: bool,
    exit_code: i32,
    startup_warnings: Vec<String>,
    taskbar_created_msg: u32,
    last_saved_settings: AppSettings,
    dirty_since: Option<Instant>,
    profiles_dirty: bool,
    tray_tip_phase: Option<EnginePhase>,
    pub(crate) ui: UiModel,
}

impl UiState {
    fn new(context: UiContext, hotkeys: &HotkeyController) -> Self {
        let UiContext {
            shared,
            command_tx,
            store,
            paths,
            startup_warnings,
            open_panel_on_start: _,
        } = context;
        let initial = lock_or_recover(&shared.settings).clone();
        Self {
            shared,
            command_tx,
            store,
            paths,
            hotkeys: hotkeys as *const HotkeyController,
            tray_hwnd: HWND::default(),
            tray: None,
            panel: None,
            panel_hwnd: None,
            checked_output: None,
            topology_dirty: false,
            needs_panel_recreate: None,
            panel_failure_count: 0,
            last_panel_failure: None,
            close_panel_requested: false,
            exit_requested: false,
            exit_code: 0,
            startup_warnings,
            taskbar_created_msg: 0,
            last_saved_settings: initial.clone(),
            dirty_since: None,
            profiles_dirty: false,
            tray_tip_phase: None,
            ui: UiModel::new(&initial),
        }
    }

    pub(crate) fn hotkeys(&self) -> &HotkeyController {
        // SAFETY: `hotkeys` points at the `&HotkeyController` borrowed by
        // `run_ui` for the whole lifetime of this value. `run_ui` never moves
        // this state across threads and no message handler outlives it.
        unsafe { &*self.hotkeys }
    }

    pub(crate) fn settings(&self) -> AppSettings {
        lock_or_recover(&self.shared.settings).clone()
    }

    pub(crate) fn snapshot(&self) -> EngineSnapshot {
        lock_or_recover(&self.shared.snapshot).clone()
    }

    pub(crate) fn hotkey_status(&self) -> HotkeyStatus {
        self.hotkeys().status()
    }

    pub(crate) fn set_toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        let text = text.into();
        let ttl = match kind {
            ToastKind::Error => Duration::from_secs(10),
            ToastKind::Success | ToastKind::Info => Duration::from_secs(6),
        };
        match kind {
            ToastKind::Error => log::warn!("{text}"),
            ToastKind::Success | ToastKind::Info => log::info!("{text}"),
        }
        self.ui.toast = Some(Toast {
            kind,
            text,
            expires_at: Instant::now() + ttl,
        });
    }

    /// Send an engine command. A send failure is logged and surfaced; the
    /// caller can continue running (e.g. the engine thread may have died).
    pub(crate) fn send_command(&mut self, command: EngineCommand) {
        log::info!("ui -> engine: {command:?}");
        if let Err(error) = self.command_tx.send(command) {
            log::error!("无法向引擎线程发送命令：{error}");
            self.set_toast(
                ToastKind::Error,
                "引擎线程不可用，刚才的操作没有送达。请查看事件日志，或从托盘退出后重新启动程序。",
            );
        }
    }

    /// Mutate shared settings under the lock and always re-sanitize.
    pub(crate) fn write_settings<R>(&mut self, f: impl FnOnce(&mut AppSettings) -> R) -> R {
        let mut guard = lock_or_recover(&self.shared.settings);
        let result = f(&mut guard);
        guard.sanitize();
        result
    }

    /// Mutate only geometry (live-shared with the engine / calibration overlay).
    pub(crate) fn write_calibration<R>(&mut self, f: impl FnOnce(&mut Calibration) -> R) -> R {
        let mut guard = lock_or_recover(&self.shared.settings);
        let result = f(&mut guard.calibration);
        guard.calibration.sanitize();
        result
    }

    // -- start / stop / calibration ----------------------------------------

    /// Validate and start `mode`, using the same confirmation flow for the top
    /// button and the tray menu, including the resolved automatic target.
    pub(crate) fn request_start(&mut self, mode: OutputMode) {
        let settings = self.settings();
        let snapshot = self.snapshot();
        let check = logic::check_start(&settings, &snapshot, mode);
        if !check.errors.is_empty() {
            self.ui.confirm = None;
            self.set_toast(
                ToastKind::Error,
                format!("无法开始输出：{}", check.errors.join(" ")),
            );
            self.open_panel();
            return;
        }
        if let Some(reason) = check.confirm_reason {
            let target = check
                .target
                .as_ref()
                .map(DisplayInfo::display_title)
                .unwrap_or_else(|| "（未知显示器）".into());
            self.ui.confirm = Some(PendingConfirm {
                action: ConfirmAction::Start(mode),
                target: check.target.map(|d| d.key),
                heading: "确认在此目标上启动输出？".into(),
                body: format!(
                    "{reason}\n\n目标：{target}\n\n如果继续，输出窗口会全屏覆盖在该显示器上。请确认你熟悉停止方式（控制面板、托盘或紧急快捷键）。"
                ),
                confirm_label: "继续启动".into(),
            });
            self.open_panel();
            return;
        }
        if settings.mode != mode {
            self.write_settings(|s| s.mode = mode);
        }
        self.send_command(EngineCommand::Start(mode));
    }

    pub(crate) fn request_calibration(&mut self) {
        let settings = self.settings();
        let snapshot = self.snapshot();
        match logic::check_calibration(&settings, &snapshot) {
            Err(error) => {
                self.ui.confirm = None;
                self.set_toast(ToastKind::Error, format!("无法进入校准：{error}"));
                self.open_panel();
            }
            Ok(Some(reason)) => {
                let target = logic::selected_display(&settings, &snapshot)
                    .map(DisplayInfo::display_title)
                    .unwrap_or_else(|| "（未知显示器）".into());
                self.ui.confirm = Some(PendingConfirm {
                    action: ConfirmAction::Calibration,
                    target: logic::selected_display(&settings, &snapshot).map(|d| d.key.clone()),
                    heading: "确认在此目标上进入校准？".into(),
                    body: format!(
                        "{reason}\n\n目标：{target}\n\n校准会在该显示器上全屏显示参考图形。进入后可以在副屏上直接拖动四个角点手柄，也可以使用控制面板里的键盘微调。"
                    ),
                    confirm_label: "继续校准".into(),
                });
                self.open_panel();
            }
            Ok(None) => self.send_command(EngineCommand::StartCalibration),
        }
    }

    pub(crate) fn execute_confirm(&mut self, pending: PendingConfirm) {
        let action = pending.action;
        if !matches!(action, ConfirmAction::Exit)
            && !logic::selected_display(&self.settings(), &self.snapshot())
                .is_some_and(|d| pending.target.as_ref() == Some(&d.key))
        {
            self.set_toast(ToastKind::Error, "输出目标已变化，请重新核对屏幕。");
            return;
        }
        match action {
            ConfirmAction::Start(mode) => {
                let settings = self.settings();
                let snapshot = self.snapshot();
                let check = logic::check_start(&settings, &snapshot, mode);
                if !check.errors.is_empty() {
                    self.set_toast(
                        ToastKind::Error,
                        format!("无法开始输出：{}", check.errors.join(" ")),
                    );
                    return;
                }
                if settings.mode != mode {
                    self.write_settings(|s| s.mode = mode);
                }
                self.send_command(EngineCommand::Start(mode));
            }
            ConfirmAction::Calibration => {
                let settings = self.settings();
                let snapshot = self.snapshot();
                match logic::check_calibration(&settings, &snapshot) {
                    Err(error) => {
                        self.set_toast(ToastKind::Error, format!("无法进入校准：{error}"))
                    }
                    Ok(_) => self.send_command(EngineCommand::StartCalibration),
                }
            }
            ConfirmAction::Exit => {
                self.exit_requested = true;
                log::info!("用户通过控制面板退出应用");
            }
        }
    }

    /// A mode card was clicked. While output is active the new mode is applied
    /// through `SwitchMode` only after its source/VDD requirements validate.
    pub(crate) fn handle_mode_click(&mut self, mode: OutputMode) {
        let settings = self.settings();
        if settings.mode == mode {
            return;
        }
        let snapshot = self.snapshot();
        let running = snapshot.phase == EnginePhase::Running;
        if running {
            let mut candidate = settings.clone();
            candidate.mode = mode;
            if let Err(error) = logic::check_switch(mode, &candidate, &snapshot) {
                self.set_toast(
                    ToastKind::Error,
                    format!("无法切换到 {}：{error}", mode.label()),
                );
                return;
            }
            self.write_settings(|s| s.mode = mode);
            self.send_command(EngineCommand::SwitchMode(mode));
        } else {
            if mode.needs_vdd() {
                if let Some(reason) = logic::vdd_block_reason(&snapshot) {
                    self.set_toast(ToastKind::Error, format!("无法选择 {mode:?}：{reason}"));
                    return;
                }
            }
            self.write_settings(|s| s.mode = mode);
        }
    }

    fn tray_toggle_output(&mut self) {
        let snapshot = self.snapshot();
        if snapshot.phase.is_active() {
            // Stop path: the engine's own ToggleOutput handles active sessions.
            self.send_command(EngineCommand::ToggleOutput);
        } else {
            let mode = self.settings().mode;
            self.request_start(mode);
        }
    }

    fn tray_toggle_calibration(&mut self) {
        let snapshot = self.snapshot();
        if logic::calibration_active(&snapshot) {
            self.send_command(EngineCommand::Stop);
        } else {
            self.request_calibration();
        }
    }

    pub(crate) fn request_exit(&mut self) {
        self.ui.confirm = Some(PendingConfirm {
            action: ConfirmAction::Exit,
            target: None,
            heading: "退出 DisplayStretch？".into(),
            body: "控制面板和托盘图标会关闭，正在输出的画面会停止并由主程序释放引擎与虚拟屏。\
                   当前设置会先写入磁盘。"
                .into(),
            confirm_label: "退出".into(),
        });
    }

    // -- profiles -----------------------------------------------------------

    pub(crate) fn set_profile_feedback(&mut self, error: bool, text: impl Into<String>) {
        let text = text.into();
        if error {
            log::warn!("场地配置：{text}");
        } else {
            log::info!("场地配置：{text}");
        }
        self.ui.profile_feedback = Some(Feedback {
            error,
            text: text.clone(),
        });
        self.set_toast(
            if error {
                ToastKind::Error
            } else {
                ToastKind::Success
            },
            text,
        );
    }

    /// Persist the profile store immediately. Returns false after surfacing
    /// the error; never rolls back the in-memory store.
    pub(crate) fn persist_profiles(&mut self) -> bool {
        match save_profiles(&self.paths.profiles, &self.store) {
            Ok(()) => {
                self.profiles_dirty = false;
                true
            }
            Err(error) => {
                self.profiles_dirty = true;
                let text = format!(
                    "写入场地配置失败（{}）：{error:#}。内存中的配置会保留，退出前会重试。",
                    self.paths.profiles.display()
                );
                log::error!("{text}");
                self.set_toast(ToastKind::Error, text);
                false
            }
        }
    }

    fn save_profiles_if_dirty(&mut self, reason: &str) -> bool {
        if !self.profiles_dirty {
            return true;
        }
        let ok = self.persist_profiles();
        if ok {
            log::info!("场地配置已重新写入磁盘（{reason}）");
        }
        ok
    }

    pub(crate) fn save_profile_overwrite(&mut self) {
        let normalized = match normalize_profile_name(&self.ui.profile_name) {
            Ok(name) => name,
            Err(error) => {
                self.set_profile_feedback(true, format!("无法保存配置：{error}"));
                return;
            }
        };
        let profile = Profile::from_settings(normalized.clone(), &self.settings());
        match self.store.upsert(profile) {
            Ok(()) => {
                let stored = self
                    .store
                    .get(&normalized)
                    .map(|profile| profile.name.clone())
                    .unwrap_or(normalized);
                self.ui.profile_name = stored.clone();
                self.write_settings(|settings| settings.selected_profile = Some(stored.clone()));
                if self.persist_profiles() {
                    self.set_profile_feedback(
                        false,
                        format!("已保存配置“{stored}”（同名配置已覆盖）。"),
                    );
                } else {
                    self.ui.profile_feedback = Some(Feedback {
                        error: true,
                        text: format!("配置“{stored}”已写入内存，但写入磁盘失败；将在退出前重试。"),
                    });
                }
            }
            Err(error) => self.set_profile_feedback(true, format!("无法保存配置：{error}")),
        }
    }

    pub(crate) fn save_profile_as_new(&mut self) {
        let normalized = match normalize_profile_name(&self.ui.profile_name) {
            Ok(name) => name,
            Err(error) => {
                self.set_profile_feedback(true, format!("无法另存为：{error}"));
                return;
            }
        };
        if self.store.get(&normalized).is_some() {
            self.set_profile_feedback(
                true,
                format!(
                    "同名配置“{normalized}”已存在。“另存为”不会覆盖它：请换一个名称，或使用“保存/覆盖”。"
                ),
            );
            return;
        }
        let profile = Profile::from_settings(normalized.clone(), &self.settings());
        match self.store.upsert(profile) {
            Ok(()) => {
                let stored = self
                    .store
                    .get(&normalized)
                    .map(|profile| profile.name.clone())
                    .unwrap_or(normalized);
                self.ui.profile_name = stored.clone();
                self.write_settings(|settings| settings.selected_profile = Some(stored.clone()));
                if self.persist_profiles() {
                    self.set_profile_feedback(false, format!("已另存为新配置“{stored}”。"));
                } else {
                    self.ui.profile_feedback = Some(Feedback {
                        error: true,
                        text: format!("配置“{stored}”已写入内存，但写入磁盘失败；将在退出前重试。"),
                    });
                }
            }
            Err(error) => self.set_profile_feedback(true, format!("无法另存为：{error}")),
        }
    }

    /// Save the current settings over an existing profile (row button).
    pub(crate) fn overwrite_profile_from_current(&mut self, name: &str) {
        let Some(profile) = self.store.get(name).cloned() else {
            self.set_profile_feedback(true, format!("未找到配置“{name}”。"));
            return;
        };
        let updated = Profile::from_settings(profile.name.clone(), &self.settings());
        match self.store.upsert(updated) {
            Ok(()) => {
                self.ui.profile_name = profile.name.clone();
                self.write_settings(|settings| {
                    settings.selected_profile = Some(profile.name.clone())
                });
                if self.persist_profiles() {
                    self.set_profile_feedback(
                        false,
                        format!("已用当前设置覆盖配置“{}”。", profile.name),
                    );
                } else {
                    self.ui.profile_feedback = Some(Feedback {
                        error: true,
                        text: format!(
                            "配置“{}”已更新到内存，但写入磁盘失败；将在退出前重试。",
                            profile.name
                        ),
                    });
                }
            }
            Err(error) => self.set_profile_feedback(true, format!("无法覆盖配置：{error}")),
        }
    }

    /// Delete a profile after the inline confirmation.
    pub(crate) fn delete_profile(&mut self, name: &str) {
        if !self.store.remove(name) {
            self.ui.delete_confirm = None;
            self.set_profile_feedback(true, format!("未找到配置“{name}”，可能已被删除。"));
            return;
        }
        let selected = self.settings().selected_profile.clone();
        if selected
            .as_deref()
            .map(|current| current.eq_ignore_ascii_case(name))
            .unwrap_or(false)
        {
            self.write_settings(|settings| settings.selected_profile = None);
        }
        if self.ui.profile_name.eq_ignore_ascii_case(name) {
            self.ui.profile_name.clear();
        }
        self.ui.delete_confirm = None;
        if self.persist_profiles() {
            self.set_profile_feedback(false, format!("已删除配置“{name}”。"));
        } else {
            self.ui.profile_feedback = Some(Feedback {
                error: true,
                text: format!("配置“{name}”已从内存删除，但写入磁盘失败；将在退出前重试。"),
            });
        }
    }

    pub(crate) fn apply_profile(&mut self, name: &str) {
        let Some(profile) = self.store.get(name).cloned() else {
            self.set_profile_feedback(true, format!("未找到配置“{name}”。"));
            return;
        };
        let snapshot = self.snapshot();
        let active = snapshot.phase == EnginePhase::Running;
        let mut switched: Option<OutputMode> = None;
        let mut switched_from: Option<OutputMode> = None;
        let mut revert_reason: Option<String> = None;
        let mut final_mode;
        {
            let mut guard = lock_or_recover(&self.shared.settings);
            let old_mode = guard.mode;
            profile.apply_to(&mut guard);
            guard.selected_profile = Some(profile.name.clone());
            guard.sanitize();
            if active && guard.mode != old_mode {
                match logic::check_switch(guard.mode, &guard, &snapshot) {
                    Ok(()) => {
                        switched = Some(guard.mode);
                        switched_from = Some(old_mode);
                    }
                    Err(error) => {
                        let wanted = guard.mode;
                        guard.mode = old_mode;
                        revert_reason = Some(format!(
                            "未能切换到 {}（{error}），已保留原模式 {}",
                            wanted.label(),
                            old_mode.label()
                        ));
                    }
                }
            }
            final_mode = guard.mode;
            let _ = &mut final_mode;
        }
        self.ui.profile_name = profile.name.clone();
        if let Some(mode) = switched {
            self.send_command(EngineCommand::SwitchMode(mode));
        }
        let mut text = format!("已应用配置“{}”。", profile.name);
        if let (Some(_from), Some(mode)) = (switched_from, switched) {
            text.push_str(&format!(
                "正在输出：已请求切换到 {}；几何参数即时生效，HDR/采样等输出参数在切换后生效。",
                mode.label()
            ));
        } else if let Some(reason) = revert_reason {
            text.push_str(&reason);
            text.push_str("；其余参数已应用。");
        } else if active {
            text.push_str(
                "正在输出：几何参数实时生效；HDR/采样等输出参数可能需要重新启动输出才完全生效。",
            );
        } else {
            text.push_str(&format!("当前输出模式为 {}。", final_mode.label()));
        }
        self.set_profile_feedback(false, text);
    }

    pub(crate) fn import_profiles_from_path(&mut self) {
        let raw = self.ui.profile_path.trim().trim_matches('"').to_string();
        if raw.is_empty() {
            self.set_profile_feedback(true, "请先填写要导入的 JSON 文件路径。");
            return;
        }
        match import_profiles(Path::new(&raw), &mut self.store) {
            Ok(0) => self.set_profile_feedback(
                true,
                "没有导入任何配置：文件为空，或已达到 128 个配置的上限。",
            ),
            Ok(added) => {
                let saved = self.persist_profiles();
                if saved {
                    self.set_profile_feedback(
                        false,
                        format!("已从文件导入 {added} 个配置（同名配置自动追加“(导入 N)”后缀，不会覆盖现有配置）。"),
                    );
                } else {
                    self.ui.profile_feedback = Some(Feedback {
                        error: true,
                        text: format!(
                            "已导入 {added} 个配置到内存，但写入磁盘失败；将在退出前重试。"
                        ),
                    });
                }
            }
            Err(error) => self.set_profile_feedback(true, format!("导入失败：{error:#}")),
        }
    }

    pub(crate) fn export_profiles_to_path(&mut self) {
        let raw = self.ui.profile_path.trim().trim_matches('"').to_string();
        if raw.is_empty() {
            self.set_profile_feedback(true, "请先填写要导出的 JSON 文件路径。");
            return;
        }
        if self.store.profiles.is_empty() {
            self.set_profile_feedback(true, "当前没有可导出的场地配置。");
            return;
        }
        let count = self.store.profiles.len();
        match export_profiles(Path::new(&raw), &self.store.profiles) {
            Ok(()) => {
                self.set_profile_feedback(false, format!("已导出全部 {count} 个配置到 {raw}。"))
            }
            Err(error) => self.set_profile_feedback(true, format!("导出失败：{error:#}")),
        }
    }

    // -- hotkeys ------------------------------------------------------------

    pub(crate) fn apply_hotkey_draft(&mut self) {
        let draft = self.ui.hotkey_draft.clone();
        let entries: [(&str, &str); 4] = [
            ("紧急停止", draft.emergency.as_str()),
            ("启停输出", draft.toggle_output.as_str()),
            ("切换模式 A/B", draft.toggle_mode_ab.as_str()),
            ("进入校准", draft.enter_calibration.as_str()),
        ];
        let mut errors: Vec<String> = Vec::new();
        let mut specs: Vec<(&str, crate::hotkey::HotkeySpec)> = Vec::new();
        for (label, text) in entries {
            match parse_hotkey(text) {
                Ok(spec) => specs.push((label, spec)),
                Err(error) => errors.push(format!("{label}：{error}")),
            }
        }
        if errors.is_empty() && specs.len() == 4 {
            let mut duplicates: Vec<String> = Vec::new();
            for i in 0..specs.len() {
                for j in (i + 1)..specs.len() {
                    if specs[i].1.modifiers == specs[j].1.modifiers
                        && specs[i].1.vk == specs[j].1.vk
                    {
                        duplicates.push(format!(
                            "“{}”同时被“{}”和“{}”使用，请修改其中一个。",
                            specs[i].1.normalized, specs[i].0, specs[j].0
                        ));
                    }
                }
            }
            errors.extend(duplicates);
        }
        if !errors.is_empty() {
            self.ui.hotkey_errors = errors;
            self.set_toast(
                ToastKind::Error,
                "快捷键未应用：请修正快捷键区域列出的问题。",
            );
            return;
        }
        // `specs.len() == 4` and the order matches the four entries above.
        let normalized = HotkeySettings {
            emergency: specs
                .first()
                .map(|s| s.1.normalized.clone())
                .unwrap_or_default(),
            toggle_output: specs
                .get(1)
                .map(|s| s.1.normalized.clone())
                .unwrap_or_default(),
            toggle_mode_ab: specs
                .get(2)
                .map(|s| s.1.normalized.clone())
                .unwrap_or_default(),
            enter_calibration: specs
                .get(3)
                .map(|s| s.1.normalized.clone())
                .unwrap_or_default(),
        };
        self.submit_hotkeys(normalized);
    }

    pub(crate) fn restore_default_hotkeys(&mut self) {
        self.submit_hotkeys(HotkeySettings::default());
    }

    fn submit_hotkeys(&mut self, desired: HotkeySettings) {
        if self.ui.pending_hotkeys.is_some() {
            return;
        }
        self.ui.hotkey_draft = desired.clone();
        self.ui.hotkey_errors.clear();
        self.hotkeys().reload(&desired);
        self.ui.pending_hotkeys = Some(desired);
    }

    fn poll_hotkeys(&mut self) {
        if self.ui.pending_hotkeys.is_none() {
            return;
        }
        let status = self.hotkey_status();
        if status.reload_pending && self.hotkeys().is_running() {
            return;
        }
        // A rejected shortcut must never replace a working persisted binding.
        let Some(desired) = self.ui.pending_hotkeys.take() else {
            return;
        };
        if status.failures.is_empty() && status.registered.len() == 4 {
            self.write_settings(|s| s.hotkeys = desired.clone());
            self.ui.hotkey_baseline = desired;
            self.set_toast(ToastKind::Success, "已应用全部快捷键。");
        } else {
            self.set_toast(
                ToastKind::Error,
                "快捷键注册失败，已保留原设置。请检查冲突并重试。",
            );
        }
    }

    // -- persistence --------------------------------------------------------

    /// Debounced autosave: called from both the panel timer and the tray timer.
    fn poll_dirty(&mut self) {
        let current = self.settings();
        if current == self.last_saved_settings {
            self.dirty_since = None;
            return;
        }
        let now = Instant::now();
        match self.dirty_since {
            Some(since) if now.saturating_duration_since(since) >= SETTINGS_DEBOUNCE => {
                self.save_settings_if_dirty("自动保存");
            }
            Some(_) => {}
            None => self.dirty_since = Some(now),
        }
    }

    /// Write `shared.settings` if it differs from the last successfully saved
    /// snapshot. Never touches the profile store.
    pub(crate) fn save_settings_if_dirty(&mut self, reason: &str) -> bool {
        let current = self.settings();
        if current == self.last_saved_settings {
            self.dirty_since = None;
            return true;
        }
        match save_settings(&self.paths.settings, &current) {
            Ok(()) => {
                log::info!("设置已保存（{reason}）-> {}", self.paths.settings.display());
                self.last_saved_settings = current;
                self.dirty_since = None;
                true
            }
            Err(error) => {
                let text = format!(
                    "保存设置失败（{reason}）：{error:#}。设置可能尚未写入 {}，请检查该目录的写入权限。",
                    self.paths.settings.display()
                );
                log::error!("{text}");
                self.dirty_since = Some(Instant::now());
                self.ui.toast = Some(Toast {
                    kind: ToastKind::Error,
                    text,
                    expires_at: Instant::now() + Duration::from_secs(10),
                });
                false
            }
        }
    }

    // -- panel / tray plumbing ---------------------------------------------

    pub(crate) fn open_panel(&mut self) {
        if let Some(panel) = self.panel.as_ref() {
            let hwnd = panel.hwnd;
            unsafe {
                if windows::Win32::UI::WindowsAndMessaging::IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
            }
            return;
        }
        // A window is being created right now (or its state is temporarily
        // taken out for rendering): do not create a second one.
        if self.panel_hwnd.is_some() {
            return;
        }
        match panel::PanelState::create(self) {
            Ok(panel) => {
                let hwnd = panel.hwnd;
                self.checked_output = None;
                self.panel = Some(panel);
                self.panel_hwnd = Some(hwnd);
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetTimer(Some(hwnd), panel::TIMER_PANEL, 16, None);
                }
                log::info!(
                    "控制面板已打开：独立 SDR D3D11 设备 + flip-discard 交换链，egui 上下文随面板创建"
                );
            }
            Err(error) => {
                log::error!("无法创建控制面板：{error:#}");
                let text = format!("无法创建控制面板：{error:#}");
                self.ui.toast = Some(Toast {
                    kind: ToastKind::Error,
                    text: text.clone(),
                    expires_at: Instant::now() + Duration::from_secs(10),
                });
                if let Some(tray) = self.tray.as_ref() {
                    if !self.tray_hwnd.0.is_null() {
                        tray.notify(
                            self.tray_hwnd,
                            "DisplayStretch 控制面板创建失败",
                            &format!("{error:#}\n托盘菜单仍可用；可退出后重试。"),
                            true,
                        );
                    }
                }
            }
        }
    }

    /// Destroy the panel window (if any), drop the entire egui/D3D stack and
    /// clear transient dialog state. Safe to call when no panel exists.
    fn close_panel_now(&mut self, reason: &str) {
        let Some(panel) = self.panel.take() else {
            self.panel_hwnd = None;
            self.close_panel_requested = false;
            return;
        };
        let hwnd = panel.hwnd;
        self.panel_hwnd = None;
        self.close_panel_requested = false;
        unsafe {
            let _ = KillTimer(Some(hwnd), panel::TIMER_PANEL);
            let _ = DestroyWindow(hwnd);
        }
        drop(panel);
        self.ui.confirm = None;
        log::info!(
            "控制面板已关闭（{reason}）：窗口已销毁，egui Context / 字体数据 / Renderer / 交换链 / D3D11 设备全部释放"
        );
    }

    fn render_panel_tick(&mut self) {
        // An external monitor can be Windows' primary. Do this once on start
        // or reopen, with the panel in place for synchronous WM_DPICHANGED.
        if let Some(hwnd) = self.panel_hwnd {
            let destination = {
                let snapshot = lock_or_recover(&self.shared.snapshot);
                let output = snapshot
                    .active_target
                    .as_ref()
                    .filter(|_| snapshot.active_mode.is_some());
                if self.checked_output.as_ref() != output {
                    self.checked_output = output.cloned();
                    output.and_then(|key| panel::uncovered_desktop(&snapshot.displays, key))
                } else {
                    None
                }
            };
            if let Some((target, desktop)) = destination {
                panel::keep_controls_visible(hwnd, &target, &desktop);
            }
        }
        let Some(mut panel) = self.panel.take() else {
            return;
        };
        let outcome = panel.render(self);
        if self.close_panel_requested {
            self.close_panel_requested = false;
            let hwnd = panel.hwnd;
            self.panel_hwnd = None;
            unsafe {
                let _ = KillTimer(Some(hwnd), panel::TIMER_PANEL);
                let _ = DestroyWindow(hwnd);
            }
            drop(panel);
            self.ui.confirm = None;
            let _ = self.save_settings_if_dirty("关闭控制面板");
            let _ = self.save_profiles_if_dirty("关闭控制面板");
            log::info!(
                "控制面板已关闭到托盘：窗口已销毁，egui Context / 字体 / Renderer / 交换链 / D3D11 设备全部释放"
            );
        } else {
            self.panel_hwnd = Some(panel.hwnd);
            self.panel = Some(panel);
            if let Err(error) = outcome {
                log::error!("控制面板渲染失败：{error:#}");
                self.needs_panel_recreate = Some(format!("{error:#}"));
            }
        }
    }

    /// After each dispatched message: recover from a lost D3D device once or
    /// twice by rebuilding the whole panel; give up (tray still works) after
    /// repeated failures in a short period.
    fn after_dispatch(&mut self) {
        self.poll_hotkeys();
        if let Some(error) = self.needs_panel_recreate.take() {
            let now = Instant::now();
            let recent = self
                .last_panel_failure
                .map(|at| now.saturating_duration_since(at) < Duration::from_secs(5))
                .unwrap_or(false);
            self.panel_failure_count = if recent {
                self.panel_failure_count + 1
            } else {
                1
            };
            self.last_panel_failure = Some(now);
            if self.panel_failure_count > 3 {
                log::error!(
                    "控制面板连续渲染失败，已停止自动重建（{error}）。托盘仍然可用；请从托盘退出后重新启动程序"
                );
                self.close_panel_now("渲染连续失败");
                self.ui.toast = None;
                show_message_box(
                    &format!(
                        "控制面板渲染连续失败，已停止自动重建。\n\n{error}\n\n托盘仍可用：请从托盘菜单退出 DisplayStretch 后重新启动。"
                    ),
                    "DisplayStretch 控制面板",
                    true,
                );
            } else {
                log::warn!(
                    "控制面板渲染失败，尝试重建整个面板（第 {} 次）：{error}",
                    self.panel_failure_count
                );
                self.close_panel_now("设备丢失后重建");
                self.open_panel();
            }
        }
    }

    // -- tray window --------------------------------------------------------

    fn tray_tooltip(&self, phase: EnginePhase) -> String {
        format!(
            "DisplayStretch · {}\r\n单击打开控制面板，右键显示菜单",
            phase.label()
        )
    }

    fn add_tray_icon(&mut self, hwnd: HWND) {
        let phase = lock_or_recover(&self.shared.snapshot).phase;
        let tooltip = self.tray_tooltip(phase);
        let added = self
            .tray
            .as_mut()
            .map(|tray| tray.add_icon(hwnd, &tooltip))
            .unwrap_or(false);
        if added {
            self.tray_tip_phase = Some(phase);
        } else {
            log::error!("添加托盘图标失败");
        }
    }

    fn on_tray_tick(&mut self, hwnd: HWND) {
        self.poll_dirty();
        if std::mem::take(&mut self.topology_dirty) {
            self.send_command(EngineCommand::RefreshDisplays);
        }
        let phase = lock_or_recover(&self.shared.snapshot).phase;
        if self.tray_tip_phase != Some(phase) {
            let tooltip = self.tray_tooltip(phase);
            if let Some(tray) = self.tray.as_mut() {
                if tray.update_tip(hwnd, &tooltip) {
                    self.tray_tip_phase = Some(phase);
                }
            }
        }
    }

    fn on_tray_message(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            tray::WM_APP_TRAY => {
                let mouse_message = lparam.0 as u32;
                match mouse_message {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => self.open_panel(),
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        // Popup menu only on right click; left click opens the panel.
                        if let Some(tray) = self.tray.as_ref() {
                            tray.show_menu(hwnd);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_DISPLAYCHANGE => {
                self.topology_dirty = true;
                LRESULT(0)
            }
            // DBT_DEVNODES_CHANGED also fires when an HDMI panel is plugged
            // in but the active desktop stays at the same resolution.
            windows::Win32::UI::WindowsAndMessaging::WM_DEVICECHANGE if wparam.0 == 7 => {
                self.topology_dirty = true;
                LRESULT(1)
            }
            m if m != 0 && m == self.taskbar_created_msg => {
                log::info!("Explorer 任务栏已重建（TaskbarCreated），重新添加托盘图标");
                self.add_tray_icon(hwnd);
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u32;
                match id {
                    tray::TRAY_ID_OPEN => self.open_panel(),
                    tray::TRAY_ID_TOGGLE_OUTPUT => self.tray_toggle_output(),
                    tray::TRAY_ID_TOGGLE_CALIBRATION => self.tray_toggle_calibration(),
                    tray::TRAY_ID_EXIT => {
                        log::info!("托盘菜单：退出");
                        self.exit_requested = true;
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_TRAY {
                    self.on_tray_tick(hwnd);
                }
                LRESULT(0)
            }
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    let _ = self.save_settings_if_dirty("系统注销/关机");
                    let _ = self.save_profiles_if_dirty("系统注销/关机");
                }
                LRESULT(0)
            }
            WM_CLOSE => LRESULT(0),
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub(crate) fn on_panel_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            windows::Win32::UI::WindowsAndMessaging::WM_GETMINMAXINFO => {
                panel::apply_min_track_size(hwnd, lparam);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == panel::TIMER_PANEL => {
                self.render_panel_tick();
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = self.save_settings_if_dirty("关闭控制面板");
                let _ = self.save_profiles_if_dirty("关闭控制面板");
                self.close_panel_now("关闭控制面板");
                LRESULT(0)
            }
            WM_DESTROY => {
                if self.panel_hwnd == Some(hwnd) {
                    self.panel_hwnd = None;
                }
                LRESULT(0)
            }
            _ => {
                let Some(panel) = self.panel.as_mut() else {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                };
                if panel.hwnd != hwnd {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                panel.on_message(hwnd, msg, wparam, lparam)
            }
        }
    }

    fn cleanup(&mut self) -> i32 {
        let saved = self.save_settings_if_dirty("退出应用");
        let profiles_saved = self.save_profiles_if_dirty("退出应用");
        // Remove the icon first, then destroy the panel and the hidden tray
        // window so GetMessageW has nothing left to dispatch afterwards.
        if let Some(mut tray) = self.tray.take() {
            if !self.tray_hwnd.0.is_null() {
                tray.remove_icon(self.tray_hwnd);
            }
            drop(tray);
        }
        self.close_panel_now("退出应用");
        if !self.tray_hwnd.0.is_null() {
            let hwnd = self.tray_hwnd;
            self.tray_hwnd = HWND::default();
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_TRAY);
                let _ = DestroyWindow(hwnd);
            }
        }
        if !saved || !profiles_saved {
            log::error!(
                "退出时存在未成功写入的更改（设置保存成功={saved}，配置保存成功={profiles_saved}）"
            );
            if !saved {
                show_message_box(
                    &format!(
                        "设置保存失败，部分更改可能未写入磁盘。\n\n请检查 {} 的写入权限。",
                        self.paths.settings.display()
                    ),
                    "DisplayStretch — 退出时保存失败",
                    true,
                );
            }
        }
        log::info!("UI 已清理完毕：托盘图标已删除，窗口与 egui/D3D11 资源已释放");
        self.exit_code
    }
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut UiState;
    if raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: the pointer was installed in `init_tray` and the state lives on
    // this (the UI) thread until after the tray window is destroyed.
    let state = unsafe { &mut *raw };
    state.on_tray_message(hwnd, msg, wparam, lparam)
}

fn register_tray_class() -> Result<()> {
    let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
    let hinstance = HINSTANCE(module.0);
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(tray_wndproc),
        hInstance: hinstance,
        hCursor: cursor,
        lpszClassName: TRAY_CLASS_NAME,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&class) };
    if atom == 0 {
        let error = unsafe { GetLastError() };
        // ERROR_CLASS_ALREADY_EXISTS (1410) is fine on a second `run_ui`.
        if error.0 != 1410 {
            return Err(anyhow!(
                "RegisterClassExW({TRAY_CLASS_NAME:?}) 失败：{error:?}"
            ));
        }
    }
    Ok(())
}

fn init_tray(state: &mut UiState) -> Result<()> {
    register_tray_class().context("注册托盘窗口类失败")?;
    let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
    let hinstance = HINSTANCE(module.0);
    // A hidden top-level window (not HWND_MESSAGE) so it receives the
    // TaskbarCreated broadcast after an Explorer restart.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            TRAY_CLASS_NAME,
            TRAY_TITLE,
            WINDOW_STYLE(WS_OVERLAPPED.0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .context("创建托盘隐藏窗口失败")?;
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as *mut UiState as isize);
    }
    state.tray_hwnd = hwnd;
    state.taskbar_created_msg =
        unsafe { RegisterWindowMessageW(PCWSTR(wide(TASKBAR_CREATED_MESSAGE).as_ptr())) };
    let tray = tray::Tray::new().context("初始化系统托盘失败")?;
    state.tray = Some(tray);
    state.add_tray_icon(hwnd);
    if !state
        .tray
        .as_ref()
        .map(|tray| tray.is_added())
        .unwrap_or(false)
    {
        return Err(anyhow!(
            "无法在通知区域添加 DisplayStretch 托盘图标（Shell_NotifyIconW NIM_ADD 失败）"
        ));
    }
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_TRAY, TRAY_TIMER_MS, None);
    }
    log::info!("托盘已就绪：隐藏窗口已创建，图标已添加到通知区域");
    Ok(())
}

/// Run the tray + control-panel UI on the calling thread until the user exits.
///
/// The function owns no engine resources: it returns when the tray “退出” item
/// or the in-panel exit confirmation is used. It never sends
/// `EngineCommand::Shutdown` and never joins the engine thread; `main` does both
/// after this returns. Before returning it saves changed settings, removes the
/// tray icon and drops every panel/egui/D3D11 resource.
pub fn run_ui(context: UiContext, hotkeys: &HotkeyController) -> Result<UiExit> {
    for warning in &context.startup_warnings {
        log::warn!("启动警告：{warning}");
    }
    let open_panel_on_start = context.open_panel_on_start;
    let mut state = UiState::new(context, hotkeys);
    if let Err(error) = init_tray(&mut state) {
        log::error!("托盘初始化失败：{error:#}");
        // Best-effort cleanup so nothing half-created leaks out of run_ui.
        let _ = state.cleanup();
        return Err(error);
    }
    if open_panel_on_start {
        state.open_panel();
    }

    let mut message = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    let mut exit_code = 0_i32;
    loop {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            if result.0 < 0 {
                log::error!("GetMessageW 失败，UI 消息循环退出");
                exit_code = 1;
            }
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        state.after_dispatch();
        if state.exit_requested {
            log::info!("收到退出请求，开始保存并清理 UI");
            break;
        }
    }
    state.exit_code = exit_code;
    let _ = state.cleanup();
    let store = std::mem::take(&mut state.store);
    Ok(UiExit { store, exit_code })
}

// Keep the `LogLevel` import meaningful for the view's colour mapping and make
// sure the public re-export stays reachable without warnings in test builds.
#[allow(dead_code)]
pub(crate) fn log_level_label(level: LogLevel) -> &'static str {
    level.label()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn default_export_path_is_in_documents() {
        let path = default_profile_path();
        assert!(path.ends_with("DisplayStretch-profiles.json"), "{path}");
        if std::env::var_os("USERPROFILE").is_some() || std::env::var_os("HOME").is_some() {
            assert!(path.contains("Documents"), "{path}");
        }
    }

    #[test]
    fn wide_is_nul_terminated() {
        let value = wide("中文");
        assert_eq!(value.last(), Some(&0));
        assert!(value.len() > 2);
    }

    #[test]
    #[ignore = "temporarily registers real F13-F20 shortcuts on the interactive desktop"]
    fn occupied_hotkey_does_not_replace_saved_settings() {
        fn bindings(first: usize) -> HotkeySettings {
            let key = |i: usize| format!("Ctrl+Alt+Shift+F{}", first + i);
            HotkeySettings {
                emergency: key(0),
                toggle_output: key(1),
                toggle_mode_ab: key(2),
                enter_calibration: key(3),
            }
        }
        fn wait_for_result(state: &mut UiState) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while state.ui.pending_hotkeys.is_some() {
                assert!(Instant::now() < deadline, "hotkey reload timed out");
                state.poll_hotkeys();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let shared = SharedControl::default();
        let (tx, _rx) = std::sync::mpsc::channel();
        let start = |keys| {
            crate::hotkey::spawn_hotkeys(
                keys,
                tx.clone(),
                shared.escape_requested.clone(),
                shared.overlay_hwnd.clone(),
            )
            .unwrap()
        };
        let initial = bindings(13);
        let occupied = bindings(17);
        let controller = start(initial.clone());
        let blocker = start(occupied.clone());
        assert_eq!(blocker.status().registered.len(), 4);
        assert_eq!(controller.status().registered.len(), 4);
        lock_or_recover(&shared.settings).hotkeys = initial.clone();
        let mut state = UiState::new(
            UiContext {
                shared,
                command_tx: tx,
                store: ProfileStore::default(),
                paths: StorePaths::new("target/hotkey-test"),
                startup_warnings: vec![],
                open_panel_on_start: false,
            },
            &controller,
        );
        state.ui.hotkey_draft.toggle_output = occupied.toggle_output.clone();
        state.apply_hotkey_draft();
        wait_for_result(&mut state);
        assert!(!controller.status().failures.is_empty());
        assert_eq!(controller.status().registered.len(), 4);
        assert_eq!(state.settings().hotkeys, initial);
        drop(blocker);
        state.apply_hotkey_draft();
        wait_for_result(&mut state);
        assert!(controller.status().failures.is_empty());
        assert_eq!(
            state.settings().hotkeys.toggle_output,
            occupied.toggle_output
        );
    }

    #[test]
    fn unused_path_import_is_intentional() {
        let _ = PathBuf::from("x");
        let _ = Path::new("x");
    }
}
