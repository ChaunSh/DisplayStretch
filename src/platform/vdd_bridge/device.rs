//! PnP operations for the exact hardware IDs in the embedded MttVDD INF.
//! Neither a monitor's friendly name nor a leftover driver file identifies a device.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{ERROR_INVALID_DATA, ERROR_NO_MORE_ITEMS};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::SystemInformation::{
    GetNativeSystemInfo, GetSystemDirectoryW, GetSystemWindowsDirectoryW,
    PROCESSOR_ARCHITECTURE_AMD64, SYSTEM_INFO,
};
use windows::core::{BOOL, GUID, PCWSTR, w};

use super::{VDD_CONFIG_DIR, VDD_CONFIG_PATH, VddEnableRequest, wide_os_str, wide_str};
use crate::model::DeviceKind;
use crate::platform::display_topo;

const HARDWARE_ID: &str = r"Root\MttVDD";
const DISPLAY_CLASS: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
const PACKAGE: [(&str, &[u8]); 3] = [
    (
        "MttVDD.inf",
        include_bytes!("../../../assets/vdd/x64/MttVDD.inf"),
    ),
    (
        "MttVDD.cat",
        include_bytes!("../../../assets/vdd/x64/MttVDD.cat"),
    ),
    (
        "MttVDD.dll",
        include_bytes!("../../../assets/vdd/x64/MttVDD.dll"),
    ),
];
const SETTINGS: &[u8] = include_bytes!("../../../assets/vdd/x64/vdd_settings.xml");
pub const LICENSE: &str = include_str!("../../../assets/vdd/LICENSE.txt");

pub(super) fn supports_package() -> bool {
    let mut info = SYSTEM_INFO::default();
    unsafe {
        GetNativeSystemInfo(&mut info);
        info.Anonymous.Anonymous.wProcessorArchitecture == PROCESSOR_ARCHITECTURE_AMD64
    }
}

struct DeviceList(HDEVINFO);
impl Drop for DeviceList {
    fn drop(&mut self) {
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn device_data() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}

fn property(
    list: HDEVINFO,
    data: &SP_DEVINFO_DATA,
    key: SETUP_DI_REGISTRY_PROPERTY,
) -> Result<Vec<String>> {
    let mut length = 0;
    let mut bytes = vec![0u8; 512];
    loop {
        let result = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                list,
                data,
                key,
                None,
                Some(&mut bytes),
                Some(&mut length),
            )
        };
        match result {
            Ok(()) => break,
            Err(e) if e.code() == ERROR_INVALID_DATA.to_hresult() => return Ok(Vec::new()),
            Err(_) if length as usize > bytes.len() && length <= 65536 => {
                bytes.resize(length as usize, 0)
            }
            Err(e) => return Err(e.into()),
        }
    }
    let units: Vec<_> = bytes[..length as usize]
        .chunks_exact(2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .collect();
    Ok(units
        .split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect())
}

struct Adapter {
    instance: u32,
    hardware_id: String,
    state: State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Unbound,
    Running,
    Standby,
    Problem(u32),
}

fn adapter() -> Result<Option<Adapter>> {
    // Include unbound ROOT nodes so a partial installation is repairable.
    let list = DeviceList(unsafe {
        SetupDiGetClassDevsW(None, w!("ROOT"), None, DIGCF_PRESENT | DIGCF_ALLCLASSES)?
    });
    let mut found = None;
    for index in 0.. {
        let mut data = device_data();
        if let Err(e) = unsafe { SetupDiEnumDeviceInfo(list.0, index, &mut data) } {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                break;
            }
            return Err(e.into());
        }
        let ids = property(list.0, &data, SPDRP_HARDWAREID)?;
        let Some(hardware_id) = ids
            .into_iter()
            .find(|s| s.eq_ignore_ascii_case(HARDWARE_ID) || s.eq_ignore_ascii_case("MttVDD"))
        else {
            continue;
        };
        ensure!(
            found.is_none(),
            "检测到多个 MttVDD 设备，请先在设备管理器中确认要保留的设备。"
        );
        let mut flags = CM_DEVNODE_STATUS_FLAGS::default();
        let mut problem = CM_PROB::default();
        let result = unsafe { CM_Get_DevNode_Status(&mut flags, &mut problem, data.DevInst, 0) };
        ensure!(
            result == CR_SUCCESS,
            "无法读取 MttVDD 状态（CM {}）",
            result.0
        );
        let state = if property(list.0, &data, SPDRP_DRIVER)?.is_empty() {
            State::Unbound
        } else {
            ensure!(
                data.ClassGuid == DISPLAY_CLASS,
                "MttVDD 设备类别异常，已停止操作。"
            );
            if problem == CM_PROB_DISABLED {
                State::Standby
            } else if flags.0 & DN_STARTED.0 != 0 && flags.0 & DN_HAS_PROBLEM.0 == 0 {
                State::Running
            } else {
                State::Problem(problem.0)
            }
        };
        found = Some(Adapter {
            instance: data.DevInst,
            hardware_id,
            state,
        });
    }
    Ok(found)
}

pub(super) fn status() -> Result<Option<State>> {
    Ok(adapter()?.map(|a| a.state))
}

fn require_adapter() -> Result<Adapter> {
    adapter()?.context("找不到 MttVDD 设备，请先安装驱动。")
}

fn protect_primary() -> Result<()> {
    let displays = display_topo::enumerate_displays();
    ensure!(
        displays
            .iter()
            .any(|d| d.is_primary && !d.is_vdd && d.device_kind != DeviceKind::Virtual),
        "未找到可用的实体主屏。请先将内屏或外接显示器设为主屏，再操作虚拟屏。"
    );
    Ok(())
}

fn wait_for_state(expected: State) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        let current = status()?;
        if current == Some(expected) {
            return Ok(());
        }
        ensure!(
            Instant::now() < until,
            "等待 MttVDD 状态变化超时（当前 {current:?}），请在设备管理器中检查驱动。"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Persist the disabled state over a reboot. The driver stays in DriverStore.
pub(super) fn park() -> Result<()> {
    let Some(a) = adapter()? else { return Ok(()) };
    if matches!(a.state, State::Standby | State::Unbound) {
        return Ok(());
    }
    protect_primary()?;
    let result = unsafe { CM_Disable_DevNode(a.instance, CM_DISABLE_PERSIST) };
    ensure!(
        result == CR_SUCCESS,
        "无法停用 MttVDD（CM {}），请关闭使用虚拟屏的应用后重试。",
        result.0
    );
    wait_for_state(State::Standby)
}

fn enable() -> Result<()> {
    let a = require_adapter()?;
    if a.state == State::Standby {
        let result = unsafe { CM_Enable_DevNode(a.instance, 0) };
        ensure!(result == CR_SUCCESS, "无法启用 MttVDD（CM {}）", result.0);
    }
    // New installs may still be completing device start after UpdateDriver returns.
    wait_for_state(State::Running)?;
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let ping = super::ping_pipe_on(super::VDD_PIPE_NAME);
        if ping.reachable {
            return Ok(());
        }
        ensure!(
            Instant::now() < until,
            "MttVDD 控制管道未响应。{}",
            ping.error.unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn reject_link(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
        "为避免修改其他文件，无法使用重解析点 {}",
        path.display()
    );
    Ok(())
}

/// A disabled node can survive manual driver file removal. Check the
/// ServiceBinary location from the bundled INF before offering to wake it.
pub(super) fn check_standby_driver() -> Result<()> {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    ensure!(n > 0 && n < buf.len(), "无法定位 Windows 驱动目录。");
    let dll = PathBuf::from(OsString::from_wide(&buf[..n])).join(r"drivers\UMDF\MttVDD.dll");
    ensure!(dll.is_file(), "缺少 {}，请修复驱动。", dll.display());
    Ok(())
}

pub(super) fn check_config() -> Result<()> {
    reject_link(Path::new(VDD_CONFIG_DIR))?;
    let path = Path::new(VDD_CONFIG_PATH);
    reject_link(path)?;
    ensure!(
        path.metadata()?.len() <= 4 * 1024 * 1024,
        "VDD 配置文件过大"
    );
    let bytes = fs::read(path)?;
    let text = std::str::from_utf8(super::split_bom(&bytes))?;
    super::scan_layout(text).map_err(|e| anyhow!(e))?;
    Ok(())
}

/// A failed UMDF start already leaves the adapter offline. Preserve the
/// problem code for the next probe instead of masking it as normal standby.
fn park_after_attempt(started: bool) -> Result<()> {
    if !started && matches!(status(), Ok(Some(State::Problem(code))) if code != 0) {
        return Ok(());
    }
    park()
}

pub(super) fn activate(request: &VddEnableRequest) -> Result<()> {
    let state = require_adapter()?.state;
    ensure!(
        matches!(state, State::Standby | State::Running),
        "MttVDD 设备状态异常，请先修复驱动。"
    );
    protect_primary()?;
    check_config()?;
    let applied = super::apply_enable_config_file(Path::new(VDD_CONFIG_PATH), request)?;
    // UMDF loads XML at device add. Never send RELOAD_DRIVER to the bundled build.
    if applied.backup.is_some() && state == State::Running {
        park()?;
    }
    if let Err(e) = enable() {
        return match park_after_attempt(false) {
            Ok(()) => Err(e),
            Err(cleanup) => Err(anyhow!("{e:#}。回收虚拟屏失败，{cleanup:#}")),
        };
    }
    Ok(())
}

// Extract only embedded bytes into a new directory underneath the protected
// Windows directory. No INF path, command or certificate comes from the caller.
struct PackageDir(PathBuf);
impl PackageDir {
    fn extract() -> Result<Self> {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
        ensure!(n > 0 && n < buf.len(), "无法定位 Windows 系统目录");
        let dir = PathBuf::from(OsString::from_wide(&buf[..n]))
            .join(format!("DisplayStretch-VDD-{}", super::unique_nonce()));
        fs::create_dir(&dir).context("无法创建驱动暂存目录")?;
        let package = Self(dir);
        for (name, bytes) in PACKAGE {
            write_new(&package.0.join(name), bytes)?;
        }
        Ok(package)
    }
}

impl Drop for PackageDir {
    fn drop(&mut self) {
        for (name, _) in PACKAGE {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("无法创建 {}", path.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(path);
        return Err(e.into());
    }
    Ok(())
}

fn ensure_settings() -> Result<()> {
    let dir = Path::new(VDD_CONFIG_DIR);
    if !dir.try_exists()? {
        fs::create_dir(dir)?;
    }
    reject_link(dir)?;
    let path = Path::new(VDD_CONFIG_PATH);
    if !path.try_exists()? {
        write_new(path, SETTINGS)?;
    }
    check_config()
        .context("现有 VDD 配置无法读取，已保留原文件。请修正或移走 vdd_settings.xml 后重试")
}

fn register_root() -> Result<(DeviceList, SP_DEVINFO_DATA)> {
    let mut data = device_data();
    let mut ids = wide_str(HARDWARE_ID);
    ids.push(0); // REG_MULTI_SZ terminates with an extra NUL.
    let bytes: Vec<u8> = ids.into_iter().flat_map(u16::to_le_bytes).collect();
    unsafe {
        let list = DeviceList(SetupDiCreateDeviceInfoList(Some(&DISPLAY_CLASS), None)?);
        SetupDiCreateDeviceInfoW(
            list.0,
            w!("Display"),
            &DISPLAY_CLASS,
            PCWSTR::null(),
            None,
            DICD_GENERATE_ID,
            Some(&mut data),
        )?;
        SetupDiSetDeviceRegistryPropertyW(list.0, &mut data, SPDRP_HARDWAREID, Some(&bytes))?;
        SetupDiCallClassInstaller(DIF_REGISTERDEVICE, list.0, Some(&data))?;
        Ok((list, data))
    }
}

pub(super) fn install() -> Result<String> {
    ensure!(supports_package(), "内置驱动仅支持原生 x64 Windows。");
    protect_primary()?;
    let old = adapter()?;
    ensure_settings()?;
    let package = PackageDir::extract()?;
    let inf = wide_os_str(package.0.join("MttVDD.inf").as_os_str());
    let id = wide_str(old.as_ref().map_or(HARDWARE_ID, |a| a.hardware_id.as_str()));
    let mut created = if old.is_none() {
        Some(register_root().context("注册 MttVDD 设备失败")?)
    } else {
        None
    };
    let mut reboot = BOOL::default();
    // Leave ranking, publisher prompts and signature verification to Windows.
    let update = unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            None,
            PCWSTR(id.as_ptr()),
            PCWSTR(inf.as_ptr()),
            UPDATEDRIVERFORPLUGANDPLAYDEVICES_FLAGS(0),
            Some(&mut reboot),
        )
    };
    if let Err(e) = update {
        // Windows can bind a suitable package from DriverStore as soon as
        // DIF_REGISTERDEVICE runs. No better match is then a valid result.
        let already_bound = e.code() == ERROR_NO_MORE_ITEMS.to_hresult()
            && matches!(
                status(),
                Ok(Some(State::Running | State::Standby | State::Problem(_)))
            );
        if !already_bound {
            if let Some((list, data)) = &mut created {
                // Roll back only the device this invocation registered.
                unsafe { SetupDiRemoveDevice(list.0, data) }
                    .ok()
                    .with_context(|| format!("驱动安装失败（{e}），清理新设备也失败"))?;
            }
            return Err(e).context("Windows 未能安装 MttVDD，请检查驱动签名、系统策略和版本");
        }
    }
    drop(created);
    if reboot.as_bool() {
        park().context("驱动已安装，需重启 Windows。暂时无法停用设备")?;
        return Ok("驱动已安装，请重启 Windows 后重新检测。".into());
    }

    // Verify that the driver really starts, then leave no monitor on the
    // desktop. A driver that has never started must not look usable.
    if old.is_some() && status()? != Some(State::Standby) {
        park().context("重置 MttVDD 设备失败")?;
    }
    let started = enable();
    let parked = park_after_attempt(started.is_ok());
    parked.context("驱动已安装，但虚拟屏未能移除，请重试“移除虚拟屏”")?;
    started.context("驱动已安装，但启动验证失败")?;
    Ok("驱动已安装并进入待机。开始 A3 / B 输出时将自动启用虚拟屏。".into())
}
