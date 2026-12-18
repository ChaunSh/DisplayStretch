//! Virtual Display Driver (VDD) bridge and elevated helper.
//!
//! # Upstream protocol (default, `VddProtocol::Upstream`)
//!
//! Researched against the official `VirtualDrivers/Virtual-Display-Driver`
//! sources (`Virtual Display Driver (HDR)/MttVDD/Driver.cpp`, releases 24.12.24,
//! 25.7.23 and the current master):
//!
//! * control pipe: `\\.\pipe\MTTVirtualDisplayPipe` (message mode, duplex,
//!   server loop creates one instance, reads one command, then disconnects);
//! * settings file: `C:\VirtualDisplayDriver\vdd_settings.xml` (UTF-8 XML);
//! * commands are UTF-16LE, **without** a trailing NUL, at most 126 UTF-16
//!   units (`wchar_t buffer[128]`, the driver reads 126 and appends NUL);
//! * every command uses a fresh pipe connection;
//! * `PING` -> driver writes the ASCII bytes `PONG` (the write is followed
//!   immediately by `DisconnectNamedPipe`, so the reply is best-effort);
//! * `RELOAD_DRIVER` -> reinitialises the adapter;
//! * `SETDISPLAYCOUNT <n>` -> the driver writes `<monitors><count>` itself and
//!   reloads;
//! * `SETGPU "<friendlyname>"` -> the driver writes `<gpu><friendlyname>` itself
//!   (it strips the first and last character after `SETGPU `, hence the quotes)
//!   and reloads. Friendly names longer than 117 UTF-16 units do not fit the
//!   driver's 128 `wchar_t` buffer, so the helper skips `SETGPU` in that case
//!   and relies on the XML it wrote directly.
//!
//! The XML loader in the driver (`loadSettings`) reads the **local name** of
//! every text node: `<count>`, `<friendlyname>`, `<width>`, `<height>`,
//! `<refresh_rate>` and `<g_refresh_rate>`. Global refresh rates are expanded
//! for every resolution, and the driver's `SetMonitorModes` keeps the first
//! 100 distinct modes. The helper therefore replaces `<resolutions>` with the
//! single requested mode (so it is the first mode the driver builds), leaves
//! `<global>` alone, and validates the resulting document by simulating that
//! loader before writing anything.
//!
//! ## Source-derived caveats (not bugs in this module)
//!
//! * In the upstream sources reviewed, `ReloadDriver()` calls
//!   `InitAdapter()`, which does **not** call `loadSettings()` again. Count,
//!   GPU and mode-list changes are read from the XML at device add time. The
//!   pipe commands update the XML and re-initialise the adapter with the
//!   already-loaded in-memory values. Depending on the installed build, a
//!   device restart (`Root\MttVDD`) may be required before new XML values take
//!   effect. This module persists the XML and issues the upstream commands,
//!   then the **elevated helper** makes a best-effort device restart
//!   (`Get-PnpDevice` for a present `Root\MttVDD` device followed by
//!   `pnputil /restart-device <InstanceId>`, 30 s budget). If PowerShell or the
//!   device is unavailable, the restart is logged and reported in the result
//!   note but never turns a successful apply into a failure. `disable_display`
//!   never elevates or restarts the device.
//! * `loadSettings()` turns `<count>0</count>` into `1` ("Monitor Count is not
//!   valid"). `SETDISPLAYCOUNT 0` may therefore not actually remove displays.
//!   `disable_display` still sends the documented command, because that is the
//!   only disable mechanism upstream exposes.
//! * The companion Virtual Driver Control app never sends `RELOAD_DRIVER`
//!   (upstream issue #351 reports an access violation in `ReloadDriver`); it
//!   relies on `SETDISPLAYCOUNT`/`SETGPU` happening to trigger the reload.
//!   This module follows the project brief and sends `RELOAD_DRIVER` after
//!   those commands. Keeping the three commands is centralised in
//!   [`VddProtocol::enable_commands`] / [`VddProtocol::disable_commands`] so a
//!   future change is a one-line edit.
//!
//! # Legacy colon variant (`VddProtocol::LegacyColon`)
//!
//! The project brief mentions an older variant that accepts colon commands
//! (`DISPLAY_COUNT:0`, `DISPLAY_COUNT:1`) together with `RELOAD_DRIVER`.
//! Upstream never implemented those tokens. The compatibility command set is
//! isolated in [`VddProtocol::enable_commands`] / [`VddProtocol::disable_commands`]
//! and uses the *same* pipe name and UTF-16LE transport as upstream (the only
//! transport we can justify from research). It has **not** been tested against
//! any real legacy driver. Select it with the environment variable
//! `DISPLAYSTRETCH_VDD_PROTOCOL=legacy` or by calling
//! [`enable_display_with_protocol`] / [`disable_display_with_protocol`].
//!
//! # Elevation model
//!
//! The normal app process stays unelevated. `enable_display` probes first and
//! then runs the **same executable** with `ShellExecuteExW(verb = "runas")` and
//! `--vdd-helper ...`; no admin manifest is needed. Helper arguments are plain
//! ASCII: numbers, `--vdd-protocol`, the GPU friendly name hex-encoded from
//! UTF-8 (`--vdd-gpu-hex`) and an optional result-file path hex-encoded from
//! UTF-8 (`--vdd-result-hex`). `ShellExecuteExW` is given `lpFile` and
//! `lpParameters` directly (no shell, no command string the user could
//! influence), so there is no shell-injection surface. The helper re-validates
//! everything and refuses to run unless its token is elevated.
//!
//! The elevated helper writes a short human-readable result (Chinese error
//! text) to the temp result file named by `--vdd-result-hex`; the unelevated
//! caller reads it after the helper exits so that details survive even though
//! the helper console window is hidden. Only names matching
//! `%TEMP%\displaystretch-vdd-*.txt` are accepted for that file.
//!
//! Only `apply` performs the best-effort device restart (after the XML write
//! and pipe commands have succeeded). `disable_display` sends `SETDISPLAYCOUNT
//! 0` directly over the pipe without any UAC prompt and returns `Ok` only when
//! the driver handled the command (or when no VDD driver is installed at all).
//!
//! `main` must call [`run_helper_from_args`] before creating any UI/engine.
//!
//! # Helper command line
//!
//! ```text
//! displaystretch.exe --vdd-helper apply   --vdd-width 7680 --vdd-height 720
//!                    --vdd-refresh 60 --vdd-gpu-hex <utf8-hex>
//!                    [--vdd-protocol upstream|legacy|auto] [--vdd-result-hex <hex>]
//! displaystretch.exe --vdd-helper disable [--vdd-protocol ...] [--vdd-result-hex <hex>]
//! displaystretch.exe --vdd-helper probe   [--vdd-result-hex <hex>]
//! ```
//!
//! # Exit codes
//!
//! `0` OK, `1` unexpected helper failure, `2` invalid arguments, `3` helper not
//! elevated, `4` configuration file error, `5` control-pipe error, `6` helper
//! probe found VDD not ready.
//!
//! # What `probe()` does and does not do
//!
//! `probe()` checks (a) the config file, (b) the pipe with a short `PING`
//! round trip, and (c) driver presence through the display class registry
//! keys, the root-enumerated `Root\MttVDD` device, the UMDF driver file and
//! the `MttVDD` service key. It never elevates and never prompts for UAC.
//! `display_present` is left `false`: the engine fills it from display
//! topology enumeration, which is deliberately not performed here.

use std::ffi::{OsStr, c_void};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND,
    ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, ERROR_SUCCESS, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, HWND, WAIT_FAILED, WAIT_TIMEOUT,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_MULTI_SZ, REG_SZ, REG_VALUE_TYPE,
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{PCWSTR, PWSTR};

use crate::model::VddStatus;

/// `ReadFile` / `WriteFile` are only re-exported by windows 0.62 behind the
/// `Win32_System_IO` cargo feature (their last parameter is `OVERLAPPED`).
/// That feature is not in this crate's dependency list, so declare the two
/// kernel32 entry points directly with an opaque (always-null) overlapped
/// pointer. This is the same ABI as the generated bindings and does not
/// require touching `Cargo.toml`. If `Win32_System_IO` is ever added, these
/// can be replaced by `windows::Win32::Storage::FileSystem::{ReadFile, WriteFile}`.
mod raw_io {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn ReadFile(
            hfile: *mut c_void,
            lpbuffer: *mut c_void,
            nnumberofbytestoread: u32,
            lpnumberofbytesread: *mut u32,
            lpoverlapped: *mut c_void,
        ) -> i32;
        pub fn WriteFile(
            hfile: *mut c_void,
            lpbuffer: *const c_void,
            nnumberofbytestowrite: u32,
            lpnumberofbyteswritten: *mut u32,
            lpoverlapped: *mut c_void,
        ) -> i32;
    }
}

// ---------------------------------------------------------------------------
// Public constants
// ---------------------------------------------------------------------------

/// Named pipe exposed by the upstream Virtual Display Driver.
pub const VDD_PIPE_NAME: &str = r"\\.\pipe\MTTVirtualDisplayPipe";
/// Directory of the upstream VDD configuration (created by the driver installer).
pub const VDD_CONFIG_DIR: &str = r"C:\VirtualDisplayDriver";
/// File name of the upstream VDD configuration.
pub const VDD_CONFIG_FILE: &str = "vdd_settings.xml";
/// Full path of the upstream VDD configuration.
pub const VDD_CONFIG_PATH: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";

/// Environment variable selecting the command dialect: `legacy` (or `colon` /
/// `legacy_colon`) switches to [`VddProtocol::LegacyColon`]; anything else
/// (including unset) keeps the upstream protocol.
pub const VDD_PROTOCOL_ENV: &str = "DISPLAYSTRETCH_VDD_PROTOCOL";

/// Marker argument that turns this executable into the elevated helper.
pub const VDD_HELPER_FLAG: &str = "--vdd-helper";

/// Helper exit code: success.
pub const HELPER_EXIT_OK: i32 = 0;
/// Helper exit code: unexpected internal failure.
pub const HELPER_EXIT_FAILED: i32 = 1;
/// Helper exit code: invalid arguments / request validation failed.
pub const HELPER_EXIT_INVALID_ARGS: i32 = 2;
/// Helper exit code: the helper token is not elevated.
pub const HELPER_EXIT_NOT_ELEVATED: i32 = 3;
/// Helper exit code: configuration directory/file/XML error.
pub const HELPER_EXIT_CONFIG: i32 = 4;
/// Helper exit code: the VDD control pipe is unreachable or a command failed.
pub const HELPER_EXIT_PIPE: i32 = 5;
/// Helper exit code: `--vdd-helper probe` found VDD not ready.
pub const HELPER_EXIT_NOT_READY: i32 = 6;

/// Maximum number of UTF-16 code units the driver reads from one command
/// (`wchar_t buffer[128]`, `ReadFile(..., sizeof(buffer) - sizeof(wchar_t), ...)`).
pub const MAX_PIPE_COMMAND_UTF16_UNITS: usize = 126;
/// Prefix/suffix constraint for the optional helper result file in `%TEMP%`.
const RESULT_FILE_PREFIX: &str = "displaystretch-vdd-";
const RESULT_FILE_SUFFIX: &str = ".txt";

/// Width bounds enforced by [`validate_enable_request`].
pub const MIN_WIDTH: u32 = 640;
/// Width bounds enforced by [`validate_enable_request`].
pub const MAX_WIDTH: u32 = 7680;
/// Height bounds enforced by [`validate_enable_request`].
pub const MIN_HEIGHT: u32 = 360;
/// Height bounds enforced by [`validate_enable_request`].
pub const MAX_HEIGHT: u32 = 4320;
/// Refresh-rate bounds (Hz) enforced by [`validate_enable_request`].
pub const MIN_REFRESH_HZ: u32 = 30;
/// Refresh-rate bounds (Hz) enforced by [`validate_enable_request`].
pub const MAX_REFRESH_HZ: u32 = 240;
/// Maximum GPU friendly-name length in Unicode scalar values.
pub const MAX_GPU_NAME_CHARS: usize = 200;
/// Maximum pixel count for a requested mode (8K UHD).
pub const MAX_PIXELS: u64 = 7680u64 * 4320u64;

pub const PING_COMMAND: &str = "PING";
pub const RELOAD_DRIVER_COMMAND: &str = "RELOAD_DRIVER";
/// Legacy colon-variant command enabling one virtual display.
pub const LEGACY_DISPLAY_COUNT_1: &str = "DISPLAY_COUNT:1";
/// Legacy colon-variant command disabling virtual displays.
pub const LEGACY_DISPLAY_COUNT_0: &str = "DISPLAY_COUNT:0";

const HELPER_ACTION_APPLY: &str = "apply";

const HELPER_USAGE: &str = "用法: displaystretch.exe --vdd-helper <apply|disable|probe> \
[--vdd-width N --vdd-height N --vdd-refresh N --vdd-gpu-hex HEX] \
[--vdd-protocol upstream|legacy|auto] [--vdd-result-hex HEX]";

// Timeouts. The upstream driver's count/GPU commands reinitialise the adapter
// synchronously in its pipe handler; the official Control app allows 45 s for
// such a command and calls it "2-8 s" typically. We allow 15 s per command and
// 90 s for the whole elevated helper (with pnputil device-restart recovery if
// a pipe reload stalls after XML is already written).
const PROBE_CONNECT_WINDOW: Duration = Duration::from_millis(400);
const PROBE_TOTAL_TIMEOUT: Duration = Duration::from_millis(700);
const COMMAND_CONNECT_WINDOW: Duration = Duration::from_millis(2_000);
const COMMAND_TOTAL_TIMEOUT: Duration = Duration::from_millis(15_000);
/// Short pause between reload-triggering commands (the official Control waits
/// 3 s; 750 ms is enough for the pipe handler to have fully disconnected and
/// keeps the whole helper comfortably below its wait budget).
const COMMAND_SETTLE_DELAY: Duration = Duration::from_millis(750);
/// How long `enable_display`/`disable_display` wait for the elevated helper.
pub const HELPER_WAIT_TIMEOUT_MS: u32 = 90_000;
/// Budget for the helper's best-effort `pnputil /restart-device` step.
const DEVICE_RESTART_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Request, validation, protocol
// ---------------------------------------------------------------------------

/// Requested virtual-display mode and the DXGI adapter that VDD should render
/// on. The struct layout is the public contract with the engine/UI; do not add
/// fields without updating its constructors.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VddEnableRequest {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    /// Exact DXGI adapter description (`DXGI_ADAPTER_DESC1::Description` /
    /// `DisplayInfo::adapter_name`), **not** a LUID, not a device path and not
    /// `default`.
    pub gpu_friendly_name: String,
}

/// Command dialect for the VDD control pipe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VddProtocol {
    /// Resolve from [`VDD_PROTOCOL_ENV`]; upstream when the variable is unset.
    #[default]
    Auto,
    /// Official upstream wide-char command set.
    Upstream,
    /// Isolated compatibility set for the older colon commands. Not verified
    /// against real hardware; see the module documentation.
    LegacyColon,
}

impl VddProtocol {
    /// Name used on the helper command line (`auto`, `upstream`, `legacy`).
    pub const fn wire_name(self) -> &'static str {
        match self {
            VddProtocol::Auto => "auto",
            VddProtocol::Upstream => "upstream",
            VddProtocol::LegacyColon => "legacy",
        }
    }

    /// Parse a helper argument / environment value. Returns `None` for unknown
    /// strings. `auto` and the empty string map to `Auto`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(VddProtocol::Auto),
            "upstream" | "official" => Some(VddProtocol::Upstream),
            "legacy" | "legacy_colon" | "legacy-colon" | "colon" => Some(VddProtocol::LegacyColon),
            _ => None,
        }
    }

    /// Resolve `Auto` (from the environment) to a concrete protocol.
    pub fn resolve(self) -> Self {
        match self {
            VddProtocol::Auto => match protocol_from_env() {
                VddProtocol::Auto => VddProtocol::Upstream,
                other => other,
            },
            other => other,
        }
    }

    /// Pipe commands for enabling the requested mode, in transmission order.
    /// Each command must be sent on its own connection.
    ///
    /// Upstream: `SETGPU "<name>"` (only if it fits the 128-`wchar_t` driver
    /// buffer), `SETDISPLAYCOUNT 1`, `RELOAD_DRIVER`.
    /// LegacyColon: `DISPLAY_COUNT:1`, `RELOAD_DRIVER`.
    pub fn enable_commands(self, request: &VddEnableRequest) -> Vec<String> {
        match self.resolve() {
            VddProtocol::Upstream => {
                let mut commands = Vec::with_capacity(3);
                if let Some(set_gpu) = set_gpu_command_for_pipe(&request.gpu_friendly_name) {
                    commands.push(set_gpu);
                }
                commands.push(set_display_count_command(1));
                commands.push(RELOAD_DRIVER_COMMAND.to_string());
                commands
            }
            VddProtocol::LegacyColon => vec![
                LEGACY_DISPLAY_COUNT_1.to_string(),
                RELOAD_DRIVER_COMMAND.to_string(),
            ],
            VddProtocol::Auto => unreachable!("resolve() never returns Auto"),
        }
    }

    /// Pipe commands for turning the virtual display count off, in
    /// transmission order. Upstream: `SETDISPLAYCOUNT 0`, `RELOAD_DRIVER`.
    /// LegacyColon: `DISPLAY_COUNT:0`, `RELOAD_DRIVER`.
    pub fn disable_commands(self) -> Vec<String> {
        match self.resolve() {
            VddProtocol::Upstream => vec![
                set_display_count_command(0),
                RELOAD_DRIVER_COMMAND.to_string(),
            ],
            VddProtocol::LegacyColon => vec![
                LEGACY_DISPLAY_COUNT_0.to_string(),
                RELOAD_DRIVER_COMMAND.to_string(),
            ],
            VddProtocol::Auto => unreachable!("resolve() never returns Auto"),
        }
    }
}

/// Protocol selected by [`VDD_PROTOCOL_ENV`]. Unknown values fall back to
/// `Auto` with a warning (they never silently select the legacy dialect).
pub fn protocol_from_env() -> VddProtocol {
    match std::env::var(VDD_PROTOCOL_ENV) {
        Ok(value) => match VddProtocol::parse(&value) {
            Some(VddProtocol::LegacyColon) => VddProtocol::LegacyColon,
            Some(_) => VddProtocol::Auto,
            None => {
                log::warn!(
                    "VDD: 未知的 {VDD_PROTOCOL_ENV}={value:?}，使用上游协议（可选：upstream / legacy）"
                );
                VddProtocol::Auto
            }
        },
        Err(_) => VddProtocol::Auto,
    }
}

/// The concrete protocol used when the caller does not pass one explicitly.
pub fn effective_protocol() -> VddProtocol {
    VddProtocol::Auto.resolve()
}

/// Validate a [`VddEnableRequest`]. Error strings are user-facing Chinese.
///
/// Rules: width 640..=7680 and a multiple of 8; height 360..=4320 and a
/// multiple of 8; width*height <= 7680*4320; refresh 30..=240 Hz; GPU name
/// non-empty, no control characters, at most 200 chars, and not `default`
/// (VDD's magic "pick something" value — we pass an exact DXGI adapter name).
pub fn validate_enable_request(request: &VddEnableRequest) -> std::result::Result<(), String> {
    let (w, h, r) = (request.width, request.height, request.refresh_hz);
    if !(MIN_WIDTH..=MAX_WIDTH).contains(&w) {
        return Err(format!(
            "宽度必须在 {MIN_WIDTH}..={MAX_WIDTH} 之间（当前 {w}）。"
        ));
    }
    if w % 8 != 0 {
        return Err(format!("宽度必须是 8 的倍数（当前 {w}）。"));
    }
    if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&h) {
        return Err(format!(
            "高度必须在 {MIN_HEIGHT}..={MAX_HEIGHT} 之间（当前 {h}）。"
        ));
    }
    if h % 8 != 0 {
        return Err(format!("高度必须是 8 的倍数（当前 {h}）。"));
    }
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_PIXELS {
        return Err(format!(
            "分辨率 {w}×{h} 的像素数 {pixels} 超过上限 {MAX_PIXELS}。"
        ));
    }
    if !(MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(&r) {
        return Err(format!(
            "刷新率必须在 {MIN_REFRESH_HZ}..={MAX_REFRESH_HZ} Hz 之间（当前 {r}）。"
        ));
    }
    let name = &request.gpu_friendly_name;
    if name.trim().is_empty() {
        return Err("GPU 名称不能为空；请传入目标 DXGI 适配器的确切 FriendlyName。".into());
    }
    let char_count = name.chars().count();
    if char_count > MAX_GPU_NAME_CHARS {
        return Err(format!(
            "GPU 名称过长（{char_count} 个字符，最多 {MAX_GPU_NAME_CHARS} 个）。"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("GPU 名称包含换行或其他控制字符。".into());
    }
    if name.trim().eq_ignore_ascii_case("default") {
        return Err(
            "GPU 名称不能是 \"default\"；请传入目标 DXGI 适配器的确切 FriendlyName。".into(),
        );
    }
    Ok(())
}

/// `SETGPU "<name>"` for the upstream pipe. Returns `None` when the command
/// would not fit the driver's 128-`wchar_t` read buffer (the driver would
/// silently truncate it, so it must not be sent at all).
pub fn set_gpu_command_for_pipe(gpu_friendly_name: &str) -> Option<String> {
    let command = format!("SETGPU \"{gpu_friendly_name}\"");
    (command.encode_utf16().count() <= MAX_PIPE_COMMAND_UTF16_UNITS).then_some(command)
}

/// `SETDISPLAYCOUNT <count>` for the upstream pipe.
pub fn set_display_count_command(count: u32) -> String {
    format!("SETDISPLAYCOUNT {count}")
}

// ---------------------------------------------------------------------------
// probe(): pipe PING + config file + driver presence (no elevation)
// ---------------------------------------------------------------------------

/// Probe VDD without elevating or prompting. Cheap (registry + file metadata +
/// a short `PING`), safe to call from a background thread, never panics on an
/// absent driver. `display_present` is left `false` for the engine to fill.
pub fn probe() -> VddStatus {
    let config_present = Path::new(VDD_CONFIG_PATH).is_file();
    let ping = ping_pipe_on(VDD_PIPE_NAME);
    let pipe_reachable = ping.reachable;
    // A responsive pipe proves an installed, running VDD even if the
    // registry/file heuristics miss a renamed fork.
    let installed = pipe_reachable || detect_driver_installed();

    let detail = if installed && pipe_reachable && config_present {
        if ping.pong {
            "VDD 控制管道可用（PING 收到 PONG），配置文件存在。".to_string()
        } else {
            "VDD 控制管道可用（PING 已被处理），配置文件存在。".to_string()
        }
    } else if installed && pipe_reachable {
        format!("VDD 控制管道可用，但缺少配置文件 {VDD_CONFIG_PATH}。")
    } else if installed && config_present {
        format!(
            "已检测到 VDD 驱动，但控制管道 {VDD_PIPE_NAME} 不可达（驱动可能已停止或尚未加载）。"
        )
    } else if installed {
        format!(
            "已检测到 VDD 驱动，但控制管道 {VDD_PIPE_NAME} 不可达，且缺少配置文件 {VDD_CONFIG_PATH}。"
        )
    } else {
        format!(
            "未检测到 Virtual Display Driver (MttVDD) 驱动或控制管道 {VDD_PIPE_NAME}。请先安装并启用上游 VDD。"
        )
    };

    VddStatus {
        installed,
        pipe_reachable,
        config_present,
        config_path: VDD_CONFIG_PATH.to_string(),
        pipe_name: VDD_PIPE_NAME.to_string(),
        detail,
        display_present: false,
        probe_error: ping.error,
    }
}

/// Whether `C:\VirtualDisplayDriver` exists (used by the UI's "open config
/// directory" affordance). Does not require elevation.
pub fn config_dir_exists() -> bool {
    Path::new(VDD_CONFIG_DIR).is_dir()
}

/// True when the current process token is an elevated (UAC-elevated) admin
/// token. A standard user's split token reports `false`; the helper requires
/// `true`.
pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// Best-effort driver-presence detection. True when any of these is found:
/// the UMDF driver DLL, the `MttVDD` service key, a display class entry whose
/// identity names upstream VDD/MikeTheTech, or a root-enumerated display
/// device with the same identity. Deliberately does **not** match generic
/// "Virtual Display Adapter" strings, because unrelated products (Parsec,
/// GameViewer, …) use them and speak different protocols.
fn detect_driver_installed() -> bool {
    if umdf_driver_file_present() {
        return true;
    }
    if let Some(service) = registry_key_path_open(r"SYSTEM\CurrentControlSet\Services\MttVDD") {
        let _ = unsafe { RegCloseKey(service) };
        return true;
    }

    // Display class instances: HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-...}\NNNN
    const DISPLAY_CLASS_KEY: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    if let Some(class) = registry_key_path_open(DISPLAY_CLASS_KEY) {
        let mut found = false;
        for subkey in reg_enum_subkeys(class) {
            let Some(key) = reg_open_subkey(class, &subkey) else {
                continue;
            };
            for value_name in ["DriverDesc", "ProviderName", "MatchingDeviceId", "InfPath"] {
                if reg_query_sz(key, value_name).is_some_and(|v| is_vdd_identity(&v)) {
                    found = true;
                    break;
                }
            }
            let _ = unsafe { RegCloseKey(key) };
            if found {
                break;
            }
        }
        let _ = unsafe { RegCloseKey(class) };
        if found {
            return true;
        }
    }

    // Root-enumerated devices, e.g. HKLM\SYSTEM\CurrentControlSet\Enum\Root\DISPLAY\0000
    if let Some(root) = registry_key_path_open(r"SYSTEM\CurrentControlSet\Enum\Root") {
        let mut found = false;
        for top in reg_enum_subkeys(root) {
            if !top.eq_ignore_ascii_case("DISPLAY") && !is_vdd_identity(&top) {
                continue;
            }
            let Some(top_key) = reg_open_subkey(root, &top) else {
                continue;
            };
            for instance in reg_enum_subkeys(top_key) {
                let Some(inst_key) = reg_open_subkey(top_key, &instance) else {
                    continue;
                };
                let hardware_ids = reg_query_multi_sz(inst_key, "HardwareID");
                let desc = reg_query_sz(inst_key, "DeviceDesc").unwrap_or_default();
                let manufacturer = reg_query_sz(inst_key, "Mfg").unwrap_or_default();
                let _ = unsafe { RegCloseKey(inst_key) };
                if hardware_ids.iter().any(|s| is_vdd_identity(s))
                    || is_vdd_identity(&desc)
                    || is_vdd_identity(&manufacturer)
                {
                    found = true;
                    break;
                }
            }
            let _ = unsafe { RegCloseKey(top_key) };
            if found {
                break;
            }
        }
        let _ = unsafe { RegCloseKey(root) };
        if found {
            return true;
        }
    }
    false
}

fn is_vdd_identity(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.contains("mttvdd") || lower.contains("mikethetech") {
        return true;
    }
    // DeviceDesc is often `@oemNN.inf,%devicename%;Virtual Display Driver`.
    let leaf = lower.rsplit(';').next().unwrap_or("").trim();
    matches!(
        leaf,
        "virtual display driver" | "virtual display driver (hdr)" | "virtualdisplaydriver"
    )
}

fn umdf_driver_file_present() -> bool {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32")
        .join("drivers")
        .join("UMDF")
        .join("MttVDD.dll")
        .is_file()
}

// ---------------------------------------------------------------------------
// XML editing
// ---------------------------------------------------------------------------

/// The containers this module owns. Other sections, comments, whitespace and
/// the XML declaration outside these containers are preserved byte-for-byte
/// (comments *inside* the three managed containers are replaced together with
/// their content).
const TARGET_SECTIONS: [&str; 3] = ["monitors", "gpu", "resolutions"];

#[derive(Debug, Clone)]
struct ContainerSpan {
    name: &'static str,
    whole_start: usize,
    whole_end: usize,
    content_start: usize,
    content_end: usize,
    self_closed: bool,
}

struct Layout {
    root_close_start: usize,
    containers: Vec<ContainerSpan>,
}

fn target_section_name(local: &str) -> Option<&'static str> {
    TARGET_SECTIONS.iter().copied().find(|s| *s == local)
}

fn local_name_of_start(event: &quick_xml::events::BytesStart<'_>) -> String {
    String::from_utf8_lossy(event.name().local_name().as_ref()).into_owned()
}

fn local_name_of_end(event: &quick_xml::events::BytesEnd<'_>) -> String {
    String::from_utf8_lossy(event.name().local_name().as_ref()).into_owned()
}

/// Walk the raw XML with byte positions, recording only the depth-1 children
/// of `<vdd_settings>` that this module may rewrite. Also validates basic
/// well-formedness / root element presence.
fn scan_layout(xml: &str) -> std::result::Result<Layout, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<String> = Vec::new();
    let mut root_started = false;
    let mut root_closed = false;
    let mut root_close_start = 0usize;
    let mut containers: Vec<ContainerSpan> = Vec::new();
    // (section name, whole-element start, content start) for open depth-1 targets.
    let mut open_children: Vec<(&'static str, usize, usize)> = Vec::new();

    loop {
        let before = reader.buffer_position() as usize;
        let event = reader
            .read_event()
            .map_err(|e| format!("XML 解析失败（字节偏移 {}）：{e}", reader.buffer_position()))?;
        let after = reader.buffer_position() as usize;
        match event {
            Event::Start(ref e) => {
                let name = local_name_of_start(e);
                if stack.is_empty() {
                    if root_started || name != "vdd_settings" {
                        return Err(format!(
                            "XML 根元素必须是 <vdd_settings>，实际是 <{name}>。"
                        ));
                    }
                    root_started = true;
                } else if stack.len() == 1 {
                    if let Some(section) = target_section_name(&name) {
                        open_children.push((section, before, after));
                    }
                }
                stack.push(name);
            }
            Event::End(ref e) => {
                let name = local_name_of_end(e);
                let Some(opened) = stack.pop() else {
                    return Err(format!("XML 结构错误：多余的 </{name}>。"));
                };
                if opened != name {
                    return Err(format!("XML 结构错误：<{opened}> 与 </{name}> 不匹配。"));
                }
                if stack.is_empty() {
                    root_closed = true;
                    root_close_start = before;
                } else if stack.len() == 1 {
                    if let Some((section, whole_start, content_start)) =
                        open_children.last().copied()
                    {
                        if section == name {
                            open_children.pop();
                            containers.push(ContainerSpan {
                                name: section,
                                whole_start,
                                whole_end: after,
                                content_start,
                                content_end: before,
                                self_closed: false,
                            });
                        }
                    }
                }
            }
            Event::Empty(ref e) => {
                let name = local_name_of_start(e);
                if stack.is_empty() {
                    return Err("XML 根元素 <vdd_settings/> 是自闭合的，无法安全写入配置。".into());
                } else if stack.len() == 1 {
                    if let Some(section) = target_section_name(&name) {
                        containers.push(ContainerSpan {
                            name: section,
                            whole_start: before,
                            whole_end: after,
                            content_start: after,
                            content_end: before,
                            self_closed: true,
                        });
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !root_started {
        return Err("XML 缺少 <vdd_settings> 根元素。".into());
    }
    if !root_closed {
        return Err("XML 缺少 </vdd_settings> 结束标签。".into());
    }
    if !stack.is_empty() {
        return Err("XML 存在未闭合的元素。".into());
    }
    Ok(Layout {
        root_close_start,
        containers,
    })
}

#[derive(Clone, Copy)]
enum ConfigMode<'a> {
    Enable(&'a VddEnableRequest),
    Disable,
}

fn escape_text(text: &str) -> String {
    quick_xml::escape::escape(text).into_owned()
}

/// Indentation (spaces/tabs before `pos` on its line) if the tag starts a line;
/// otherwise the supplied fallback indentation.
fn indent_at(xml: &str, pos: usize, fallback: &str) -> String {
    let line_start = xml[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let prefix = &xml[line_start..pos];
    if prefix.chars().all(|c| c == ' ' || c == '\t') {
        prefix.to_string()
    } else {
        fallback.to_string()
    }
}

/// Generated inner XML for a managed container. `base` is the indentation of
/// the container's own start tag; `nl` is the document's newline convention.
fn build_inner(name: &str, mode: ConfigMode<'_>, base: &str, nl: &str) -> String {
    let child = format!("{base}    ");
    match name {
        "monitors" => {
            let count = match mode {
                ConfigMode::Enable(_) => 1,
                ConfigMode::Disable => 0,
            };
            format!("{nl}{child}<count>{count}</count>{nl}{base}")
        }
        "gpu" => match mode {
            ConfigMode::Enable(request) => format!(
                "{nl}{child}<friendlyname>{}</friendlyname>{nl}{base}",
                escape_text(&request.gpu_friendly_name)
            ),
            ConfigMode::Disable => String::new(),
        },
        "resolutions" => match mode {
            ConfigMode::Enable(request) => {
                let grandchild = format!("{child}    ");
                format!(
                    "{nl}{child}<resolution>{nl}{grandchild}<width>{}</width>{nl}{grandchild}<height>{}</height>{nl}{grandchild}<refresh_rate>{}</refresh_rate>{nl}{child}</resolution>{nl}{base}",
                    request.width, request.height, request.refresh_hz
                )
            }
            ConfigMode::Disable => String::new(),
        },
        _ => String::new(),
    }
}

/// Rewrite the managed sections of `xml` (in memory, formatting-preserving)
/// and apply the edits from the back so earlier byte offsets stay valid.
fn transform_config(xml: &str, mode: ConfigMode<'_>) -> std::result::Result<String, String> {
    let layout = scan_layout(xml)?;
    let nl = if xml.contains("\r\n") { "\r\n" } else { "\n" };
    let enable = matches!(mode, ConfigMode::Enable(_));
    let mut present = [false; 3];
    // (start, end, replacement); zero-length ranges are insertions.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();

    for (index, section) in TARGET_SECTIONS.iter().copied().enumerate() {
        let needed = enable || section == "monitors";
        if !needed {
            continue;
        }
        let matching: Vec<&ContainerSpan> = layout
            .containers
            .iter()
            .filter(|c| c.name == section)
            .collect();
        if matching.is_empty() {
            if section == "monitors" && !enable {
                return Err("配置缺少 <monitors> 节点，无法关闭虚拟显示器。".into());
            }
            continue; // missing enable sections are inserted before </vdd_settings>
        }
        present[index] = true;
        let first = matching[0];
        let base = indent_at(xml, first.whole_start, "    ");
        let inner = build_inner(section, mode, &base, nl);
        if first.self_closed {
            edits.push((
                first.whole_start,
                first.whole_end,
                format!("<{section}>{inner}</{section}>"),
            ));
        } else {
            edits.push((first.content_start, first.content_end, inner));
        }
        // Duplicate containers would also be read by the driver's unscoped
        // loader; drop every copy after the first.
        for duplicate in matching.iter().skip(1) {
            edits.push((duplicate.whole_start, duplicate.whole_end, String::new()));
        }
    }

    let missing: Vec<&'static str> = TARGET_SECTIONS
        .iter()
        .copied()
        .enumerate()
        .filter(|(index, section)| {
            enable && !present[*index] && !layout.containers.iter().any(|c| c.name == *section)
        })
        .map(|(_, section)| section)
        .collect();

    if !missing.is_empty() {
        let close = layout.root_close_start;
        let line_start = xml[..close].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let prefix = &xml[line_start..close];
        if prefix.chars().all(|c| c == ' ' || c == '\t') {
            // Closing tag owns its line: insert complete lines before that line.
            let root_indent = prefix.to_string();
            let child_indent = format!("{root_indent}    ");
            let mut insertion = String::new();
            for section in missing {
                let inner = build_inner(
                    section,
                    ConfigMode::Enable(enable_request(mode)),
                    &child_indent,
                    nl,
                );
                insertion.push_str(&format!("{child_indent}<{section}>{inner}</{section}>{nl}"));
            }
            edits.push((line_start, line_start, insertion));
        } else {
            // Inline/compact document: insert right before the closing tag.
            let child_indent = "    ";
            let mut insertion = nl.to_string();
            for section in missing {
                let inner = build_inner(
                    section,
                    ConfigMode::Enable(enable_request(mode)),
                    child_indent,
                    nl,
                );
                insertion.push_str(&format!("{child_indent}<{section}>{inner}</{section}>{nl}"));
            }
            edits.push((close, close, insertion));
        }
    }

    edits.sort_by_key(|(start, _, _)| *start);
    for pair in edits.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err("内部错误：XML 改写区间重叠。".into());
        }
    }
    let mut out = String::with_capacity(xml.len() + 512);
    let mut cursor = 0usize;
    for (start, end, replacement) in edits {
        if start < cursor || end > xml.len() || start > end {
            return Err("内部错误：XML 改写区间无效。".into());
        }
        out.push_str(&xml[cursor..start]);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(&xml[cursor..]);
    Ok(out)
}

/// Only called with `ConfigMode::Enable`; panics otherwise.
fn enable_request<'a>(mode: ConfigMode<'a>) -> &'a VddEnableRequest {
    match mode {
        ConfigMode::Enable(request) => request,
        ConfigMode::Disable => panic!("enable request requested for disable mode"),
    }
}

/// Result of simulating the upstream `loadSettings()` text handling. Kept
/// separate from the raw event scan so validation can prove that the document
/// the driver will read actually describes the requested mode.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct EffectiveConfig {
    count: Option<i64>,
    friendlyname: Option<String>,
    direct: Vec<(u32, u32, u32)>,
    pairs: Vec<(u32, u32)>,
    global_rates: Vec<u32>,
}

struct EffectiveBuilder {
    cfg: EffectiveConfig,
    width: Option<String>,
    height: Option<String>,
}

fn semantic_leaf(name: &str) -> bool {
    matches!(
        name,
        "count" | "friendlyname" | "width" | "height" | "refresh_rate" | "g_refresh_rate"
    )
}

impl EffectiveBuilder {
    fn parse_u32(name: &str, text: &str) -> std::result::Result<u32, String> {
        text.trim()
            .parse::<u32>()
            .map_err(|_| format!("配置项 <{name}> 的值 {text:?} 不是有效的非负整数。"))
    }

    fn feed(&mut self, name: &str, text: &str) -> std::result::Result<(), String> {
        match name {
            "count" => {
                self.cfg.count = Some(
                    text.trim()
                        .parse::<i64>()
                        .map_err(|_| format!("配置项 <count> 的值 {text:?} 不是有效整数。"))?,
                );
            }
            "friendlyname" => self.cfg.friendlyname = Some(text.to_string()),
            "width" => self.width = Some(text.trim().to_string()),
            "height" => {
                self.height = Some(text.trim().to_string());
                let (Some(width), Some(height)) = (self.width.as_deref(), self.height.as_deref())
                else {
                    return Err("配置项 <height> 之前缺少 <width>，无法解析分辨率。".into());
                };
                let pair = (
                    Self::parse_u32("width", width)?,
                    Self::parse_u32("height", height)?,
                );
                if !self.cfg.pairs.contains(&pair) {
                    self.cfg.pairs.push(pair);
                }
            }
            "refresh_rate" => {
                let (Some(width), Some(height)) = (self.width.as_deref(), self.height.as_deref())
                else {
                    return Err("配置项 <refresh_rate> 之前缺少 <width>/<height>。".into());
                };
                let width = Self::parse_u32("width", width)?;
                let height = Self::parse_u32("height", height)?;
                let refresh = Self::parse_u32("refresh_rate", text)?;
                self.cfg.direct.push((width, height, refresh));
            }
            "g_refresh_rate" => {
                self.cfg
                    .global_rates
                    .push(Self::parse_u32("g_refresh_rate", text)?);
            }
            _ => {}
        }
        Ok(())
    }
}

/// Simulate the driver's XML text handling closely enough to validate the
/// modes it will build: `<count>` and `<friendlyname>` are unscoped last-wins
/// values; every `<refresh_rate>` text yields a direct mode from the latest
/// `<width>`/`<height>`; every `<g_refresh_rate>` is later expanded for each
/// distinct `(width,height)` pair.
fn parse_effective(xml: &str) -> std::result::Result<EffectiveConfig, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<String> = Vec::new();
    let mut builder = EffectiveBuilder {
        cfg: EffectiveConfig::default(),
        width: None,
        height: None,
    };
    // quick-xml 0.38 reports entity references as separate `GeneralRef`
    // events. Accumulate the textual content of each semantic leaf until its
    // closing tag before feeding the simulated driver text parser.
    let mut pending_leaf: Option<String> = None;
    let mut pending_text = String::new();
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("XML 解析失败（字节偏移 {}）：{e}", reader.buffer_position()))?;
        match event {
            Event::Start(ref e) => {
                let name = local_name_of_start(e);
                if semantic_leaf(&name) {
                    pending_leaf = Some(name.clone());
                    pending_text.clear();
                }
                stack.push(name);
            }
            Event::End(_) => {
                let Some(name) = stack.pop() else {
                    return Err("XML 结构错误：多余的结束标签。".into());
                };
                if pending_leaf.as_deref() == Some(name.as_str()) {
                    let leaf = pending_leaf.take().unwrap_or_default();
                    let mut text = String::new();
                    std::mem::swap(&mut text, &mut pending_text);
                    builder.feed(&leaf, &text)?;
                }
            }
            Event::Text(ref e) => {
                if pending_leaf.is_some() {
                    let raw = std::str::from_utf8(e.as_ref())
                        .map_err(|_| "XML 文本不是有效的 UTF-8。".to_string())?;
                    pending_text.push_str(raw);
                }
            }
            Event::CData(ref e) => {
                if pending_leaf.is_some() {
                    let raw = std::str::from_utf8(e.as_ref())
                        .map_err(|_| "XML CDATA 不是有效的 UTF-8。".to_string())?;
                    pending_text.push_str(raw);
                }
            }
            Event::GeneralRef(ref e) => {
                if pending_leaf.is_some() {
                    let name = e
                        .decode()
                        .map_err(|err| format!("XML 实体名称不是有效的 UTF-8：{err}"))?;
                    let resolved = match name.as_ref() {
                        "amp" => "&".to_string(),
                        "lt" => "<".to_string(),
                        "gt" => ">".to_string(),
                        "quot" => "\"".to_string(),
                        "apos" => "'".to_string(),
                        _ => {
                            let raw = format!("&{name};");
                            quick_xml::escape::unescape(&raw)
                                .map(|value| value.into_owned())
                                .unwrap_or(raw)
                        }
                    };
                    pending_text.push_str(&resolved);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("XML 存在未闭合的元素。".into());
    }
    Ok(builder.cfg)
}

fn validate_enabled_effective(
    cfg: &EffectiveConfig,
    request: &VddEnableRequest,
) -> std::result::Result<(), String> {
    if cfg.count != Some(1) {
        return Err(format!(
            "校验失败：驱动将读到的 <count> 为 {:?}，期望 1（文档中可能还有其他 <count> 文本）。",
            cfg.count
        ));
    }
    if cfg.friendlyname.as_deref() != Some(request.gpu_friendly_name.as_str()) {
        return Err(format!(
            "校验失败：驱动将读到的 <friendlyname> 为 {:?}，期望 {:?}（文档中可能还有其他 <friendlyname> 文本）。",
            cfg.friendlyname, request.gpu_friendly_name
        ));
    }
    let expected = [(request.width, request.height, request.refresh_hz)];
    if cfg.direct.as_slice() != expected {
        return Err(format!(
            "校验失败：驱动将直接读取到的模式为 {:?}，期望 {:?}（文档中可能还有其他 <width>/<height>/<refresh_rate> 文本）。",
            cfg.direct, expected
        ));
    }
    let expected_pair = [(request.width, request.height)];
    if cfg.pairs.as_slice() != expected_pair {
        return Err(format!(
            "校验失败：驱动解析到的分辨率集合为 {:?}，期望 {:?}。",
            cfg.pairs, expected_pair
        ));
    }
    Ok(())
}

fn validate_disabled_effective(cfg: &EffectiveConfig) -> std::result::Result<(), String> {
    if cfg.count != Some(0) {
        return Err(format!(
            "校验失败：驱动将读到的 <count> 为 {:?}，期望 0（文档中可能还有其他 <count> 文本）。",
            cfg.count
        ));
    }
    Ok(())
}

/// Rewrite `xml` so the upstream driver loads exactly the requested mode on
/// `<gpu><friendlyname>` and one display. Returns the new document (not
/// written anywhere) or a Chinese validation error. Exposed for dry-run/tests.
pub fn apply_enable_to_xml(
    xml: &str,
    request: &VddEnableRequest,
) -> std::result::Result<String, String> {
    validate_enable_request(request)?;
    let updated = transform_config(xml, ConfigMode::Enable(request))?;
    let cfg = parse_effective(&updated)?;
    validate_enabled_effective(&cfg, request)?;
    Ok(updated)
}

/// Rewrite `xml` so `<monitors><count>` is `0`, leaving GPU and resolutions
/// untouched. Returns the new document (not written anywhere).
pub fn apply_disable_to_xml(xml: &str) -> std::result::Result<String, String> {
    let updated = transform_config(xml, ConfigMode::Disable)?;
    let cfg = parse_effective(&updated)?;
    validate_disabled_effective(&cfg)?;
    Ok(updated)
}

/// Read-only check (no elevation needed): returns `true` when
/// `C:\VirtualDisplayDriver\vdd_settings.xml` already configures the requested
/// GPU `friendlyname` (case-insensitive). Returns `false` if the file cannot
/// be read/parsed or names a different GPU.
pub fn configured_gpu_matches(target_gpu_name: &str) -> bool {
    let want = target_gpu_name.trim();
    if want.is_empty() || want.eq_ignore_ascii_case("default") {
        return true;
    }
    let Ok(bytes) = fs::read(VDD_CONFIG_PATH) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(split_bom(&bytes)) else {
        return false;
    };
    let Ok(cfg) = parse_effective(text) else {
        return false;
    };
    cfg.friendlyname
        .as_deref()
        .map(str::trim)
        .is_some_and(|name| name.eq_ignore_ascii_case(want))
}

// ---------------------------------------------------------------------------
// Configuration file I/O: read, backup, atomic write, verify
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct AppliedConfig {
    /// Backup path, `Some` only when the file was actually rewritten.
    backup: Option<PathBuf>,
}

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

fn split_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&UTF8_BOM).unwrap_or(bytes)
}

fn apply_enable_config_file(path: &Path, request: &VddEnableRequest) -> Result<AppliedConfig> {
    let original_bytes = fs::read(path).with_context(|| {
        format!(
            "无法读取 VDD 配置文件 {}（请确认已安装上游 VDD，且助手拥有管理员权限）",
            path.display()
        )
    })?;
    let original = std::str::from_utf8(split_bom(&original_bytes))
        .map_err(|_| anyhow!("VDD 配置文件 {} 不是有效的 UTF-8 文本。", path.display()))?;
    let updated = apply_enable_to_xml(original, request)
        .map_err(|message| anyhow!("VDD 配置文件 {} 未通过校验：{message}", path.display()))?;
    if updated == original {
        return Ok(AppliedConfig { backup: None });
    }
    let backup = write_config_atomic(path, &original_bytes, &updated)?;
    Ok(AppliedConfig {
        backup: Some(backup),
    })
}

fn apply_disable_config_file(path: &Path) -> Result<AppliedConfig> {
    let original_bytes = fs::read(path).with_context(|| {
        format!(
            "无法读取 VDD 配置文件 {}（请确认已安装上游 VDD，且助手拥有管理员权限）",
            path.display()
        )
    })?;
    let original = std::str::from_utf8(split_bom(&original_bytes))
        .map_err(|_| anyhow!("VDD 配置文件 {} 不是有效的 UTF-8 文本。", path.display()))?;
    let updated = apply_disable_to_xml(original)
        .map_err(|message| anyhow!("VDD 配置文件 {} 未通过校验：{message}", path.display()))?;
    if updated == original {
        return Ok(AppliedConfig { backup: None });
    }
    let backup = write_config_atomic(path, &original_bytes, &updated)?;
    Ok(AppliedConfig {
        backup: Some(backup),
    })
}

/// Back up the current file bytes, write `new_text` to a temp file in the same
/// directory, flush it, rename it over the target, then re-read and compare.
/// Returns the backup path. The backup is created on every rewrite (only when
/// the contents actually change), so the file before each modification is
/// always recoverable.
fn write_config_atomic(path: &Path, original_bytes: &[u8], new_text: &str) -> Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("VDD 配置路径无效：{}", path.display()))?;
    if !parent.is_dir() {
        bail!(
            "VDD 配置目录不存在：{}。请先安装并启动上游 VDD。",
            parent.display()
        );
    }

    // 1) Timestamped backup, created new (never overwrites an older backup).
    let stamp = format_utc_timestamp(SystemTime::now());
    let mut backup_path = None;
    for suffix in 0u32..1000 {
        let name = if suffix == 0 {
            format!("{VDD_CONFIG_FILE}.bak-{stamp}")
        } else {
            format!("{VDD_CONFIG_FILE}.bak-{stamp}-{suffix}")
        };
        let candidate = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                if let Err(err) = file.write_all(original_bytes).and_then(|_| file.sync_all()) {
                    let _ = fs::remove_file(&candidate);
                    return Err(anyhow!(
                        "写入 VDD 配置备份 {} 失败：{err}",
                        candidate.display()
                    ));
                }
                backup_path = Some(candidate);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(anyhow!(
                    "创建 VDD 配置备份 {} 失败：{err}",
                    candidate.display()
                ));
            }
        }
    }
    let backup_path = backup_path.ok_or_else(|| {
        anyhow!(
            "无法在 {} 创建唯一的 VDD 配置备份文件名。",
            parent.display()
        )
    })?;

    // 2) Temp file in the same directory (same volume -> rename is atomic).
    let temp_path = parent.join(format!(
        ".{VDD_CONFIG_FILE}.tmp-{}-{}",
        std::process::id(),
        unique_nonce()
    ));
    let write_result = (|| -> Result<()> {
        let mut temp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .with_context(|| format!("无法创建临时文件 {}", temp_path.display()))?;
        temp.write_all(new_text.as_bytes())
            .with_context(|| format!("写入临时文件 {} 失败", temp_path.display()))?;
        temp.sync_all()
            .with_context(|| format!("刷新临时文件 {} 失败", temp_path.display()))?;
        drop(temp);
        fs::rename(&temp_path, path).with_context(|| {
            format!(
                "无法用临时文件替换 {}（文件可能被占用）；原始内容已备份到 {}",
                path.display(),
                backup_path.display()
            )
        })?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }

    // 3) Verify what is actually on disk.
    let on_disk = fs::read(path)
        .with_context(|| format!("写入后无法重新读取 VDD 配置文件 {}", path.display()))?;
    if on_disk != new_text.as_bytes() {
        bail!(
            "VDD 配置文件 {} 写入后校验失败（磁盘内容与预期不一致）；原始内容已备份到 {}。",
            path.display(),
            backup_path.display()
        );
    }
    Ok(backup_path)
}

/// `YYYYMMDD-HHMMSS` in UTC for backup names.
fn format_utc_timestamp(time: SystemTime) -> String {
    let unix = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    // Howard Hinnant's civil_from_days, days since 1970-01-01.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

// ---------------------------------------------------------------------------
// Named-pipe client (UTF-16LE, one command per connection, polled reads)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum PipeError {
    /// The pipe could not be opened. `win32` is `None` for a connect-window
    /// timeout (pipe busy); `Some(code)` for an OS error.
    Connect {
        win32: Option<u32>,
        message: String,
    },
    Timeout {
        stage: &'static str,
        elapsed_ms: u128,
    },
    Io(String),
}

impl std::fmt::Display for PipeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipeError::Connect { message, .. } => write!(f, "{message}"),
            PipeError::Timeout { stage, elapsed_ms } => {
                write!(
                    f,
                    "VDD 管道操作超时（阶段：{stage}，已等待 {elapsed_ms} 毫秒）"
                )
            }
            PipeError::Io(message) => write!(f, "{message}"),
        }
    }
}

fn win32_error_code(err: &windows::core::Error) -> u32 {
    (err.code().0 as u32) & 0xFFFF
}

fn win32_text(code: u32) -> &'static str {
    match code {
        2 => "系统找不到指定的文件",
        3 => "系统找不到指定的路径",
        5 => "拒绝访问",
        87 => "参数错误",
        109 => "管道已结束",
        121 => "信号灯超时时间已到",
        231 => "管道忙",
        232 => "管道正在关闭",
        233 => "管道未连接",
        258 => "等待超时",
        1223 => "操作已被用户取消",
        _ => "Win32 错误",
    }
}

fn win32_error_display(code: u32) -> String {
    format!("{}（Win32 错误 {code}）", win32_text(code))
}

fn is_disconnect_code(code: u32) -> bool {
    code == ERROR_BROKEN_PIPE.0 || code == ERROR_PIPE_NOT_CONNECTED.0 || code == ERROR_NO_DATA.0
}

fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_os_str(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// Open the pipe (waiting out `ERROR_PIPE_BUSY` until `connect_deadline`),
/// write `command` as UTF-16LE without a NUL, then poll until the server
/// disconnects or `timeout` elapses from the start. Returns every byte the
/// server wrote (for `PING` this is usually `PONG`, sometimes nothing because
/// the upstream driver disconnects immediately after writing).
///
/// Polling with `PeekNamedPipe` avoids blocking reads entirely, so a hung
/// driver can never hang the caller or leak helper threads.
fn pipe_transaction_with(
    pipe_name: &str,
    command: &str,
    connect_window: Duration,
    timeout: Duration,
) -> std::result::Result<Vec<u8>, PipeError> {
    let units: Vec<u16> = command.encode_utf16().collect();
    if units.is_empty() {
        return Err(PipeError::Io("拒绝发送空的 VDD 管道命令。".into()));
    }
    if units.len() > MAX_PIPE_COMMAND_UTF16_UNITS {
        return Err(PipeError::Io(format!(
            "VDD 管道命令长度为 {} 个 UTF-16 单元，超过驱动 128 字符缓冲区上限（最多 {MAX_PIPE_COMMAND_UTF16_UNITS}）。",
            units.len()
        )));
    }

    let start = Instant::now();
    let name_w = wide_str(pipe_name);
    let connect_deadline = start + connect_window;
    let handle = loop {
        let opened = unsafe {
            CreateFileW(
                PCWSTR(name_w.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match opened {
            Ok(handle) => break handle,
            Err(err) => {
                let code = win32_error_code(&err);
                if code == ERROR_PIPE_BUSY.0 || code == ERROR_FILE_NOT_FOUND.0 {
                    let Some(remaining) = connect_deadline.checked_duration_since(Instant::now())
                    else {
                        let message = if code == ERROR_PIPE_BUSY.0 {
                            format!(
                                "VDD 管道 {pipe_name} 一直处于忙状态（已等待 {} 毫秒）；驱动可能正在重载，请稍后重试",
                                connect_window.as_millis()
                            )
                        } else {
                            format!("找不到 VDD 控制管道 {pipe_name}（驱动未运行或未安装）")
                        };
                        return Err(PipeError::Connect {
                            win32: Some(code),
                            message,
                        });
                    };
                    if code == ERROR_PIPE_BUSY.0 {
                        let wait_ms = remaining.as_millis().clamp(1, u128::from(u32::MAX)) as u32;
                        let _ = unsafe { WaitNamedPipeW(PCWSTR(name_w.as_ptr()), wait_ms) };
                    } else {
                        // The driver creates its pipe instance asynchronously
                        // (and tests start a mock server on another thread).
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    continue;
                }
                let message = format!(
                    "打开 VDD 控制管道 {pipe_name} 失败：{}",
                    win32_error_display(code)
                );
                return Err(PipeError::Connect {
                    win32: Some(code),
                    message,
                });
            }
        }
    };

    let transaction = (|| -> std::result::Result<Vec<u8>, PipeError> {
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for unit in &units {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let mut written = 0u32;
        let write_ok = unsafe {
            raw_io::WriteFile(
                handle.0,
                bytes.as_ptr() as *const c_void,
                bytes.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if write_ok == 0 {
            let code = unsafe { GetLastError().0 };
            return Err(PipeError::Io(format!(
                "向 VDD 管道写入命令 `{command}` 失败：{}",
                win32_error_display(code)
            )));
        }

        let deadline = start + timeout;
        let mut reply: Vec<u8> = Vec::new();
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(PipeError::Timeout {
                    stage: "等待驱动处理命令/断开管道",
                    elapsed_ms: timeout.as_millis(),
                });
            }
            let mut available = 0u32;
            match unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) } {
                Ok(()) => {
                    if available > 0 {
                        let want = (available as usize).clamp(1, 8192);
                        let mut buffer = vec![0u8; want];
                        let mut read = 0u32;
                        let read_ok = unsafe {
                            raw_io::ReadFile(
                                handle.0,
                                buffer.as_mut_ptr() as *mut c_void,
                                buffer.len() as u32,
                                &mut read,
                                std::ptr::null_mut(),
                            )
                        };
                        if read_ok == 0 {
                            let code = unsafe { GetLastError().0 };
                            if is_disconnect_code(code) {
                                break;
                            }
                            return Err(PipeError::Io(format!(
                                "读取 VDD 管道响应失败：{}",
                                win32_error_display(code)
                            )));
                        }
                        if read == 0 {
                            break;
                        }
                        reply.extend_from_slice(&buffer[..read as usize]);
                        if reply.len() >= 64 * 1024 {
                            break; // safety bound; the driver's replies are tiny
                        }
                    } else {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                Err(err) => {
                    let code = win32_error_code(&err);
                    if is_disconnect_code(code) {
                        // A server may write its reply and disconnect before
                        // the next PeekNamedPipe. On a message pipe Peek can
                        // report ERROR_BROKEN_PIPE even though unread bytes are
                        // still buffered; drain them with ReadFile first.
                        loop {
                            let mut buffer = [0u8; 4096];
                            let mut read = 0u32;
                            let read_ok = unsafe {
                                raw_io::ReadFile(
                                    handle.0,
                                    buffer.as_mut_ptr() as *mut c_void,
                                    buffer.len() as u32,
                                    &mut read,
                                    std::ptr::null_mut(),
                                )
                            };
                            if read_ok == 0 || read == 0 {
                                break;
                            }
                            reply.extend_from_slice(&buffer[..read as usize]);
                            if reply.len() >= 64 * 1024 {
                                break;
                            }
                        }
                        break;
                    }
                    return Err(PipeError::Io(format!(
                        "等待 VDD 管道响应失败：{}",
                        win32_error_display(code)
                    )));
                }
            }
        }
        Ok(reply)
    })();

    let _ = unsafe { CloseHandle(handle) };
    transaction
}

#[derive(Debug, Clone)]
struct PingOutcome {
    reachable: bool,
    pong: bool,
    error: Option<String>,
}

fn reply_to_text(reply: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(reply) {
        let clean = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        if !clean.contains('\0') && !clean.is_empty() {
            return clean.to_string();
        }
    }
    if reply.len() >= 2 && reply.len() % 2 == 0 {
        let units: Vec<u16> = reply
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units)
            .trim_matches(|c: char| c == '\0' || c.is_whitespace())
            .to_string();
    }
    String::new()
}

fn is_pong(reply: &[u8]) -> bool {
    reply_to_text(reply).to_ascii_uppercase().contains("PONG")
}

/// Send `PING` on the given pipe and wait a short, bounded time for the
/// driver to handle it. Reachable means: connected, wrote the command, and
/// the server disconnected within the budget (a missing PONG is still a
/// successful PING — upstream often discards the reply).
fn ping_pipe_on(pipe_name: &str) -> PingOutcome {
    match pipe_transaction_with(
        pipe_name,
        PING_COMMAND,
        PROBE_CONNECT_WINDOW,
        PROBE_TOTAL_TIMEOUT,
    ) {
        Ok(reply) => PingOutcome {
            reachable: true,
            pong: is_pong(&reply),
            error: None,
        },
        Err(PipeError::Timeout { .. }) => PingOutcome {
            reachable: false,
            pong: false,
            error: Some(
                "已连接 VDD 管道并发送 PING，但驱动未在超时内完成处理（驱动可能正忙）".into(),
            ),
        },
        Err(err) => PingOutcome {
            reachable: false,
            pong: false,
            error: Some(err.to_string()),
        },
    }
}

/// Send one command per fresh connection, in order, waiting for the driver's
/// handler to finish (pipe disconnect) each time. `Err` carries the failing
/// command and the transport error.
fn send_pipe_commands(
    commands: &[String],
    connect_window: Duration,
    per_command_timeout: Duration,
    settle: Duration,
) -> std::result::Result<(), (String, PipeError)> {
    for (index, command) in commands.iter().enumerate() {
        if index > 0 && !settle.is_zero() {
            std::thread::sleep(settle);
        }
        if let Err(err) =
            pipe_transaction_with(VDD_PIPE_NAME, command, connect_window, per_command_timeout)
        {
            return Err((command.clone(), err));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helper argument handling and execution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelperAction {
    Apply,
    Disable,
    Probe,
}

#[derive(Debug, Clone)]
struct HelperInvocation {
    action: HelperAction,
    protocol: VddProtocol,
    request: Option<VddEnableRequest>,
    result_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct HelperOutcome {
    code: i32,
    message: String,
}

impl HelperOutcome {
    fn ok(message: impl Into<String>) -> Self {
        Self {
            code: HELPER_EXIT_OK,
            message: message.into(),
        }
    }

    fn err(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0F) as usize] as char);
    }
    out
}

/// The only places a helper may write its result: an existing temp directory
/// plus a `displaystretch-vdd-*.txt` name. Anything else (or a link that
/// resolves elsewhere) is rejected.
fn safe_result_path(path: &Path) -> Option<PathBuf> {
    let temp = fs::canonicalize(std::env::temp_dir()).ok()?;
    let parent = fs::canonicalize(path.parent()?).ok()?;
    if !parent
        .to_string_lossy()
        .eq_ignore_ascii_case(&temp.to_string_lossy())
    {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().into_owned();
    if !name.starts_with(RESULT_FILE_PREFIX) || !name.ends_with(RESULT_FILE_SUFFIX) {
        return None;
    }
    if path.exists() {
        let resolved = fs::canonicalize(path).ok()?;
        if !resolved
            .parent()?
            .to_string_lossy()
            .eq_ignore_ascii_case(&temp.to_string_lossy())
        {
            return None;
        }
        if resolved.file_name()? != path.file_name()? {
            return None;
        }
    }
    // The canonical checks above passed; hand back the caller's spelling so
    // that hex-encoding a path and decoding it yields the same `PathBuf`.
    Some(path.to_path_buf())
}

fn decode_result_path(hex: &str) -> std::result::Result<PathBuf, String> {
    let raw =
        hex_decode(hex).ok_or_else(|| "--vdd-result-hex 不是有效的十六进制字符串。".to_string())?;
    let text =
        String::from_utf8(raw).map_err(|_| "--vdd-result-hex 不是有效的 UTF-8。".to_string())?;
    let path = PathBuf::from(text);
    safe_result_path(&path).ok_or_else(|| {
        format!(
            "--vdd-result-hex 指向的路径不在允许范围内（只允许 %TEMP%\\{RESULT_FILE_PREFIX}*{RESULT_FILE_SUFFIX}）。"
        )
    })
}

/// Lenient result-path extraction so even argument-validation failures can be
/// reported through the result file.
fn result_path_from_args(rest: &[String]) -> Option<PathBuf> {
    let mut index = 0usize;
    while index < rest.len() {
        let arg = rest[index].as_str();
        let value = if arg == "--vdd-result-hex" {
            index += 1;
            rest.get(index).map(String::as_str)
        } else {
            arg.strip_prefix("--vdd-result-hex=")
        };
        if let Some(value) = value {
            return decode_result_path(value).ok();
        }
        index += 1;
    }
    None
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> std::result::Result<(), String> {
    if slot.is_some() {
        return Err(format!("选项 {flag} 重复出现。"));
    }
    *slot = Some(value);
    Ok(())
}

/// Parse everything after `--vdd-helper`. Pure function (no I/O, no
/// elevation checks) so it can be unit-tested.
fn parse_helper_invocation(rest: &[String]) -> std::result::Result<HelperInvocation, String> {
    let action_raw = rest
        .first()
        .ok_or_else(|| "缺少 --vdd-helper 动作（apply / disable / probe）。".to_string())?;
    let action = match action_raw.trim().to_ascii_lowercase().as_str() {
        "apply" | "enable" => HelperAction::Apply,
        "disable" => HelperAction::Disable,
        "probe" => HelperAction::Probe,
        other => {
            return Err(format!(
                "未知的 --vdd-helper 动作 {other:?}（支持 apply / disable / probe）。"
            ));
        }
    };

    let mut width: Option<String> = None;
    let mut height: Option<String> = None;
    let mut refresh: Option<String> = None;
    let mut gpu_hex: Option<String> = None;
    let mut protocol_raw: Option<String> = None;
    let mut result_hex: Option<String> = None;

    let mut index = 1usize;
    while index < rest.len() {
        let arg = rest[index].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
            _ => (arg, None),
        };
        let value = match inline {
            Some(value) => value,
            None => {
                if !flag.starts_with("--") {
                    return Err(format!("无法识别的多余参数 {arg:?}。"));
                }
                index += 1;
                rest.get(index)
                    .cloned()
                    .ok_or_else(|| format!("选项 {flag} 缺少参数值。"))?
            }
        };
        match flag {
            "--vdd-width" => set_once(&mut width, value, flag)?,
            "--vdd-height" => set_once(&mut height, value, flag)?,
            "--vdd-refresh" => set_once(&mut refresh, value, flag)?,
            "--vdd-gpu-hex" => set_once(&mut gpu_hex, value, flag)?,
            "--vdd-protocol" => set_once(&mut protocol_raw, value, flag)?,
            "--vdd-result-hex" => set_once(&mut result_hex, value, flag)?,
            other => return Err(format!("未知选项 {other}。")),
        }
        index += 1;
    }

    let protocol = match protocol_raw.as_deref() {
        Some(text) => VddProtocol::parse(text).ok_or_else(|| {
            format!("未知的 --vdd-protocol 值 {text:?}（支持 upstream / legacy / auto）。")
        })?,
        None => VddProtocol::Auto,
    }
    .resolve();

    let result_path = match result_hex.as_deref() {
        Some(hex) => Some(decode_result_path(hex)?),
        None => None,
    };

    let request = if action == HelperAction::Apply {
        let width = width.ok_or_else(|| "apply 需要 --vdd-width。".to_string())?;
        let height = height.ok_or_else(|| "apply 需要 --vdd-height。".to_string())?;
        let refresh = refresh.ok_or_else(|| "apply 需要 --vdd-refresh。".to_string())?;
        let gpu_hex = gpu_hex.ok_or_else(|| "apply 需要 --vdd-gpu-hex。".to_string())?;
        let parse = |flag: &str, text: &str| {
            text.trim()
                .parse::<u32>()
                .map_err(|_| format!("{flag} 的值 {text:?} 不是有效的无符号整数。"))
        };
        let gpu_bytes = hex_decode(&gpu_hex)
            .ok_or_else(|| "--vdd-gpu-hex 不是有效的十六进制字符串。".to_string())?;
        let gpu_friendly_name = String::from_utf8(gpu_bytes)
            .map_err(|_| "--vdd-gpu-hex 不是有效的 UTF-8。".to_string())?;
        let request = VddEnableRequest {
            width: parse("--vdd-width", &width)?,
            height: parse("--vdd-height", &height)?,
            refresh_hz: parse("--vdd-refresh", &refresh)?,
            gpu_friendly_name,
        };
        validate_enable_request(&request).map_err(|message| format!("参数校验失败：{message}"))?;
        Some(request)
    } else {
        if width.is_some() || height.is_some() || refresh.is_some() || gpu_hex.is_some() {
            return Err(format!(
                "动作 {action_raw} 不接受 --vdd-width/--vdd-height/--vdd-refresh/--vdd-gpu-hex。"
            ));
        }
        None
    };

    Ok(HelperInvocation {
        action,
        protocol,
        request,
        result_path,
    })
}

fn helper_parameters_for_apply(
    request: &VddEnableRequest,
    protocol: VddProtocol,
    result_path: Option<&Path>,
) -> String {
    let mut parts: Vec<String> = vec![
        VDD_HELPER_FLAG.to_string(),
        HELPER_ACTION_APPLY.to_string(),
        "--vdd-width".to_string(),
        request.width.to_string(),
        "--vdd-height".to_string(),
        request.height.to_string(),
        "--vdd-refresh".to_string(),
        request.refresh_hz.to_string(),
        "--vdd-gpu-hex".to_string(),
        hex_encode(request.gpu_friendly_name.as_bytes()),
        "--vdd-protocol".to_string(),
        protocol.wire_name().to_string(),
    ];
    if let Some(path) = result_path.and_then(Path::to_str) {
        parts.push("--vdd-result-hex".to_string());
        parts.push(hex_encode(path.as_bytes()));
    }
    parts.join(" ")
}

fn helper_apply(request: &VddEnableRequest, protocol: VddProtocol) -> HelperOutcome {
    let path = Path::new(VDD_CONFIG_PATH);
    if protocol == VddProtocol::LegacyColon {
        let ping = ping_pipe_on(VDD_PIPE_NAME);
        if !ping.reachable {
            return HelperOutcome::err(
                HELPER_EXIT_PIPE,
                format!(
                    "VDD 控制管道不可达，未修改配置文件：{}",
                    ping.error.unwrap_or_else(|| "PING 未完成".into())
                ),
            );
        }
    } else if !path.exists() {
        return HelperOutcome::err(
            HELPER_EXIT_CONFIG,
            format!("找不到 VDD 配置文件 {}，未修改任何内容。", path.display()),
        );
    }

    let applied = match apply_enable_config_file(path, request) {
        Ok(applied) => applied,
        Err(err) => return HelperOutcome::err(HELPER_EXIT_CONFIG, format!("{err:#}")),
    };

    // On upstream VDD 26.12.x, `loadSettings()` only runs during WDF
    // `EvtDeviceAdd`, while pipe commands (`SETGPU`/`SETDISPLAYCOUNT`/
    // `RELOAD_DRIVER`) invoke `ReloadDriver(hPipe)` which can stall or crash
    // `WUDFHost.exe` and still does not reload `<resolutions>`. Restarting
    // `Root\MttVDD` via `pnputil /restart-device` reloads the freshly written
    // XML cleanly and even recovers a driver stuck in CM_PROB_FAILED_POST_START.
    if protocol == VddProtocol::Upstream {
        let restart = restart_vdd_device_best_effort();
        if restart.succeeded {
            let mut message = format!(
                "VDD 配置已应用：{}×{} @ {} Hz，GPU「{}」；配置文件 {}。",
                request.width,
                request.height,
                request.refresh_hz,
                request.gpu_friendly_name,
                path.display()
            );
            match &applied.backup {
                Some(backup) => message.push_str(&format!("原文件已备份到 {}。", backup.display())),
                None => message.push_str("配置内容未变化，未重写 XML。"),
            }
            message.push(' ');
            message.push_str(&restart.note);
            return HelperOutcome::ok(message);
        }
        log::warn!(
            "VDD: pnputil 重启设备未成功（{}），回退通过命名管道发送重载命令",
            restart.note
        );
    }

    let commands = protocol.enable_commands(request);
    match send_pipe_commands(
        &commands,
        COMMAND_CONNECT_WINDOW,
        COMMAND_TOTAL_TIMEOUT,
        COMMAND_SETTLE_DELAY,
    ) {
        Ok(()) => {
            let mut message = format!(
                "VDD 配置已应用：{}×{} @ {} Hz，GPU「{}」；配置文件 {}。",
                request.width,
                request.height,
                request.refresh_hz,
                request.gpu_friendly_name,
                path.display()
            );
            match &applied.backup {
                Some(backup) => message.push_str(&format!("原文件已备份到 {}。", backup.display())),
                None => message.push_str("配置内容未变化，未重写 XML。"),
            }
            if !commands.iter().any(|c| c.starts_with("SETGPU")) {
                message.push_str(
                    "GPU 名称超过管道 SETGPU 命令长度上限，已跳过该命令（XML 中已直接写入）。",
                );
            }
            if protocol == VddProtocol::LegacyColon {
                message.push_str("（使用旧版冒号兼容命令集，未在上游驱动上验证。）");
                let restart = restart_vdd_device_best_effort();
                message.push(' ');
                message.push_str(&restart.note);
            }
            HelperOutcome::ok(message)
        }
        Err((command, err)) => HelperOutcome::err(
            HELPER_EXIT_PIPE,
            format!(
                "配置文件 {} 已写入，但随后的管道命令 `{command}` 失败：{err}。上游驱动可能要在重启设备或下次启动时才读取新配置。",
                path.display()
            ),
        ),
    }
}

#[derive(Debug, Clone)]
struct DeviceRestartResult {
    succeeded: bool,
    note: String,
}

/// Restart the root-enumerated VDD device (`Root\MttVDD`) through the
/// official Control app's approach (`Get-PnpDevice` → `pnputil
/// /restart-device`) so the driver runs `loadSettings()` again and picks up
/// the XML we just wrote. Runs only in the already-elevated helper, is bounded
/// by [`DEVICE_RESTART_TIMEOUT`], and **never fails the helper** when pipe
/// commands succeeded; when pipe reload stalled after XML write, `succeeded`
/// tells `helper_apply` whether the driver was cleanly restarted.
fn restart_vdd_device_best_effort() -> DeviceRestartResult {
    // No double quotes in the script (it is passed as one -Command argument).
    // The instance id is read from Get-PnpDevice and passed as one PowerShell
    // variable token; nothing from the environment/user is interpolated.
    const SCRIPT: &str = r#"$ErrorActionPreference = 'SilentlyContinue'
$dev = Get-PnpDevice -PresentOnly | Where-Object { $_.HardwareID -contains 'Root\MttVDD' } | Select-Object -First 1
if ($null -eq $dev -or -not $dev.InstanceId) { Write-Output 'VDD_RESTART_NOT_FOUND'; exit 10 }
& pnputil.exe /restart-device $dev.InstanceId | Out-Null
if ($LASTEXITCODE -ne 0) { Write-Output ('VDD_RESTART_FAILED ' + $LASTEXITCODE); exit 11 }
Write-Output ('VDD_RESTART_OK ' + $dev.InstanceId)
exit 0"#;

    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        SCRIPT,
    ]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // CREATE_NO_WINDOW: avoid flashing a console from the hidden helper.
    command.creation_flags(0x0800_0000);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            log::warn!("VDD: 无法启动 PowerShell 重启设备：{err}");
            return DeviceRestartResult {
                succeeded: false,
                note: format!(
                    "未能自动重启 VDD 设备（无法启动 PowerShell：{err}）；若新分辨率未生效，请手动重新启用 Root\\MttVDD 设备。"
                ),
            };
        }
    };

    let deadline = Instant::now() + DEVICE_RESTART_TIMEOUT;
    let finished = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                log::warn!("VDD: 等待设备重启时出错：{err}");
                let _ = child.kill();
                let _ = child.wait();
                return DeviceRestartResult {
                    succeeded: false,
                    note: format!(
                        "未能确认 VDD 设备重启结果（等待 PowerShell 时出错：{err}）；请检查显示是否已出现。"
                    ),
                };
            }
        }
    };
    if !finished {
        log::warn!(
            "VDD: 自动重启 VDD 设备超时（{} 秒）",
            DEVICE_RESTART_TIMEOUT.as_secs()
        );
        return DeviceRestartResult {
            succeeded: false,
            note: format!(
                "自动重启 VDD 设备超时（{} 秒）；若新分辨率未生效请手动重启设备。",
                DEVICE_RESTART_TIMEOUT.as_secs()
            ),
        };
    }

    let output = match child.wait_with_output() {
        Ok(output) => output,
        Err(err) => {
            log::warn!("VDD: 读取设备重启输出失败：{err}");
            return DeviceRestartResult {
                succeeded: false,
                note: "已尝试重启 VDD 设备，但无法读取其结果；请检查显示是否已出现。".to_string(),
            };
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let code = output.status.code();
    if output.status.success() && stdout.contains("VDD_RESTART_OK") {
        let detail = stdout
            .lines()
            .find(|line| line.contains("VDD_RESTART_OK"))
            .unwrap_or("VDD_RESTART_OK")
            .trim_start_matches("VDD_RESTART_OK")
            .trim();
        log::info!("VDD: 设备已重启 {detail}");
        let note = if detail.is_empty() {
            "已通过 pnputil 重启 VDD 设备，新配置应已生效。".to_string()
        } else {
            format!("已通过 pnputil 重启 VDD 设备 {detail}，新配置应已生效。")
        };
        DeviceRestartResult {
            succeeded: true,
            note,
        }
    } else if code == Some(10) || stdout.contains("VDD_RESTART_NOT_FOUND") {
        log::warn!("VDD: 未找到 Root\\MttVDD 设备实例，跳过自动重启");
        DeviceRestartResult {
            succeeded: false,
            note: "未找到 Root\\MttVDD 设备实例，未执行自动重启；若新分辨率未生效，请手动重新启用 VDD 设备。"
                .to_string(),
        }
    } else if code == Some(11) || stdout.contains("VDD_RESTART_FAILED") {
        let pnputil_code = stdout
            .lines()
            .find(|line| line.contains("VDD_RESTART_FAILED"))
            .and_then(|line| line.split_whitespace().last())
            .unwrap_or("未知");
        log::warn!("VDD: pnputil /restart-device 失败，退出码 {pnputil_code}");
        DeviceRestartResult {
            succeeded: false,
            note: format!(
                "自动重启 VDD 设备失败（pnputil 退出码 {pnputil_code}）；若新分辨率未生效，请手动重启设备。"
            ),
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        log::warn!(
            "VDD: 自动重启设备结果不明确（PowerShell 退出码 {:?}）：{}",
            code,
            stderr.trim()
        );
        DeviceRestartResult {
            succeeded: false,
            note: "已尝试自动重启 VDD 设备，但未确认成功；若新分辨率未生效，请手动重启设备。"
                .to_string(),
        }
    }
}

fn helper_disable(protocol: VddProtocol) -> HelperOutcome {
    let ping = ping_pipe_on(VDD_PIPE_NAME);
    if !ping.reachable {
        return HelperOutcome::err(
            HELPER_EXIT_PIPE,
            format!(
                "VDD 控制管道不可达，未修改配置文件：{}",
                ping.error.unwrap_or_else(|| "PING 未完成".into())
            ),
        );
    }
    let path = Path::new(VDD_CONFIG_PATH);
    let applied = match apply_disable_config_file(path) {
        Ok(applied) => applied,
        Err(err) => return HelperOutcome::err(HELPER_EXIT_CONFIG, format!("{err:#}")),
    };
    let commands = protocol.disable_commands();
    match send_pipe_commands(
        &commands,
        COMMAND_CONNECT_WINDOW,
        COMMAND_TOTAL_TIMEOUT,
        COMMAND_SETTLE_DELAY,
    ) {
        Ok(()) => {
            let mut message = format!("VDD 显示数量已设为 0；配置文件 {}。", path.display());
            match &applied.backup {
                Some(backup) => message.push_str(&format!("原文件已备份到 {}。", backup.display())),
                None => message.push_str("配置内容未变化，未重写 XML。"),
            }
            if protocol == VddProtocol::Upstream {
                message.push_str(
                    "注意：上游驱动的 XML 加载器会把 <count>0</count> 当作 1，SETDISPLAYCOUNT 0 是否真正移除显示器取决于已安装的驱动构建。",
                );
            }
            if protocol == VddProtocol::LegacyColon {
                message.push_str("（使用旧版冒号兼容命令集，未在上游驱动上验证。）");
            }
            HelperOutcome::ok(message)
        }
        Err((command, err)) => HelperOutcome::err(
            HELPER_EXIT_PIPE,
            format!(
                "配置文件 {} 已将 monitors.count 置 0，但随后的管道命令 `{command}` 失败：{err}。",
                path.display()
            ),
        ),
    }
}

fn helper_probe() -> HelperOutcome {
    let status = probe();
    let mut message = format!(
        "installed={}\npipe_reachable={}\nconfig_present={}\ndisplay_present={}\nconfig_path={}\npipe_name={}\ndetail={}",
        status.installed,
        status.pipe_reachable,
        status.config_present,
        status.display_present,
        status.config_path,
        status.pipe_name,
        status.detail
    );
    if let Some(error) = &status.probe_error {
        message.push_str(&format!("\nprobe_error={error}"));
    }
    HelperOutcome {
        code: if status.ready() {
            HELPER_EXIT_OK
        } else {
            HELPER_EXIT_NOT_READY
        },
        message,
    }
}

fn execute_helper(invocation: HelperInvocation) -> HelperOutcome {
    match invocation.action {
        HelperAction::Probe => helper_probe(),
        HelperAction::Apply => {
            if !is_process_elevated() {
                return HelperOutcome::err(
                    HELPER_EXIT_NOT_ELEVATED,
                    "VDD 提权助手未以管理员身份运行（需要 UAC 提升后的令牌），未修改任何内容。",
                );
            }
            let Some(request) = invocation.request.as_ref() else {
                return HelperOutcome::err(
                    HELPER_EXIT_INVALID_ARGS,
                    "内部错误：apply 缺少已解析的请求。",
                );
            };
            // Re-validate regardless of what the parser already checked.
            if let Err(message) = validate_enable_request(request) {
                return HelperOutcome::err(
                    HELPER_EXIT_INVALID_ARGS,
                    format!("参数校验失败：{message}"),
                );
            }
            helper_apply(request, invocation.protocol.resolve())
        }
        HelperAction::Disable => {
            if !is_process_elevated() {
                return HelperOutcome::err(
                    HELPER_EXIT_NOT_ELEVATED,
                    "VDD 提权助手未以管理员身份运行（需要 UAC 提升后的令牌），未修改任何内容。",
                );
            }
            helper_disable(invocation.protocol.resolve())
        }
    }
}

fn write_helper_result(path: Option<&Path>, message: &str) {
    if let Some(path) = path {
        let _ = fs::write(path, format!("{message}\n"));
    }
}

/// Entry point for `displaystretch.exe --vdd-helper ...`. When `args` contain
/// `--vdd-helper`, performs the helper action and returns `Some(exit_code)`;
/// otherwise returns `None` so `main` can continue normally. Never elevates
/// (the process is already elevated when launched through UAC) and never
/// touches the real VDD unless a mutating action was explicitly requested and
/// the token is elevated.
pub fn run_helper_from_args(args: &[String]) -> Option<i32> {
    let flag_index = args.iter().position(|arg| arg == VDD_HELPER_FLAG)?;
    let rest = &args[flag_index + 1..];
    // Extract the result path independently so argument errors are reported too.
    let lenient_result_path = result_path_from_args(rest);
    let parsed = parse_helper_invocation(rest);
    let result_path = parsed
        .as_ref()
        .ok()
        .and_then(|invocation| invocation.result_path.clone())
        .or(lenient_result_path);

    let (outcome, print_usage) = match parsed {
        Ok(invocation) => (execute_helper(invocation), false),
        Err(message) => (
            HelperOutcome::err(
                HELPER_EXIT_INVALID_ARGS,
                format!("VDD 助手参数无效：{message}"),
            ),
            true,
        ),
    };

    write_helper_result(result_path.as_deref(), &outcome.message);
    if outcome.code == HELPER_EXIT_OK {
        println!("{}", outcome.message);
    } else {
        eprintln!("{}", outcome.message);
        if print_usage {
            eprintln!("{HELPER_USAGE}");
        }
    }
    Some(outcome.code)
}

// ---------------------------------------------------------------------------
// Elevating launcher (ShellExecuteExW "runas") + public enable/disable
// ---------------------------------------------------------------------------

static NONCE: AtomicU64 = AtomicU64::new(0);

fn unique_nonce() -> u64 {
    let count = NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ count.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

fn new_helper_result_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "{RESULT_FILE_PREFIX}{}-{}.txt",
        std::process::id(),
        unique_nonce()
    ))
}

/// Launch `displaystretch.exe <parameters>` elevated, wait for it, and return
/// its exit code plus the helper's result message (read from `result_path`,
/// which is removed afterwards).
///
/// Errors: UAC cancel is reported as `用户取消了 UAC 提权...`; timeouts
/// terminate the helper and say so; everything else includes the Win32 code.
fn launch_elevated_helper(
    parameters: &str,
    result_path: &Path,
    timeout_ms: u32,
) -> Result<(u32, Option<String>)> {
    let exe =
        std::env::current_exe().context("无法获取当前可执行文件路径，不能启动 VDD 提权助手")?;
    let exe_w = wide_os_str(exe.as_os_str());
    let verb_w = wide_str("runas");
    let params_w = wide_str(parameters);

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.hwnd = HWND::default();
    info.lpVerb = PCWSTR(verb_w.as_ptr());
    info.lpFile = PCWSTR(exe_w.as_ptr());
    info.lpParameters = PCWSTR(params_w.as_ptr());
    info.nShow = SW_HIDE.0;

    if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
        let code = win32_error_code(&err);
        let _ = fs::remove_file(result_path);
        if code == ERROR_CANCELLED.0 {
            bail!("用户取消了 UAC 提权，未对 VDD 做任何修改。");
        }
        bail!(
            "无法以管理员身份启动 VDD 提权助手（ShellExecuteExW 失败：{}）。",
            win32_error_display(code)
        );
    }
    if info.hProcess.is_invalid() {
        let _ = fs::remove_file(result_path);
        bail!("ShellExecuteExW 未返回 VDD 提权助手进程句柄（可能被安全软件拦截）。");
    }

    let wait = unsafe { WaitForSingleObject(info.hProcess, timeout_ms) };
    if wait == WAIT_TIMEOUT {
        let _ = unsafe { TerminateProcess(info.hProcess, 1) };
        let _ = unsafe { CloseHandle(info.hProcess) };
        let _ = fs::remove_file(result_path);
        bail!(
            "等待 VDD 提权助手超时（{} 秒），已终止助手进程；VDD 配置可能已部分更新，请重新检测 VDD 状态。",
            timeout_ms / 1000
        );
    }
    if wait == WAIT_FAILED {
        let _ = unsafe { CloseHandle(info.hProcess) };
        let _ = fs::remove_file(result_path);
        bail!("等待 VDD 提权助手进程失败（WaitForSingleObject 返回 WAIT_FAILED）。");
    }
    let mut exit_code = 0u32;
    let exit_result = unsafe { GetExitCodeProcess(info.hProcess, &mut exit_code) };
    let _ = unsafe { CloseHandle(info.hProcess) };
    exit_result.context("读取 VDD 提权助手退出码失败")?;

    let message = fs::read_to_string(result_path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let _ = fs::remove_file(result_path);
    Ok((exit_code, message))
}

fn describe_helper_failure(code: u32, detail: Option<&str>, action: &str) -> String {
    let category = match code {
        2 => "参数无效",
        3 => "未获得管理员权限",
        4 => "配置文件错误",
        5 => "控制管道错误",
        1 => "执行失败",
        _ => "未知错误",
    };
    match detail {
        Some(detail) if !detail.is_empty() => {
            format!("VDD {action}失败（提权助手退出码 {code}，{category}）：{detail}")
        }
        _ => format!("VDD {action}失败：提权助手退出码 {code}（{category}），助手未返回详细信息。"),
    }
}

fn not_ready_error(status: &VddStatus) -> anyhow::Error {
    let mut message = format!("VDD 未就绪：{}", status.detail);
    if let Some(error) = status.probe_error.as_deref().filter(|e| !e.is_empty()) {
        message.push_str(&format!("（探测详情：{error}）"));
    }
    anyhow!(message)
}

/// Enable one virtual display with the requested mode and GPU binding.
///
/// Validate → [`probe`] → if ready, run the elevated helper (same exe,
/// `--vdd-helper apply ...`). Does not prompt for UAC when VDD is absent or
/// not ready. The helper persists the XML and sends the pipe commands; this
/// function returns its exit code mapped to a readable Chinese error.
pub fn enable_display(request: &VddEnableRequest) -> Result<()> {
    enable_display_with_protocol(request, effective_protocol())
}

/// Like [`enable_display`] but with an explicit command dialect (useful for
/// tests and for selecting the isolated legacy compatibility path).
pub fn enable_display_with_protocol(
    request: &VddEnableRequest,
    protocol: VddProtocol,
) -> Result<()> {
    let protocol = protocol.resolve();
    validate_enable_request(request).map_err(|message| anyhow!("VDD 参数无效：{message}"))?;
    let status = probe();
    if !status.ready() {
        return Err(not_ready_error(&status));
    }

    let result_path = new_helper_result_path();
    let parameters = helper_parameters_for_apply(request, protocol, Some(&result_path));
    match launch_elevated_helper(&parameters, &result_path, HELPER_WAIT_TIMEOUT_MS) {
        Ok((code, detail)) if code == HELPER_EXIT_OK as u32 => {
            log::info!(
                "VDD: 已应用 {}×{}@{}Hz，GPU={}（协议 {}）；{}",
                request.width,
                request.height,
                request.refresh_hz,
                request.gpu_friendly_name,
                protocol.wire_name(),
                detail.unwrap_or_default()
            );
            Ok(())
        }
        Ok((code, detail)) => Err(anyhow!(
            "{}",
            describe_helper_failure(code, detail.as_deref(), "启用虚拟显示器")
        )),
        Err(err) => {
            let _ = fs::remove_file(&result_path);
            Err(err)
        }
    }
}

/// Turn the VDD display count off by sending the close command directly over
/// the unelevated pipe (upstream: `SETDISPLAYCOUNT 0` + `RELOAD_DRIVER`;
/// legacy: `DISPLAY_COUNT:0` + `RELOAD_DRIVER`). This function **never**
/// prompts for UAC and never disables the device itself — the upstream pipe is
/// world-writable, and a UAC prompt to "turn off" a display would be hostile.
///
/// * Pipe handles the commands → `Ok(())`. The result means the driver
///   accepted and completed the command, not that a topology check was done.
///   Upstream source caveats apply (see module docs: `<count>0</count>` is
///   clamped to 1 by some/all upstream loaders, and a running driver may need
///   a device restart to forget its in-memory display count).
/// * No VDD driver installed at all → `Ok(())` (nothing to turn off;
///   idempotent, no UAC).
/// * Driver detected but pipe unreachable → `Err("VDD 未就绪：…")`, without
///   prompting: elevation cannot make an absent pipe appear.
/// * Access denied / pipe busy / command failed or timed out → `Err` with the
///   transport detail. The elevated helper's `disable` action is still
///   available for explicit/manual use, but this function does not launch it.
pub fn disable_display() -> Result<()> {
    disable_display_with_protocol(effective_protocol())
}

/// Like [`disable_display`] but with an explicit command dialect.
pub fn disable_display_with_protocol(protocol: VddProtocol) -> Result<()> {
    let protocol = protocol.resolve();
    let commands = protocol.disable_commands();
    match send_pipe_commands(
        &commands,
        COMMAND_CONNECT_WINDOW,
        COMMAND_TOTAL_TIMEOUT,
        COMMAND_SETTLE_DELAY,
    ) {
        Ok(()) => {
            log::info!(
                "VDD: SETDISPLAYCOUNT/关闭命令已发送（协议 {}）",
                protocol.wire_name()
            );
            Ok(())
        }
        Err((_command, PipeError::Connect { win32, message })) => {
            if !detect_driver_installed() {
                // VDD 未安装：没有可关闭的虚拟显示器，保持幂等且不弹 UAC。
                return Ok(());
            }
            if win32 == Some(ERROR_ACCESS_DENIED.0) {
                Err(anyhow!(
                    "VDD 关闭失败：访问控制管道被拒绝（{message}）。本函数不会弹出 UAC；如需手动处理，请以管理员身份运行 `displaystretch.exe --vdd-helper disable`。"
                ))
            } else {
                Err(anyhow!(
                    "VDD 未就绪：{message}。无法通过管道关闭虚拟显示器。"
                ))
            }
        }
        Err((command, err)) => {
            log::warn!("VDD: 直接通过管道关闭失败（`{command}`：{err}）");
            Err(anyhow!(
                "VDD 关闭失败：管道命令 `{command}` 未完成：{err}。未自动提权；可稍后重试，或以管理员身份运行 `displaystretch.exe --vdd-helper disable`。"
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Small registry helpers
// ---------------------------------------------------------------------------

fn registry_key_path_open(path: &str) -> Option<HKEY> {
    let wide = wide_str(path);
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(wide.as_ptr()),
            Some(0),
            KEY_READ,
            &mut key,
        )
    };
    (status == ERROR_SUCCESS).then_some(key)
}

fn reg_open_subkey(parent: HKEY, subkey: &str) -> Option<HKEY> {
    let wide = wide_str(subkey);
    let mut key = HKEY::default();
    let status =
        unsafe { RegOpenKeyExW(parent, PCWSTR(wide.as_ptr()), Some(0), KEY_READ, &mut key) };
    (status == ERROR_SUCCESS).then_some(key)
}

fn reg_enum_subkeys(key: HKEY) -> Vec<String> {
    let mut out = Vec::new();
    for index in 0u32..4096 {
        let mut buffer = [0u16; 256];
        let mut length = buffer.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(buffer.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            )
        };
        if status == ERROR_SUCCESS {
            out.push(String::from_utf16_lossy(&buffer[..length as usize]));
        } else {
            break;
        }
    }
    out
}

fn reg_query_raw(key: HKEY, value_name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
    let name_w = wide_str(value_name);
    let mut kind = REG_VALUE_TYPE(0);
    let mut size = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS || size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    let status = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            Some(data.as_mut_ptr()),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    data.truncate(size as usize);
    Some((kind, data))
}

fn reg_query_sz(key: HKEY, value_name: &str) -> Option<String> {
    let (kind, data) = reg_query_raw(key, value_name)?;
    if kind != REG_SZ && kind != REG_EXPAND_SZ {
        return None;
    }
    let units: Vec<u16> = data
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn reg_query_multi_sz(key: HKEY, value_name: &str) -> Vec<String> {
    let Some((kind, data)) = reg_query_raw(key, value_name) else {
        return Vec::new();
    };
    if kind != REG_MULTI_SZ {
        return Vec::new();
    }
    let units: Vec<u16> = data
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    for end in 0..=units.len() {
        if end == units.len() || units[end] == 0 {
            if end == start {
                break;
            }
            out.push(String::from_utf16_lossy(&units[start..end]));
            start = end + 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests (no UAC, no real VDD access; the pipe transport is exercised against
// in-process mock named-pipe servers with unique names).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    /// Verbatim copy of the upstream 25.7.23/current vendor `vdd_settings.xml`.
    const OFFICIAL_XML: &str = r##"<?xml version='1.0' encoding='utf-8'?>
<!-- ===============================================================================
     Virtual Display Driver (HDR) - Minimal Configuration File
     Contains ONLY functional settings (unused settings removed)
     
     Original file contained 63 settings, this minimal version contains 52 functional settings
     Generated: August 16, 2025 based on driver code analysis
     =============================================================================== -->
<vdd_settings>

    <!-- === BASIC DRIVER CONFIGURATION === -->
    <monitors>
        <count>1</count>
    </monitors>

    <gpu>
        <friendlyname>default</friendlyname>
    </gpu>

    <!-- === RESOLUTION CONFIGURATION === -->
    <global>
        <!-- Global refresh rates - applied to all resolutions -->
        <g_refresh_rate>60</g_refresh_rate>
        <g_refresh_rate>90</g_refresh_rate>
        <g_refresh_rate>120</g_refresh_rate>
        <g_refresh_rate>144</g_refresh_rate>
        <g_refresh_rate>165</g_refresh_rate>
        <g_refresh_rate>240</g_refresh_rate>
    </global>

    <resolutions>
        <resolution>
            <width>1920</width>
            <height>1080</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
        <resolution>
            <width>2560</width>
            <height>1440</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
        <resolution>
            <width>3840</width>
            <height>2160</height>
            <refresh_rate>60</refresh_rate>
        </resolution>
    </resolutions>

    <!-- === LOGGING CONFIGURATION === -->
    <logging>
        <SendLogsThroughPipe>true</SendLogsThroughPipe>
        <logging>false</logging>
        <debuglogging>false</debuglogging> <!-- WARNING: Debug logging creates large files -->
    </logging>

    <!-- === COLOR FORMAT CONFIGURATION === -->
    <colour>
        <SDR10bit>false</SDR10bit>
        <HDRPlus>false</HDRPlus>
        <ColourFormat>RGB</ColourFormat> <!-- Options: RGB, YCbCr444, YCbCr422, YCbCr420 -->
    </colour>

    <!-- === CURSOR CONFIGURATION === -->
    <cursor>
        <HardwareCursor>true</HardwareCursor>
        <CursorMaxX>128</CursorMaxX>
        <CursorMaxY>128</CursorMaxY>
        <AlphaCursorSupport>true</AlphaCursorSupport>
        <!-- NOTE: XorCursorSupportLevel has implementation bug - loaded but not used -->
        <XorCursorSupportLevel>2</XorCursorSupportLevel>
    </cursor>

    <!-- === CUSTOM EDID CONFIGURATION === -->
    <edid>
        <CustomEdid>false</CustomEdid>       <!-- Use custom "user_edid.bin" file -->
        <CustomDisplayId>false</CustomDisplayId>
        <PreventSpoof>false</PreventSpoof>   <!-- Prevent manufacturer ID spoofing -->
        <EdidCeaOverride>false</EdidCeaOverride> <!-- Override CEA extension block -->
    </edid>

    <iddcx>
        <D3D12SwapChain>true</D3D12SwapChain>
        <VirtualI2c>false</VirtualI2c>
        <StaticDesktopReencodeFrameCount>0</StaticDesktopReencodeFrameCount>
    </iddcx>

    <!-- === EDID INTEGRATION SYSTEM === -->
    <edid_integration>
        <enabled>false</enabled>                                   <!-- DISABLED: Enable when you have monitor_profile.xml -->
        <auto_configure_from_edid>false</auto_configure_from_edid> <!-- Auto-apply monitor_profile.xml -->
        <edid_profile_path>EDID/monitor_profile.xml</edid_profile_path>
        <override_manual_settings>false</override_manual_settings> <!-- false = manual settings take priority -->
        <fallback_on_error>true</fallback_on_error>                <!-- Use manual settings if EDID fails -->
    </edid_integration>

    <!-- === HDR CONFIGURATION === -->
    <hdr_advanced>
        <hdr10_static_metadata>
            <enabled>false</enabled>                               <!-- DISABLED: Enable for HDR10 support -->
            <max_display_mastering_luminance>1000.0</max_display_mastering_luminance>
            <min_display_mastering_luminance>0.05</min_display_mastering_luminance>
            <max_content_light_level>1000</max_content_light_level>
            <max_frame_avg_light_level>400</max_frame_avg_light_level>
        </hdr10_static_metadata>
        <color_primaries>
            <enabled>false</enabled>       <!-- DISABLED: Enable for custom color primaries -->
            <red_x>0.640</red_x>           <!-- sRGB color space (safe defaults) -->
            <red_y>0.330</red_y>
            <green_x>0.300</green_x>
            <green_y>0.600</green_y>
            <blue_x>0.150</blue_x>
            <blue_y>0.060</blue_y>
            <white_x>0.3127</white_x>      <!-- D65 white point -->
            <white_y>0.3290</white_y>
        </color_primaries>
        <color_space>
            <enabled>false</enabled>                           <!-- DISABLED: Enable for advanced gamma -->
            <gamma_correction>2.2</gamma_correction>           <!-- Standard sRGB gamma -->
            <primary_color_space>sRGB</primary_color_space>    <!-- Safe default: sRGB -->
            <enable_matrix_transform>false</enable_matrix_transform>
        </color_space>
    </hdr_advanced>

    <!-- === AUTO RESOLUTION SYSTEM === -->
    <auto_resolutions>
        <enabled>false</enabled>                   <!-- DISABLED: Enable for EDID mode generation -->
        <source_priority>manual</source_priority>  <!-- Use manual resolutions only by default -->
        <edid_mode_filtering>
            <min_refresh_rate>24</min_refresh_rate>
            <max_refresh_rate>240</max_refresh_rate>
            <exclude_fractional_rates>false</exclude_fractional_rates>
            <min_resolution_width>640</min_resolution_width>
            <min_resolution_height>480</min_resolution_height>
            <max_resolution_width>7680</max_resolution_width>
            <max_resolution_height>4320</max_resolution_height>
        </edid_mode_filtering>
        <preferred_mode>
            <use_edid_preferred>false</use_edid_preferred> <!-- Use manual preferred mode -->
            <fallback_width>1920</fallback_width>
            <fallback_height>1080</fallback_height>
            <fallback_refresh>60</fallback_refresh>
        </preferred_mode>
    </auto_resolutions>

    <!-- === ADVANCED COLOR PROCESSING === -->
    <color_advanced>
        <bit_depth_management>
            <auto_select_from_color_space>false</auto_select_from_color_space> <!-- Manual control -->
            <force_bit_depth>8</force_bit_depth>    <!-- Safe default: 8-bit -->
            <fp16_surface_support>true</fp16_surface_support> <!-- Keep enabled for compatibility -->
        </bit_depth_management>
        <color_format_extended>
            <!-- NOTE: wide_color_gamut and hdr_tone_mapping are loaded but not implemented -->
            <sdr_white_level>80.0</sdr_white_level>         <!-- Standard SDR white level -->
        </color_format_extended>
    </color_advanced>

    <!-- === REMOVED SECTIONS ===
    
    The following sections were present in the original vdd_settings.xml but have been 
    removed because they are loaded but never used in the driver:
    
    1. monitor_emulation (8 settings) - All settings loaded but unused
       - enabled, emulate_physical_dimensions, physical_width_mm, physical_height_mm
       - manufacturer_emulation/enabled, manufacturer_name, model_name, serial_number
       
    2. color_format_extended partial (2 settings) - Loaded but unused  
       - wide_color_gamut, hdr_tone_mapping
       
    Driver uses hardcoded values instead of these XML settings.
    === -->

</vdd_settings>
"##;

    fn req(width: u32, height: u32, refresh: u32, gpu: &str) -> VddEnableRequest {
        VddEnableRequest {
            width,
            height,
            refresh_hz: refresh,
            gpu_friendly_name: gpu.to_string(),
        }
    }

    fn sample() -> VddEnableRequest {
        req(7680, 720, 60, "NVIDIA GeForce RTX 4090")
    }

    fn base_doc(body: &str) -> String {
        format!("<vdd_settings>\n{body}</vdd_settings>\n")
    }

    // ----- request validation ------------------------------------------------

    #[test]
    fn request_validation_enforces_bounds_and_gpu_rules() {
        assert!(validate_enable_request(&req(640, 360, 30, "GPU")).is_ok());
        assert!(validate_enable_request(&req(7680, 4320, 240, "GPU")).is_ok());
        assert!(validate_enable_request(&req(7680, 720, 60, &"x".repeat(200))).is_ok());
        assert!(validate_enable_request(&req(1920, 1080, 60, "Intel(R) UHD Graphics 630")).is_ok());

        let bad = [
            req(639, 360, 60, "GPU"),    // width below minimum
            req(7696, 720, 60, "GPU"),   // width above maximum
            req(1084, 720, 60, "GPU"),   // width not a multiple of 8
            req(1920, 352, 60, "GPU"),   // height below minimum
            req(1920, 4328, 60, "GPU"),  // height above maximum
            req(1920, 724, 60, "GPU"),   // height not a multiple of 8
            req(1920, 1080, 29, "GPU"),  // refresh too low
            req(1920, 1080, 241, "GPU"), // refresh too high
            req(1920, 1080, 60, ""),     // empty GPU
            req(1920, 1080, 60, "   "),  // blank GPU
            req(1920, 1080, 60, "default"),
            req(1920, 1080, 60, "DEFAULT"),
            req(1920, 1080, 60, "bad\nname"),
            req(1920, 1080, 60, "bad\tname"),
            req(1920, 1080, 60, &"x".repeat(201)),
        ];
        for request in bad {
            assert!(
                validate_enable_request(&request).is_err(),
                "should reject {request:?}"
            );
        }
    }

    #[test]
    fn request_serde_uses_the_documented_field_names() {
        let request = sample();
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"width":7680,"height":720,"refresh_hz":60,"gpu_friendly_name":"NVIDIA GeForce RTX 4090"}"#
        );
        let parsed: VddEnableRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.width, request.width);
        assert_eq!(parsed.height, request.height);
        assert_eq!(parsed.refresh_hz, request.refresh_hz);
        assert_eq!(parsed.gpu_friendly_name, request.gpu_friendly_name);
        assert_eq!(
            serde_json::to_string(&VddProtocol::LegacyColon).unwrap(),
            "\"legacy_colon\""
        );
        assert_eq!(
            serde_json::to_string(&VddProtocol::Auto).unwrap(),
            "\"auto\""
        );
    }

    // ----- command formatting / protocol selection ---------------------------

    #[test]
    fn upstream_commands_are_formatted_like_the_driver_expects() {
        let request = sample();
        assert_eq!(
            set_gpu_command_for_pipe("NVIDIA GeForce RTX 4090").as_deref(),
            Some("SETGPU \"NVIDIA GeForce RTX 4090\"")
        );
        assert_eq!(
            set_gpu_command_for_pipe("AMD Radeon(TM) Graphics").as_deref(),
            Some("SETGPU \"AMD Radeon(TM) Graphics\"")
        );
        assert_eq!(set_display_count_command(1), "SETDISPLAYCOUNT 1");
        assert_eq!(set_display_count_command(0), "SETDISPLAYCOUNT 0");
        assert_eq!(PING_COMMAND, "PING");
        assert_eq!(RELOAD_DRIVER_COMMAND, "RELOAD_DRIVER");

        assert_eq!(
            VddProtocol::Upstream.enable_commands(&request),
            vec![
                "SETGPU \"NVIDIA GeForce RTX 4090\"".to_string(),
                "SETDISPLAYCOUNT 1".to_string(),
                "RELOAD_DRIVER".to_string(),
            ]
        );
        assert_eq!(
            VddProtocol::Upstream.disable_commands(),
            vec!["SETDISPLAYCOUNT 0".to_string(), "RELOAD_DRIVER".to_string()]
        );
    }

    #[test]
    fn legacy_colon_commands_are_isolated_from_upstream() {
        let request = sample();
        assert_eq!(
            VddProtocol::LegacyColon.enable_commands(&request),
            vec!["DISPLAY_COUNT:1".to_string(), "RELOAD_DRIVER".to_string()]
        );
        assert_eq!(
            VddProtocol::LegacyColon.disable_commands(),
            vec!["DISPLAY_COUNT:0".to_string(), "RELOAD_DRIVER".to_string()]
        );
        for command in VddProtocol::LegacyColon
            .enable_commands(&request)
            .iter()
            .chain(VddProtocol::LegacyColon.disable_commands().iter())
        {
            assert!(
                !command.contains("SETGPU"),
                "legacy must not emit {command}"
            );
            assert!(
                !command.contains("SETDISPLAYCOUNT"),
                "legacy must not emit {command}"
            );
            if command.starts_with("DISPLAY_COUNT") {
                assert_eq!(command.matches(':').count(), 1);
            }
        }
        // The legacy dialect never uses the upstream GPU command even when a
        // GPU name is present.
        assert!(
            VddProtocol::LegacyColon
                .enable_commands(&request)
                .iter()
                .all(|c| !c.contains("RTX"))
        );
    }

    #[test]
    fn all_commands_fit_the_driver_buffer_and_gpu_name_boundary_is_respected() {
        assert_eq!(MAX_PIPE_COMMAND_UTF16_UNITS, 126);
        // `SETGPU "` + name + `"` <= 126 UTF-16 units -> name <= 117 units.
        let max_name = MAX_PIPE_COMMAND_UTF16_UNITS - "SETGPU \"".len() - 1;
        assert_eq!(max_name, 117);
        let fits = "x".repeat(max_name);
        let command = set_gpu_command_for_pipe(&fits).expect("117-unit name fits exactly");
        assert_eq!(command.encode_utf16().count(), 126);
        assert!(command.starts_with("SETGPU \"") && command.ends_with('"'));
        assert!(set_gpu_command_for_pipe(&"x".repeat(max_name + 1)).is_none());

        // UTF-16 units, not bytes and not chars: a non-BMP character counts twice.
        let emoji = "😀";
        assert_eq!(emoji.encode_utf16().count(), 2);
        assert!(set_gpu_command_for_pipe(&emoji.repeat(58)).is_some());
        assert!(set_gpu_command_for_pipe(&emoji.repeat(59)).is_none());

        // A 200-char GPU name is valid, but its SETGPU command is skipped while
        // the remaining commands are still generated and fit.
        let long_request = req(7680, 720, 60, &"G".repeat(200));
        assert!(validate_enable_request(&long_request).is_ok());
        assert_eq!(
            VddProtocol::Upstream.enable_commands(&long_request),
            vec!["SETDISPLAYCOUNT 1".to_string(), "RELOAD_DRIVER".to_string()]
        );
        for command in VddProtocol::Upstream
            .enable_commands(&sample())
            .iter()
            .chain(VddProtocol::Upstream.disable_commands().iter())
        {
            assert!(
                command.encode_utf16().count() <= MAX_PIPE_COMMAND_UTF16_UNITS,
                "command too long: {command}"
            );
        }
    }

    #[test]
    fn protocol_parsing_and_wire_names() {
        assert_eq!(VddProtocol::parse("upstream"), Some(VddProtocol::Upstream));
        assert_eq!(VddProtocol::parse("official"), Some(VddProtocol::Upstream));
        assert_eq!(VddProtocol::parse("legacy"), Some(VddProtocol::LegacyColon));
        assert_eq!(
            VddProtocol::parse("LEGACY_COLON"),
            Some(VddProtocol::LegacyColon)
        );
        assert_eq!(
            VddProtocol::parse(" colon "),
            Some(VddProtocol::LegacyColon)
        );
        assert_eq!(VddProtocol::parse("auto"), Some(VddProtocol::Auto));
        assert_eq!(VddProtocol::parse(""), Some(VddProtocol::Auto));
        assert_eq!(VddProtocol::parse("nope"), None);
        assert_eq!(VddProtocol::Upstream.resolve(), VddProtocol::Upstream);
        assert_eq!(VddProtocol::LegacyColon.resolve(), VddProtocol::LegacyColon);
        assert_eq!(VddProtocol::Upstream.wire_name(), "upstream");
        assert_eq!(VddProtocol::LegacyColon.wire_name(), "legacy");
        assert_eq!(VddProtocol::Auto.wire_name(), "auto");
    }

    // ----- XML editing -------------------------------------------------------

    #[test]
    fn official_fixture_matches_the_upstream_loader_model() {
        let cfg = parse_effective(OFFICIAL_XML).expect("vendor XML parses");
        assert_eq!(cfg.count, Some(1));
        assert_eq!(cfg.friendlyname.as_deref(), Some("default"));
        assert_eq!(
            cfg.direct,
            vec![(1920, 1080, 60), (2560, 1440, 60), (3840, 2160, 60)]
        );
        assert_eq!(cfg.global_rates, vec![60, 90, 120, 144, 165, 240]);
        assert!(OFFICIAL_XML.contains("<edid_integration>"));
        assert!(OFFICIAL_XML.contains("=== COLOR FORMAT CONFIGURATION ==="));
    }

    #[test]
    fn enable_rewrites_only_the_managed_sections() {
        let request = req(7680, 720, 72, "NVIDIA GeForce RTX 4090");
        let out = apply_enable_to_xml(OFFICIAL_XML, &request).unwrap();
        let cfg = parse_effective(&out).unwrap();
        assert_eq!(cfg.count, Some(1));
        assert_eq!(cfg.friendlyname.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(cfg.direct, vec![(7680, 720, 72)]);
        assert_eq!(cfg.pairs, vec![(7680, 720)]);
        // Global refresh rates belong to an unrelated section and are preserved;
        // the driver still publishes the direct mode first.
        assert_eq!(cfg.global_rates, vec![60, 90, 120, 144, 165, 240]);
        assert_eq!(out.matches("<resolution>").count(), 1);
        assert_eq!(out.matches("<monitors>").count(), 1);
        assert_eq!(out.matches("<friendlyname>").count(), 1);

        for needle in [
            "<?xml version='1.0' encoding='utf-8'?>",
            "<!-- === COLOR FORMAT CONFIGURATION === -->",
            "<HDRPlus>false</HDRPlus>",
            "<CursorMaxX>128</CursorMaxX>",
            "<D3D12SwapChain>true</D3D12SwapChain>",
            "<edid_profile_path>EDID/monitor_profile.xml</edid_profile_path>",
            "<g_refresh_rate>240</g_refresh_rate>",
            "NOTE: XorCursorSupportLevel has implementation bug",
        ] {
            assert!(out.contains(needle), "missing unrelated content: {needle}");
        }
        // Comments outside the managed containers survive unchanged.
        assert_eq!(
            out.matches("<!--").count(),
            OFFICIAL_XML.matches("<!--").count()
        );
        // Idempotent: running enable again with the same request is a no-op.
        assert_eq!(apply_enable_to_xml(&out, &request).unwrap(), out);
    }

    #[test]
    fn gpu_name_is_xml_escaped_and_roundtrips() {
        let request = req(1920, 1080, 60, "A&B <GPU> \"X\" 'Y'");
        let out = apply_enable_to_xml(OFFICIAL_XML, &request).unwrap();
        assert!(
            out.contains("A&amp;B &lt;GPU&gt; &quot;X&quot;"),
            "escaped name missing: {out}"
        );
        assert!(!out.contains("<GPU>"));
        let cfg = parse_effective(&out).unwrap();
        assert_eq!(
            cfg.friendlyname.as_deref(),
            Some(request.gpu_friendly_name.as_str())
        );
        // The escaped document also satisfies the stricter transform validation.
        assert_eq!(apply_enable_to_xml(&out, &request).unwrap(), out);
    }

    #[test]
    fn disable_only_changes_monitor_count() {
        let out = apply_disable_to_xml(OFFICIAL_XML).unwrap();
        let cfg = parse_effective(&out).unwrap();
        assert_eq!(cfg.count, Some(0));
        assert_eq!(cfg.friendlyname.as_deref(), Some("default"));
        assert_eq!(
            cfg.direct,
            vec![(1920, 1080, 60), (2560, 1440, 60), (3840, 2160, 60)]
        );
        assert!(out.contains("<count>0</count>"));
        assert!(!out.contains("<count>1</count>"));
        // The GPU and resolutions containers are byte-identical to the original.
        let gpu_block = OFFICIAL_XML
            .split("<gpu>")
            .nth(1)
            .unwrap()
            .split("</gpu>")
            .next()
            .unwrap();
        assert!(out.contains(&format!("<gpu>{gpu_block}</gpu>")));
        let resolutions_block = OFFICIAL_XML
            .split("<resolutions>")
            .nth(1)
            .unwrap()
            .split("</resolutions>")
            .next()
            .unwrap();
        assert!(out.contains(&format!("<resolutions>{resolutions_block}</resolutions>")));
        // Idempotent, and enabling again after disable restores count 1.
        assert_eq!(apply_disable_to_xml(&out).unwrap(), out);
        let enabled = apply_enable_to_xml(&out, &sample()).unwrap();
        assert_eq!(parse_effective(&enabled).unwrap().count, Some(1));
    }

    #[test]
    fn missing_sections_are_inserted_and_other_content_is_preserved() {
        let xml = "<vdd_settings>\n    <colour>\n        <HDRPlus>false</HDRPlus>\n    </colour>\n</vdd_settings>\n";
        let out = apply_enable_to_xml(xml, &sample()).unwrap();
        assert!(out.contains("<HDRPlus>false</HDRPlus>"));
        assert!(out.starts_with("<vdd_settings>"));
        let cfg = parse_effective(&out).unwrap();
        assert_eq!(cfg.count, Some(1));
        assert_eq!(cfg.friendlyname.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(cfg.direct, vec![(7680, 720, 60)]);
        assert!(out.find("<monitors>").unwrap() < out.find("</vdd_settings>").unwrap());
        assert_eq!(apply_enable_to_xml(&out, &sample()).unwrap(), out);
    }

    #[test]
    fn compact_and_self_closing_documents_are_supported() {
        let compact = "<vdd_settings><gpu><friendlyname>old</friendlyname></gpu></vdd_settings>";
        let out = apply_enable_to_xml(compact, &sample()).unwrap();
        let cfg = parse_effective(&out).unwrap();
        assert_eq!(cfg.count, Some(1));
        assert_eq!(cfg.direct, vec![(7680, 720, 60)]);
        assert_eq!(cfg.friendlyname.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(apply_enable_to_xml(&out, &sample()).unwrap(), out);

        let self_closing =
            "<vdd_settings>\n    <monitors/>\n    <gpu/>\n    <resolutions/>\n</vdd_settings>\n";
        let out = apply_enable_to_xml(self_closing, &sample()).unwrap();
        let cfg = parse_effective(&out).unwrap();
        assert_eq!(cfg.count, Some(1));
        assert_eq!(cfg.friendlyname.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(cfg.direct, vec![(7680, 720, 60)]);
        assert!(!out.contains("<monitors/>"));
        assert!(!out.contains("<gpu/>"));
        assert!(!out.contains("<resolutions/>"));
        // Disabling a self-closed monitors container also works.
        let disabled = apply_disable_to_xml("<vdd_settings><monitors/></vdd_settings>").unwrap();
        assert_eq!(parse_effective(&disabled).unwrap().count, Some(0));
    }

    #[test]
    fn duplicate_sections_are_collapsed() {
        let xml = base_doc(concat!(
            "    <monitors><count>2</count></monitors>\n",
            "    <monitors><count>3</count></monitors>\n",
            "    <gpu><friendlyname>a</friendlyname></gpu>\n",
            "    <gpu><friendlyname>b</friendlyname></gpu>\n",
            "    <resolutions>\n",
            "        <resolution><width>1920</width><height>1080</height><refresh_rate>60</refresh_rate></resolution>\n",
            "    </resolutions>\n",
            "    <resolutions>\n",
            "        <resolution><width>1280</width><height>720</height><refresh_rate>60</refresh_rate></resolution>\n",
            "    </resolutions>\n",
        ));
        let out = apply_enable_to_xml(&xml, &sample()).unwrap();
        let cfg = parse_effective(&out).unwrap();
        assert_eq!(cfg.count, Some(1));
        assert_eq!(cfg.friendlyname.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(cfg.direct, vec![(7680, 720, 60)]);
        assert_eq!(out.matches("<monitors>").count(), 1);
        assert_eq!(out.matches("<gpu>").count(), 1);
        assert_eq!(out.matches("<resolutions>").count(), 1);
        assert_eq!(out.matches("<resolution>").count(), 1);
    }

    #[test]
    fn malformed_or_incompatible_documents_are_rejected() {
        let bad_docs = [
            "",
            "<vdd_settings><monitors>",
            "<other><monitors><count>1</count></monitors></other>",
            "<vdd_settings/>",
            // A stray semantic leaf the driver would read with its unscoped loader.
            "<vdd_settings><extra><count>abc</count></extra></vdd_settings>",
            "<vdd_settings><extra><refresh_rate>60</refresh_rate></extra></vdd_settings>",
            "<vdd_settings><monitors><count>1</count></monitors></vdd_settings><junk/>",
        ];
        for xml in bad_docs {
            let result = apply_enable_to_xml(xml, &sample());
            assert!(
                result.is_err(),
                "expected error for {xml:?}, got {result:?}"
            );
        }
        // Disable without a monitors section is a configuration error.
        assert!(apply_disable_to_xml("<vdd_settings><gpu/></vdd_settings>").is_err());
        // A request failing validation is rejected before any XML processing.
        let invalid = req(1920, 1080, 60, "");
        assert!(apply_enable_to_xml(OFFICIAL_XML, &invalid).is_err());
    }

    // ----- config file I/O: backups, atomic write, verify ---------------------

    #[test]
    fn atomic_write_backs_up_and_verifies() {
        let dir = std::env::temp_dir().join(format!(
            "displaystretch-vdd-test-{}-{}",
            std::process::id(),
            unique_nonce()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vdd_settings.xml");
        fs::write(&path, OFFICIAL_XML.as_bytes()).unwrap();

        let request = sample();
        let applied = apply_enable_config_file(&path, &request).unwrap();
        let backup = applied.backup.expect("a rewrite creates a backup");
        assert_eq!(
            fs::read(&backup).unwrap(),
            OFFICIAL_XML.as_bytes(),
            "backup must hold the original bytes"
        );
        assert!(
            backup
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("vdd_settings.xml.bak-")
        );
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(
            written,
            apply_enable_to_xml(OFFICIAL_XML, &request).unwrap()
        );
        assert_eq!(
            parse_effective(&written).unwrap().direct,
            vec![(7680, 720, 60)]
        );

        // Same content again: no rewrite, no extra backup, no extra files.
        let before = fs::read_dir(&dir).unwrap().count();
        let again = apply_enable_config_file(&path, &request).unwrap();
        assert!(again.backup.is_none());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), before);

        // Disable rewrites once more and creates a second, distinct backup.
        let disabled = apply_disable_config_file(&path).unwrap();
        let backup2 = disabled.backup.expect("disable rewrites the file");
        assert_ne!(backup2, backup);
        assert_eq!(fs::read(&backup2).unwrap(), written.as_bytes());
        let on_disk = fs::read_to_string(&path).unwrap();
        assert_eq!(parse_effective(&on_disk).unwrap().count, Some(0));
        let leftovers: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_errors_are_reported_without_touching_files() {
        let missing = std::env::temp_dir().join(format!(
            "displaystretch-vdd-missing-{}-{}.xml",
            std::process::id(),
            unique_nonce()
        ));
        assert!(apply_enable_config_file(&missing, &sample()).is_err());
        assert!(apply_disable_config_file(&missing).is_err());
        assert!(!missing.exists());

        let dir = std::env::temp_dir().join(format!(
            "displaystretch-vdd-badxml-{}-{}",
            std::process::id(),
            unique_nonce()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vdd_settings.xml");
        let malformed = b"<vdd_settings><monitors>";
        fs::write(&path, malformed).unwrap();
        assert!(apply_enable_config_file(&path, &sample()).is_err());
        assert_eq!(
            fs::read(&path).unwrap(),
            malformed,
            "invalid XML must not be rewritten"
        );
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["vdd_settings.xml".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utc_timestamp_formatting_matches_known_dates() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "19700101-000000");
        assert_eq!(
            format_utc_timestamp(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "20000229-000000"
        );
        assert_eq!(
            format_utc_timestamp(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "20231114-221320"
        );
    }

    // ----- helper argument parsing -------------------------------------------

    #[test]
    fn helper_parameters_roundtrip_through_parser() {
        let request = req(7680, 720, 75, "NVIDIA GeForce RTX 4090 & \"quoted\"");
        let params = helper_parameters_for_apply(&request, VddProtocol::Upstream, None);
        assert!(
            params.is_ascii(),
            "helper parameters must be plain ASCII: {params}"
        );
        assert!(params.starts_with("--vdd-helper apply "));
        assert!(
            !params.contains("RTX"),
            "raw GPU name must not be on the command line"
        );
        let args: Vec<String> = params.split(' ').map(str::to_string).collect();
        assert_eq!(args[0], "--vdd-helper");
        let parsed = parse_helper_invocation(&args[1..]).unwrap();
        assert_eq!(parsed.action, HelperAction::Apply);
        assert_eq!(parsed.protocol, VddProtocol::Upstream);
        assert!(parsed.result_path.is_none());
        let parsed_request = parsed.request.unwrap();
        assert_eq!(
            (
                parsed_request.width,
                parsed_request.height,
                parsed_request.refresh_hz
            ),
            (7680, 720, 75)
        );
        assert_eq!(parsed_request.gpu_friendly_name, request.gpu_friendly_name);

        let legacy_params = helper_parameters_for_apply(&request, VddProtocol::LegacyColon, None);
        let legacy_args: Vec<String> = legacy_params.split(' ').map(str::to_string).collect();
        let parsed = parse_helper_invocation(&legacy_args[1..]).unwrap();
        assert_eq!(parsed.protocol, VddProtocol::LegacyColon);
        assert_eq!(
            parsed.request.unwrap().gpu_friendly_name,
            request.gpu_friendly_name
        );

        // `--flag=value` spelling is accepted too.
        let parsed = parse_helper_invocation(&[
            "apply".into(),
            "--vdd-width=1920".into(),
            "--vdd-height=1080".into(),
            "--vdd-refresh=60".into(),
            format!("--vdd-gpu-hex={}", hex_encode(b"GPU")),
            "--vdd-protocol=legacy".into(),
        ])
        .unwrap();
        assert_eq!(parsed.protocol, VddProtocol::LegacyColon);
        assert_eq!(parsed.request.unwrap().width, 1920);
    }

    #[test]
    fn helper_argument_validation_rejects_bad_input() {
        let apply = |extra: &[&str]| {
            let mut args = vec!["apply".to_string()];
            args.extend(extra.iter().map(|s| s.to_string()));
            parse_helper_invocation(&args)
        };
        assert!(parse_helper_invocation(&[]).is_err());
        assert!(parse_helper_invocation(&["bogus".into()]).is_err());
        assert!(apply(&[]).is_err());
        assert!(
            apply(&[
                "--vdd-width",
                "1920",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60"
            ])
            .is_err()
        );
        assert!(
            apply(&[
                "--vdd-width",
                "1920",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                "zz"
            ])
            .is_err()
        );
        assert!(
            apply(&[
                "--vdd-width",
                "abc",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                "475055"
            ])
            .is_err()
        );
        assert!(
            apply(&[
                "--vdd-width",
                "1920",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                "ff"
            ])
            .is_err()
        );
        assert!(
            apply(&[
                "--vdd-width",
                "1920",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                "00"
            ])
            .is_err()
        );
        assert!(
            apply(&[
                "--vdd-width",
                "1919",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                hex_encode(b"GPU").as_str()
            ])
            .is_err()
        );
        assert!(
            apply(&[
                "--vdd-width",
                "1920",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                hex_encode(b"GPU").as_str(),
                "--bogus",
                "1"
            ])
            .is_err()
        );
        assert!(
            apply(&[
                "--vdd-width",
                "1920",
                "--vdd-width",
                "1920",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                hex_encode(b"GPU").as_str()
            ])
            .is_err()
        );
        assert!(apply(&["--vdd-width"]).is_err());
        assert!(apply(&["--vdd-protocol", "weird"]).is_err());
        assert!(
            apply(&[
                "--vdd-width",
                "1920",
                "--vdd-height",
                "1080",
                "--vdd-refresh",
                "60",
                "--vdd-gpu-hex",
                hex_encode(b"GPU").as_str()
            ])
            .is_ok()
        );
        assert!(
            parse_helper_invocation(&["disable".into(), "--vdd-width".into(), "1920".into()])
                .is_err()
        );
        assert!(
            parse_helper_invocation(&["probe".into(), "--vdd-result-hex".into(), "00".into()])
                .is_err()
        );
        assert!(parse_helper_invocation(&["probe".into()]).is_ok());
        assert!(
            parse_helper_invocation(&["disable".into(), "--vdd-protocol".into(), "legacy".into()])
                .is_ok()
        );
    }

    #[test]
    fn run_helper_from_args_is_dormant_without_the_flag() {
        let args: Vec<String> = vec!["displaystretch.exe".into(), "--other".into()];
        assert_eq!(run_helper_from_args(&args), None);
        let args: Vec<String> = vec![
            "displaystretch.exe".into(),
            "--vdd-helper".into(),
            "bogus-action".into(),
        ];
        assert_eq!(run_helper_from_args(&args), Some(HELPER_EXIT_INVALID_ARGS));
        let args: Vec<String> = vec!["displaystretch.exe".into(), "--vdd-helper".into()];
        assert_eq!(run_helper_from_args(&args), Some(HELPER_EXIT_INVALID_ARGS));
        let args: Vec<String> = vec![
            "displaystretch.exe".into(),
            "--vdd-helper".into(),
            "apply".into(),
            "--vdd-width".into(),
            "1920".into(),
        ];
        assert_eq!(run_helper_from_args(&args), Some(HELPER_EXIT_INVALID_ARGS));
    }

    #[test]
    fn result_file_paths_are_confined_to_the_temp_directory() {
        let good = std::env::temp_dir().join(format!(
            "displaystretch-vdd-unit-{}.txt",
            std::process::id()
        ));
        assert_eq!(safe_result_path(&good).as_deref(), Some(good.as_path()));

        let wrong_prefix = std::env::temp_dir().join("other-vdd-result.txt");
        assert!(safe_result_path(&wrong_prefix).is_none());
        let wrong_suffix = std::env::temp_dir().join("displaystretch-vdd-unit.log");
        assert!(safe_result_path(&wrong_suffix).is_none());
        let outside = std::env::temp_dir()
            .parent()
            .unwrap()
            .join("displaystretch-vdd-escape.txt");
        assert!(safe_result_path(&outside).is_none());
        let traversal = std::env::temp_dir()
            .join("..")
            .join("displaystretch-vdd-escape.txt");
        assert!(safe_result_path(&traversal).is_none());

        let encoded = hex_encode(good.as_os_str().to_string_lossy().as_bytes());
        assert_eq!(decode_result_path(&encoded).unwrap(), good);
        assert!(decode_result_path("abc").is_err());
        assert!(decode_result_path("00").is_err());

        assert_eq!(
            hex_decode(&hex_encode("RTX 4090 ✓".as_bytes())).unwrap(),
            "RTX 4090 ✓".as_bytes()
        );
        assert_eq!(hex_encode(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
        assert!(hex_decode("abc").is_none());
        assert!(hex_decode("zz").is_none());
        assert!(hex_decode("").is_none());
    }

    // ----- pipe transport against in-process mock servers --------------------

    fn test_pipe_name() -> String {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        format!(
            r"\\.\pipe\DisplayStretchVddTest-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Minimal stand-in for the upstream driver's pipe server: one connection,
    /// one UTF-16LE ReadFile, optional narrow reply, Disconnect, Close.
    fn spawn_mock_pipe_server(
        name: String,
        reply: &'static [u8],
        hold_before_reply: Duration,
    ) -> std::thread::JoinHandle<Option<String>> {
        use windows::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
            PIPE_TYPE_MESSAGE, PIPE_WAIT,
        };
        std::thread::spawn(move || {
            let name_w = wide_str(&name);
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(name_w.as_ptr()),
                    windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                    1,
                    512,
                    512,
                    0,
                    None,
                )
            };
            if handle.is_invalid() {
                return None;
            }
            // ERROR_PIPE_CONNECTED is fine: the client was already there.
            let _ = unsafe { ConnectNamedPipe(handle, None) };
            let mut buffer = vec![0u8; 512];
            let mut read = 0u32;
            let read_ok = unsafe {
                raw_io::ReadFile(
                    handle.0,
                    buffer.as_mut_ptr() as *mut c_void,
                    buffer.len() as u32,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            let command = if read_ok != 0 && read > 0 {
                buffer.truncate(read as usize);
                let units: Vec<u16> = buffer
                    .chunks_exact(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                Some(String::from_utf16_lossy(&units))
            } else {
                None
            };
            if !hold_before_reply.is_zero() {
                std::thread::sleep(hold_before_reply);
            }
            if !reply.is_empty() && read_ok != 0 {
                let mut written = 0u32;
                let _ = unsafe {
                    raw_io::WriteFile(
                        handle.0,
                        reply.as_ptr() as *const c_void,
                        reply.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                // The real driver keeps the pipe instance open while the
                // client drains a reply. Closing immediately after WriteFile
                // can race the client's PeekNamedPipe and make the message
                // disappear with the instance, so hold it briefly.
                std::thread::sleep(Duration::from_millis(40));
            }
            let _ = unsafe { DisconnectNamedPipe(handle) };
            let _ = unsafe { CloseHandle(handle) };
            command
        })
    }

    #[test]
    fn pipe_ping_roundtrip_reads_pong_and_writes_utf16le_without_nul() {
        let name = test_pipe_name();
        let server = spawn_mock_pipe_server(name.clone(), b"PONG", Duration::ZERO);
        let reply = pipe_transaction_with(
            &name,
            PING_COMMAND,
            Duration::from_secs(2),
            Duration::from_secs(3),
        )
        .expect("mock PING transaction");
        assert_eq!(reply, b"PONG");
        assert!(is_pong(&reply));
        assert_eq!(server.join().unwrap().as_deref(), Some("PING"));

        // A missing reply is still a handled PING (upstream often discards it).
        let name = test_pipe_name();
        let server = spawn_mock_pipe_server(name.clone(), b"", Duration::ZERO);
        let outcome = ping_pipe_on(&name);
        assert!(outcome.reachable);
        assert!(!outcome.pong);
        assert!(outcome.error.is_none());
        assert_eq!(server.join().unwrap().as_deref(), Some("PING"));
    }

    #[test]
    fn pipe_commands_are_transmitted_verbatim_as_utf16le() {
        let command = "SETDISPLAYCOUNT 1";
        let name = test_pipe_name();
        let server = spawn_mock_pipe_server(name.clone(), b"", Duration::ZERO);
        let reply = pipe_transaction_with(
            &name,
            command,
            Duration::from_secs(2),
            Duration::from_secs(3),
        )
        .expect("mock SETDISPLAYCOUNT transaction");
        assert!(reply.is_empty());
        assert_eq!(server.join().unwrap().as_deref(), Some(command));

        // Non-ASCII command text survives the UTF-16LE encoding (mock reads it
        // back exactly; the real driver never receives non-ASCII commands from
        // this module because GPU names are only sent if they fit and internal
        // commands are ASCII).
        let unicode_command = "PING 图形";
        let name = test_pipe_name();
        let server = spawn_mock_pipe_server(name.clone(), b"PONG", Duration::ZERO);
        let reply = pipe_transaction_with(
            &name,
            unicode_command,
            Duration::from_secs(2),
            Duration::from_secs(3),
        )
        .expect("mock unicode transaction");
        assert_eq!(reply, b"PONG");
        assert_eq!(server.join().unwrap().as_deref(), Some(unicode_command));
    }

    #[test]
    fn pipe_transport_bounds_timeouts_and_reports_missing_pipes() {
        // Missing pipe → Connect error quickly.
        let missing = test_pipe_name();
        let start = Instant::now();
        let result = pipe_transaction_with(
            &missing,
            PING_COMMAND,
            Duration::from_millis(200),
            Duration::from_millis(300),
        );
        assert!(
            matches!(result, Err(PipeError::Connect { .. })),
            "got {result:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        let outcome = ping_pipe_on(&missing);
        assert!(!outcome.reachable);
        assert!(outcome.error.is_some());

        // A server that accepts but never finishes inside the budget → Timeout,
        // and ping_pipe_on reports it as not reachable with a diagnostic.
        let name = test_pipe_name();
        let server = spawn_mock_pipe_server(name.clone(), b"PONG", Duration::from_millis(450));
        let result = pipe_transaction_with(
            &name,
            PING_COMMAND,
            Duration::from_millis(500),
            Duration::from_millis(150),
        );
        assert!(
            matches!(result, Err(PipeError::Timeout { .. })),
            "got {result:?}"
        );
        let _ = server.join();

        let name = test_pipe_name();
        let server = spawn_mock_pipe_server(name.clone(), b"PONG", Duration::from_millis(900));
        let outcome = ping_pipe_on(&name);
        assert!(!outcome.reachable);
        assert!(outcome.error.is_some());
        let _ = server.join();

        // Commands longer than the driver's buffer are rejected without I/O.
        let too_long = "x".repeat(MAX_PIPE_COMMAND_UTF16_UNITS + 1);
        let result = pipe_transaction_with(
            &missing,
            &too_long,
            Duration::from_millis(10),
            Duration::from_millis(10),
        );
        assert!(matches!(result, Err(PipeError::Io(_))), "got {result:?}");
    }

    // ----- misc pure helpers --------------------------------------------------

    #[test]
    fn reply_decoding_handles_ascii_and_utf16le() {
        assert_eq!(reply_to_text(b"PONG\0\0"), "PONG");
        let utf16: Vec<u8> = "PONG"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(reply_to_text(&utf16), "PONG");
        assert!(is_pong(&utf16));
        assert!(is_pong(b"pong\n"));
        assert!(!is_pong(b""));
        assert!(!is_pong(b"ERROR"));
        assert_eq!(reply_to_text(b"\0\0"), "");
        assert_eq!(reply_to_text(&[]), "");
    }
}
