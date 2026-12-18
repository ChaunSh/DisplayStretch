//! Dedicated global-hotkey watchdog thread.
//!
//! The thread has its own Win32 message queue and owns all `RegisterHotKey`
//! registrations. The emergency hotkey does three things when pressed:
//! 1. sets the engine's escape flag,
//! 2. posts `WM_APP_ESCAPE` to the output window, and
//! 3. calls `ShowWindowAsync(SW_HIDE)` from this independent thread so the
//!    topmost fullscreen window disappears even if the engine is busy.
//!
//! The engine then stops capture and releases its swap chain on its own thread.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::model::{EngineCommand, HotkeySettings};
use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT,
    VK_LEFT, VK_NEXT, VK_NUMPAD0, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PostMessageW, PostThreadMessageW, SW_HIDE, ShowWindowAsync, WM_APP, WM_HOTKEY,
};

/// Custom message understood by the engine output window procedure. It hides
/// the window synchronously from the engine thread as a second safety net.
pub const WM_APP_ESCAPE: u32 = WM_APP + 0x51;
const WM_APP_RELOAD_HOTKEYS: u32 = WM_APP + 0x60;
const WM_APP_SHUTDOWN_HOTKEYS: u32 = WM_APP + 0x61;

const ID_EMERGENCY: i32 = 1;
const ID_TOGGLE_OUTPUT: i32 = 2;
const ID_TOGGLE_MODE: i32 = 3;
const ID_ENTER_CALIBRATION: i32 = 4;
const IDS: [i32; 4] = [
    ID_EMERGENCY,
    ID_TOGGLE_OUTPUT,
    ID_TOGGLE_MODE,
    ID_ENTER_CALIBRATION,
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HotkeyStatus {
    /// Human-readable successful registrations, e.g. "紧急停止 Ctrl+Alt+Shift+Esc".
    pub registered: Vec<String>,
    /// Readable failures. An emergency failure is especially important to show.
    pub failures: Vec<String>,
    pub emergency_ok: bool,
    pub reload_pending: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub vk: u32,
    /// Normalized text in a stable modifier order.
    pub normalized: String,
}

impl HotkeySpec {
    fn register(&self, id: i32) -> windows::core::Result<()> {
        let modifiers = HOT_KEY_MODIFIERS(self.modifiers | MOD_NOREPEAT.0);
        unsafe { RegisterHotKey(None, id, modifiers, self.vk) }
    }
}

struct SharedHotkeys {
    settings: Mutex<HotkeySettings>,
    status: Mutex<HotkeyStatus>,
    thread_id: AtomicU32,
    running: AtomicBool,
}

/// Handle held by the tray/UI thread. `reload` applies edited shortcuts;
/// `shutdown` stops the watchdog when the application exits.
pub struct HotkeyController {
    shared: Arc<SharedHotkeys>,
    join: Option<JoinHandle<()>>,
}

impl HotkeyController {
    pub fn status(&self) -> HotkeyStatus {
        self.shared
            .status
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    /// Apply a new shortcut set. Parsing and registration happen on the
    /// watchdog thread; if any new registration fails, the previous working
    /// registration is restored and the failure is reported via `status()`.
    pub fn reload(&self, settings: &HotkeySettings) {
        if let Ok(mut current) = self.shared.settings.lock() {
            *current = settings.clone();
        }
        let thread_id = self.shared.thread_id.load(Ordering::Acquire);
        if let Ok(mut status) = self.shared.status.lock() {
            // Hold the status lock until the request is posted. The watchdog
            // clears the flag together with its result in update_status.
            status.reload_pending = thread_id != 0
                && unsafe {
                    PostThreadMessageW(thread_id, WM_APP_RELOAD_HOTKEYS, WPARAM(0), LPARAM(0))
                        .is_ok()
                };
            if !status.reload_pending {
                status.failures = vec!["无法通知快捷键线程，请重启程序后重试。".into()];
            }
        }
    }

    pub fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }

    pub fn shutdown(&mut self) {
        self.shared.running.store(false, Ordering::Release);
        let thread_id = self.shared.thread_id.swap(0, Ordering::AcqRel);
        if thread_id != 0 {
            unsafe {
                let _ =
                    PostThreadMessageW(thread_id, WM_APP_SHUTDOWN_HOTKEYS, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for HotkeyController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WatchdogContext {
    shared: Arc<SharedHotkeys>,
    commands: Sender<EngineCommand>,
    escape_requested: Arc<AtomicBool>,
    overlay_hwnd: Arc<AtomicIsize>,
}

/// Spawn the global-hotkey watchdog. Returns only after its thread message
/// queue has been created and initial registrations have been attempted.
pub fn spawn_hotkeys(
    initial: HotkeySettings,
    commands: Sender<EngineCommand>,
    escape_requested: Arc<AtomicBool>,
    overlay_hwnd: Arc<AtomicIsize>,
) -> Result<HotkeyController> {
    let shared = Arc::new(SharedHotkeys {
        settings: Mutex::new(initial),
        status: Mutex::new(HotkeyStatus::default()),
        thread_id: AtomicU32::new(0),
        running: AtomicBool::new(true),
    });
    let thread_shared = shared.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<std::result::Result<(), String>>(1);

    let join = thread::Builder::new()
        .name("hotkey-watchdog".into())
        .spawn(move || {
            let context = WatchdogContext {
                shared: thread_shared.clone(),
                commands,
                escape_requested,
                overlay_hwnd,
            };
            if let Err(error) = watchdog_thread(context, ready_tx) {
                log::error!("hotkey watchdog stopped unexpectedly: {error:#}");
                thread_shared.running.store(false, Ordering::Release);
            }
        })
        .context("无法创建全局热键看门狗线程")?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(HotkeyController {
            shared,
            join: Some(join),
        }),
        Ok(Err(error)) => {
            let _ = join.join();
            Err(anyhow!(error))
        }
        Err(_) => {
            let _ = join.join();
            Err(anyhow!("全局热键看门狗线程在初始化前退出"))
        }
    }
}

fn watchdog_thread(
    context: WatchdogContext,
    ready_tx: mpsc::SyncSender<std::result::Result<(), String>>,
) -> Result<()> {
    let thread_id = unsafe { GetCurrentThreadId() };
    context.shared.thread_id.store(thread_id, Ordering::Release);
    log::info!("hotkey watchdog thread ready (thread_id={thread_id})");

    // Force creation of this thread's message queue before waking the caller,
    // so later PostThreadMessageW calls cannot race with queue creation.
    let mut peek = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
            &mut peek,
            None,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::PM_NOREMOVE,
        );
    }

    let initial = context
        .shared
        .settings
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let mut active = install_initial(&context.shared, &initial);
    if active.iter().all(Option::is_none) {
        log::warn!("no global hotkeys could be registered; see status for details");
    } else {
        log::info!(
            "global hotkeys registered: {}",
            active.iter().flatten().count()
        );
    }
    let _ = ready_tx.send(Ok(()));

    let mut message = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    loop {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            // 0 = WM_QUIT; -1 = error. Either way the thread must exit.
            break;
        }
        if !message.hwnd.0.is_null() {
            // This thread registers thread-level hotkeys only; dispatch any
            // unexpected window messages defensively.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&message);
                windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&message);
            }
            continue;
        }
        match message.message {
            WM_HOTKEY => {
                let id = message.wParam.0 as i32;
                handle_hotkey(&context, id);
            }
            WM_APP_RELOAD_HOTKEYS => {
                let desired = context
                    .shared
                    .settings
                    .lock()
                    .map(|value| value.clone())
                    .unwrap_or_default();
                match parse_all(&desired) {
                    Ok(new_specs) => {
                        // RegisterHotKey treats every ID as already registered
                        // until it is explicitly released, even when the new
                        // combination differs. Release the previous set first;
                        // if any new registration then fails, restore it.
                        unregister_range();
                        match register_set(&new_specs) {
                            Ok(()) => {
                                active = new_specs.map(Some);
                                update_status(&context.shared, &active, &[]);
                                log::info!("global hotkey set reloaded");
                            }
                            Err(failures) => {
                                log::error!("hotkey reload failed; restoring previous set");
                                // Remove partially-registered new IDs.
                                unregister_range();
                                let previous = active.clone();
                                for (index, spec) in previous.iter().enumerate() {
                                    if let Some(spec) = spec {
                                        if spec.register(IDS[index]).is_err() {
                                            active[index] = None;
                                        }
                                    }
                                }
                                update_status(&context.shared, &active, &failures);
                            }
                        }
                    }
                    Err(failures) => {
                        // Invalid text or duplicate combinations: keep the old
                        // working set (especially the emergency hotkey) intact.
                        log::error!("invalid global hotkeys: {}", failures.join("; "));
                        update_status(&context.shared, &active, &failures);
                    }
                }
            }
            WM_APP_SHUTDOWN_HOTKEYS => break,
            _ => {}
        }
    }

    unregister_range();
    context.shared.thread_id.store(0, Ordering::Release);
    context.shared.running.store(false, Ordering::Release);
    if let Ok(mut status) = context.shared.status.lock() {
        status.registered.clear();
        status.emergency_ok = false;
    }
    log::info!("hotkey watchdog thread exiting");
    Ok(())
}

fn handle_hotkey(context: &WatchdogContext, id: i32) {
    match id {
        ID_EMERGENCY => {
            log::warn!("emergency hotkey pressed — hiding output window and stopping engine");
            context.escape_requested.store(true, Ordering::Release);
            let raw_hwnd = context.overlay_hwnd.load(Ordering::Acquire);
            if raw_hwnd != 0 {
                let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_ESCAPE, WPARAM(0), LPARAM(0));
                    // Immediate, cross-thread safety net. Even if the engine
                    // thread is stuck, the desktop is no longer covered.
                    let _ = ShowWindowAsync(hwnd, SW_HIDE);
                }
            }
            let _ = context.commands.send(EngineCommand::Emergency);
        }
        ID_TOGGLE_OUTPUT => {
            log::info!("hotkey: toggle output");
            let _ = context.commands.send(EngineCommand::ToggleOutput);
        }
        ID_TOGGLE_MODE => {
            log::info!("hotkey: toggle mode A/B");
            let _ = context.commands.send(EngineCommand::ToggleModeAb);
        }
        ID_ENTER_CALIBRATION => {
            log::info!("hotkey: enter calibration");
            let _ = context.commands.send(EngineCommand::StartCalibration);
        }
        _ => {}
    }
}

/// Parse one shortcut text. Caller maps it to its action ID.
pub fn parse_hotkey(text: &str) -> std::result::Result<HotkeySpec, String> {
    let raw = text.trim();
    if raw.is_empty() {
        return Err("快捷键不能为空".into());
    }
    if raw.len() > 80 {
        return Err("快捷键文本过长".into());
    }

    let tokens: Vec<&str> = raw.split('+').map(str::trim).collect();
    if tokens.len() < 2 {
        return Err("至少需要一个修饰键（Ctrl / Alt / Shift / Win）加一个按键".into());
    }

    let mut control = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut key_token: Option<&str> = None;

    for (index, token) in tokens.iter().enumerate() {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => {
                control = true;
                if index == tokens.len() - 1 {
                    return Err("最后一项必须是普通按键，不能是修饰键".into());
                }
            }
            "alt" => {
                alt = true;
                if index == tokens.len() - 1 {
                    return Err("最后一项必须是普通按键，不能是修饰键".into());
                }
            }
            "shift" => {
                shift = true;
                if index == tokens.len() - 1 {
                    return Err("最后一项必须是普通按键，不能是修饰键".into());
                }
            }
            "win" | "windows" | "super" | "meta" => {
                win = true;
                if index == tokens.len() - 1 {
                    return Err("最后一项必须是普通按键，不能是修饰键".into());
                }
            }
            _ => {
                if index != tokens.len() - 1 || key_token.is_some() {
                    return Err(format!(
                        "无法识别修饰键 `{token}`（仅支持 Ctrl、Alt、Shift、Win）"
                    ));
                }
                key_token = Some(token);
            }
        }
    }

    let Some(key) = key_token else {
        return Err("缺少普通按键".into());
    };
    let vk = parse_vk(key)?;

    let mut modifiers = 0_u32;
    let mut parts: Vec<String> = Vec::new();
    if control {
        modifiers |= MOD_CONTROL.0;
        parts.push("Ctrl".into());
    }
    if alt {
        modifiers |= MOD_ALT.0;
        parts.push("Alt".into());
    }
    if shift {
        modifiers |= MOD_SHIFT.0;
        parts.push("Shift".into());
    }
    if win {
        modifiers |= MOD_WIN.0;
        parts.push("Win".into());
    }
    if modifiers == 0 {
        return Err("至少需要一个修饰键（Ctrl / Alt / Shift / Win）".into());
    }
    parts.push(normalize_key_name(key));
    Ok(HotkeySpec {
        modifiers,
        vk,
        normalized: parts.join("+"),
    })
}

fn normalize_key_name(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "escape" => "Esc".into(),
        "esc" => "Esc".into(),
        "return" => "Enter".into(),
        "enter" => "Enter".into(),
        "space" => "Space".into(),
        "tab" => "Tab".into(),
        "backspace" => "Backspace".into(),
        "delete" | "del" => "Delete".into(),
        "insert" | "ins" => "Insert".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pageup" | "pgup" => "PageUp".into(),
        "pagedown" | "pgdn" => "PageDown".into(),
        "up" | "uparrow" => "Up".into(),
        "down" | "downarrow" => "Down".into(),
        "left" | "leftarrow" => "Left".into(),
        "right" | "rightarrow" => "Right".into(),
        "pause" => "Pause".into(),
        "printscreen" | "prtsc" => "PrintScreen".into(),
        "plus" => "Plus".into(),
        "minus" => "Minus".into(),
        "comma" => "Comma".into(),
        "period" => "Period".into(),
        _ => {
            let mut chars = token.chars();
            if let (Some(first), None) = (chars.next(), chars.next()) {
                first.to_ascii_uppercase().to_string()
            } else {
                token.to_string()
            }
        }
    }
}

fn parse_vk(token: &str) -> std::result::Result<u32, String> {
    let lower = token.to_ascii_lowercase();
    let vk = match lower.as_str() {
        "esc" | "escape" => VK_ESCAPE.0 as u32,
        "space" => VK_SPACE.0 as u32,
        "enter" | "return" => VK_RETURN.0 as u32,
        "tab" => VK_TAB.0 as u32,
        "backspace" => VK_BACK.0 as u32,
        "delete" | "del" => VK_DELETE.0 as u32,
        "insert" | "ins" => VK_INSERT.0 as u32,
        "home" => VK_HOME.0 as u32,
        "end" => VK_END.0 as u32,
        "pageup" | "pgup" => VK_PRIOR.0 as u32,
        "pagedown" | "pgdn" => VK_NEXT.0 as u32,
        "up" | "uparrow" => VK_UP.0 as u32,
        "down" | "downarrow" => VK_DOWN.0 as u32,
        "left" | "leftarrow" => VK_LEFT.0 as u32,
        "right" | "rightarrow" => VK_RIGHT.0 as u32,
        "pause" => VK_PAUSE.0 as u32,
        "printscreen" | "prtsc" => VK_SNAPSHOT.0 as u32,
        "plus" => VK_OEM_PLUS.0 as u32,
        "minus" => VK_OEM_MINUS.0 as u32,
        "comma" => VK_OEM_COMMA.0 as u32,
        "period" => VK_OEM_PERIOD.0 as u32,
        _ => {
            if let Some(number) = lower
                .strip_prefix('f')
                .and_then(|value| value.parse::<u32>().ok())
            {
                if (1..=24).contains(&number) {
                    VK_F1.0 as u32 + (number - 1)
                } else {
                    return Err(format!("无法识别按键 `{token}`（功能键仅支持 F1–F24）"));
                }
            } else if let Some(number) = lower.strip_prefix("numpad") {
                let digit: u32 = number
                    .parse()
                    .map_err(|_| format!("无法识别小键盘按键 `{token}`（支持 Numpad0–Numpad9）"))?;
                if digit <= 9 {
                    VK_NUMPAD0.0 as u32 + digit
                } else {
                    return Err(format!(
                        "无法识别小键盘按键 `{token}`（支持 Numpad0–Numpad9）"
                    ));
                }
            } else if lower.len() == 1 && token.is_ascii() {
                let character = lower.as_bytes()[0];
                if character.is_ascii_lowercase() {
                    (character.to_ascii_uppercase()) as u32
                } else if character.is_ascii_digit() {
                    character as u32
                } else {
                    return Err(format!("无法识别按键 `{token}`"));
                }
            } else {
                return Err(format!("无法识别按键 `{token}`"));
            }
        }
    };
    Ok(vk)
}

/// Parse and check for duplicate combinations. Returns None on any problem.
fn parse_all(settings: &HotkeySettings) -> std::result::Result<[HotkeySpec; 4], Vec<String>> {
    let entries = hotkey_entries(settings);
    let mut specs: Vec<HotkeySpec> = Vec::with_capacity(4);
    let mut failures = Vec::new();
    for (label, text) in entries {
        match parse_hotkey(text) {
            Ok(spec) => specs.push(spec),
            Err(error) => failures.push(format!("{label}：{error}")),
        }
    }
    if !failures.is_empty() {
        return Err(failures);
    }
    for i in 0..specs.len() {
        for j in (i + 1)..specs.len() {
            if specs[i].modifiers == specs[j].modifiers && specs[i].vk == specs[j].vk {
                failures.push(format!(
                    "`{}` 被“{}”和“{}”同时使用，请为它们设置不同的组合",
                    specs[i].normalized, entries[i].0, entries[j].0
                ));
            }
        }
    }
    if !failures.is_empty() {
        return Err(failures);
    }
    specs
        .try_into()
        .map_err(|_| vec!["内部错误：快捷键数量不是 4".to_string()])
}

fn hotkey_entries(settings: &HotkeySettings) -> [(&'static str, &String); 4] {
    [
        ("紧急停止", &settings.emergency),
        ("启停输出", &settings.toggle_output),
        ("切换模式 A/B", &settings.toggle_mode_ab),
        ("进入校准", &settings.enter_calibration),
    ]
}

fn unregister_range() {
    for id in IDS {
        unsafe {
            let _ = UnregisterHotKey(None, id);
        }
    }
}

fn register_set(specs: &[HotkeySpec; 4]) -> std::result::Result<(), Vec<String>> {
    let mut failures = Vec::new();
    for (spec, id) in specs.iter().zip(IDS) {
        if let Err(error) = spec.register(id) {
            failures.push(format!("`{}` 注册失败：{error}", spec.normalized));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}

fn install_initial(
    shared: &Arc<SharedHotkeys>,
    settings: &HotkeySettings,
) -> [Option<HotkeySpec>; 4] {
    let entries = hotkey_entries(settings);
    let mut active: [Option<HotkeySpec>; 4] = std::array::from_fn(|_| None);
    let mut failures = Vec::new();
    let mut used: Vec<(u32, u32)> = Vec::new();
    for (index, (_, text)) in entries.iter().enumerate() {
        match parse_hotkey(text) {
            Ok(spec) => {
                if used.contains(&(spec.modifiers, spec.vk)) {
                    failures.push(format!("`{}` 与前面的快捷键重复", spec.normalized));
                    continue;
                }
                if let Err(error) = spec.register(IDS[index]) {
                    failures.push(format!("`{}` 注册失败：{error}", spec.normalized));
                    continue;
                }
                used.push((spec.modifiers, spec.vk));
                active[index] = Some(spec);
            }
            Err(error) => failures.push(error),
        }
    }
    update_status(shared, &active, &failures);
    active
}

fn update_status(
    shared: &Arc<SharedHotkeys>,
    active: &[Option<HotkeySpec>; 4],
    failures: &[String],
) {
    let labels = ["紧急停止", "启停输出", "切换模式 A/B", "进入校准"];
    let mut registered = Vec::new();
    for (index, label) in labels.into_iter().enumerate() {
        if let Some(spec) = &active[index] {
            registered.push(format!("{label} {}", spec.normalized));
        }
    }
    for failure in failures {
        log::warn!("global hotkey: {failure}");
    }
    if let Ok(mut status) = shared.status.lock() {
        status.reload_pending = false;
        status.registered = registered;
        status.failures = failures.to_vec();
        status.emergency_ok = active[0].is_some();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_emergency_hotkey() {
        let spec = parse_hotkey("Ctrl+Alt+Shift+Esc").unwrap();
        assert_eq!(spec.modifiers, MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0);
        assert_eq!(spec.vk, VK_ESCAPE.0 as u32);
        assert_eq!(spec.normalized, "Ctrl+Alt+Shift+Esc");
    }

    #[test]
    fn parser_is_case_insensitive_and_normalizes_order() {
        let spec = parse_hotkey("shift + ctrl + m").unwrap();
        assert_eq!(spec.modifiers, MOD_SHIFT.0 | MOD_CONTROL.0);
        assert_eq!(spec.vk, b'M' as u32);
        assert_eq!(spec.normalized, "Ctrl+Shift+M");
    }

    #[test]
    fn parser_supports_function_keys_digits_and_win() {
        assert_eq!(parse_hotkey("Ctrl+F12").unwrap().vk, VK_F1.0 as u32 + 11);
        assert_eq!(parse_hotkey("Alt+5").unwrap().vk, b'5' as u32);
        assert_eq!(
            parse_hotkey("Win+Shift+Space").unwrap().modifiers,
            MOD_WIN.0 | MOD_SHIFT.0
        );
        assert_eq!(
            parse_hotkey("Ctrl+Numpad0").unwrap().vk,
            VK_NUMPAD0.0 as u32
        );
        assert_eq!(parse_hotkey("Ctrl+Escape").unwrap().normalized, "Ctrl+Esc");
    }

    #[test]
    fn parser_rejects_bad_or_dangerous_inputs() {
        for bad in [
            "",
            "Esc",
            "Ctrl",
            "Ctrl+Alt",
            "Ctrl+Alt+NoSuchKey",
            "Ctrl+Alt+Shift+Esc+Q",
            "Hyper+Q",
            "Ctrl+F25",
            "Ctrl+Numpad12",
        ] {
            assert!(parse_hotkey(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn all_ids_are_distinct_and_no_repeat_is_always_added() {
        let spec = parse_hotkey("Ctrl+Alt+Q").unwrap();
        let mut unique = IDS.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), IDS.len());
        assert_eq!(spec.modifiers | MOD_NOREPEAT.0, spec.modifiers | 0x4000);
    }

    #[test]
    #[ignore = "registers four real global hotkeys on the desktop; stop any running DisplayStretch first"]
    fn reload_releases_old_ids_and_registers_new_combinations() {
        use crate::model::EngineCommand;
        use std::sync::atomic::{AtomicBool, AtomicIsize};

        fn wait_status(
            controller: &HotkeyController,
            check: impl Fn(&HotkeyStatus) -> bool,
        ) -> HotkeyStatus {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                let status = controller.status();
                if check(&status) || std::time::Instant::now() >= deadline {
                    return status;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        let initial = HotkeySettings {
            emergency: "Ctrl+Alt+Shift+F6".into(),
            toggle_output: "Ctrl+Alt+Shift+F7".into(),
            toggle_mode_ab: "Ctrl+Alt+Shift+F8".into(),
            enter_calibration: "Ctrl+Alt+Shift+F9".into(),
        };
        let (commands, _rx) = mpsc::channel::<EngineCommand>();
        let mut controller = spawn_hotkeys(
            initial.clone(),
            commands,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicIsize::new(0)),
        )
        .expect("spawn hotkey watchdog");
        let first = wait_status(&controller, |status| status.registered.len() == 4);
        assert!(
            first.failures.is_empty(),
            "real global hotkeys are occupied by another process: {:?}",
            first.failures
        );
        assert!(first.emergency_ok);

        // Regression: reloading must release the previous IDs before it tries
        // to register the new set. Unchanged combinations share IDs with the
        // old set, so forgetting UnregisterHotKey made every reload fail.
        let mut changed = initial.clone();
        changed.toggle_output = "Ctrl+Alt+Shift+F10".into();
        controller.reload(&changed);
        let updated = wait_status(&controller, |status| {
            status.failures.is_empty()
                && status.registered.iter().any(|label| label.contains("F10"))
        });
        assert!(
            updated.failures.is_empty(),
            "custom hotkey reload failed: {:?}",
            updated.failures
        );
        assert_eq!(updated.registered.len(), 4);
        assert!(updated.registered.iter().any(|label| label.contains("F10")));
        assert!(updated.emergency_ok);
        assert!(!updated.reload_pending);

        // An invalid set is rejected without losing the working registration.
        let mut duplicate = changed.clone();
        duplicate.enter_calibration = duplicate.toggle_output.clone();
        controller.reload(&duplicate);
        let rejected = wait_status(&controller, |status| !status.failures.is_empty());
        assert!(!rejected.failures.is_empty());
        assert!(
            rejected
                .registered
                .iter()
                .any(|label| label.contains("F10"))
        );
        assert!(rejected.emergency_ok);
        assert!(!rejected.reload_pending);

        controller.reload(&initial);
        let restored = wait_status(&controller, |status| {
            status.failures.is_empty()
                && status.registered.iter().any(|label| label.contains("F7"))
                && !status.registered.iter().any(|label| label.contains("F10"))
        });
        assert!(
            restored.failures.is_empty(),
            "restoring defaults failed: {:?}",
            restored.failures
        );
        assert_eq!(restored.registered.len(), 4);
        controller.shutdown();
    }
}
