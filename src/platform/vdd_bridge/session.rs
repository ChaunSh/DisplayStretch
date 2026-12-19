//! The elevated helper is scoped to one virtual output. No service, saved
//! credentials or second UAC prompt on stop. Parent death also ends the lease.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail, ensure};
use windows::Win32::Foundation::{HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetExitCodeProcess, INFINITE, OpenEventW,
    OpenProcess, PROCESS_SYNCHRONIZE, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{PCWSTR, w};

use super::{VddEnableRequest, device, wide_str};

fn owned(handle: HANDLE) -> OwnedHandle {
    // Called only with a freshly created, successful Win32 handle.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}
fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// Serialise registration, updates and running sessions, including other
/// instances of DisplayStretch. Acquired and released on the helper thread.
pub(super) struct DeviceLock(OwnedHandle);
impl DeviceLock {
    pub(super) fn acquire() -> Result<Self> {
        let handle =
            owned(unsafe { CreateMutexW(None, false, w!(r"Global\DisplayStretch.MttVDD"))? });
        let wait = unsafe { WaitForSingleObject(raw(&handle), 0) };
        ensure!(
            wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED,
            "另一项虚拟屏操作正在进行，请先停止其他 DisplayStretch 实例的输出。"
        );
        Ok(Self(handle))
    }
}
impl Drop for DeviceLock {
    fn drop(&mut self) {
        let _ = unsafe { ReleaseMutex(raw(&self.0)) };
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SessionId {
    pid: u32,
    nonce: u64,
}

impl SessionId {
    pub(super) fn parse(value: &str) -> Option<Self> {
        let (pid, nonce) = value.split_once('-')?;
        Some(Self {
            pid: pid.parse().ok()?,
            nonce: nonce.parse().ok()?,
        })
    }

    fn name(self, event: &str) -> Vec<u16> {
        wide_str(&format!(
            r"Local\DisplayStretch.VDD.{}.{}.{}",
            self.pid, self.nonce, event
        ))
    }

    fn create(self, event: &str) -> Result<OwnedHandle> {
        let name = self.name(event);
        Ok(owned(unsafe {
            CreateEventW(None, true, false, PCWSTR(name.as_ptr()))?
        }))
    }

    pub(super) fn run(self, request: &VddEnableRequest) -> Result<String> {
        let ready_name = self.name("ready");
        let stop_name = self.name("stop");
        let parent = owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, self.pid)? });
        let ready =
            owned(unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ready_name.as_ptr()))? });
        let stop = owned(unsafe {
            OpenEventW(
                SYNCHRONIZATION_SYNCHRONIZE,
                false,
                PCWSTR(stop_name.as_ptr()),
            )?
        });
        let handles = [raw(&stop), raw(&parent)];
        ensure!(
            unsafe { WaitForMultipleObjects(&handles, false, 0) } == WAIT_TIMEOUT,
            "虚拟屏启动请求已取消。"
        );
        device::activate(request)?;
        let waited = unsafe { SetEvent(raw(&ready)) }
            .map(|()| unsafe { WaitForMultipleObjects(&handles, false, INFINITE) });
        // Always park, including a failed signal/wait and an unexpected parent exit.
        device::park()?;
        let wait = waited?;
        ensure!(
            wait == WAIT_OBJECT_0 || wait.0 == WAIT_OBJECT_0.0 + 1,
            "等待停止信号失败。"
        );
        Ok("虚拟屏已从 Windows 显示设置移除，驱动已待机。".into())
    }
}

pub struct ManagedDisplay {
    stop: OwnedHandle,
    child: OwnedHandle,
    result: PathBuf,
}

impl ManagedDisplay {
    pub fn start(request: &VddEnableRequest) -> Result<Self> {
        super::validate_enable_request(request).map_err(|e| anyhow!(e))?;
        let id = SessionId {
            pid: std::process::id(),
            nonce: super::unique_nonce(),
        };
        let ready = id.create("ready")?;
        let stop = id.create("stop")?;
        let result = super::new_helper_result_path();
        let mut parameters =
            super::helper_parameters_for_apply(request, super::effective_protocol(), Some(&result));
        parameters.push_str(&format!(" --vdd-session {}-{}", id.pid, id.nonce));
        let child = owned(super::spawn_elevated_helper(&parameters)?);
        let session = Self {
            stop,
            child,
            result,
        };
        let wait = unsafe {
            WaitForMultipleObjects(
                &[raw(&session.child), raw(&ready)],
                false,
                super::HELPER_WAIT_TIMEOUT_MS,
            )
        };
        if wait.0 == WAIT_OBJECT_0.0 + 1 {
            return Ok(session);
        }
        if wait == WAIT_OBJECT_0 {
            session.outcome("启动")?;
            bail!("虚拟屏助手提前退出。");
        }
        // Drop signals stop even if Windows is still processing the PnP change.
        bail!("等待虚拟屏启动超时或失败，已请求助手回收虚拟屏。")
    }

    fn outcome(&self, action: &str) -> Result<()> {
        let mut code = 0;
        unsafe { GetExitCodeProcess(raw(&self.child), &mut code) }?;
        let message = super::take_result(&self.result);
        ensure!(
            code == 0,
            "{}",
            super::describe_helper_failure(code, message.as_deref(), action)
        );
        Ok(())
    }

    pub fn stop(self) -> Result<()> {
        unsafe { SetEvent(raw(&self.stop)) }.context("发送虚拟屏停止信号失败")?;
        ensure!(
            unsafe { WaitForSingleObject(raw(&self.child), 20000) } == WAIT_OBJECT_0,
            "等待移除虚拟屏超时，助手仍在处理。请稍后重新检测。"
        );
        self.outcome("移除虚拟屏")
    }
}

impl Drop for ManagedDisplay {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(raw(&self.stop)) };
    }
}
