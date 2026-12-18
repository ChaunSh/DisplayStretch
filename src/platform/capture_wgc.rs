//! Windows.Graphics.Capture (WGC) frame source with zero-copy D3D11 textures.
//!
//! [`CaptureSession`] wraps one `GraphicsCaptureItem` → `Direct3D11CaptureFramePool`
//! → `GraphicsCaptureSession` triple. The frame pool is created **on the caller's
//! `ID3D11Device`** (turned into a WinRT `IDirect3DDevice` with
//! `CreateDirect3D11DeviceFromDXGIDevice`, which only adds a wrapper and never
//! creates a second D3D11 device). Every [`CapturedFrame::texture`] is therefore a
//! texture of the engine's own device: the renderer can create a shader resource
//! view from it directly and sample it on the GPU. Nothing is staged or copied on
//! the CPU, and no staging textures are ever created here.
//!
//! # Pixel formats
//!
//! * [`CapturePixelFormat::Bgra8Unorm`] — `DXGI_FORMAT_B8G8R8A8_UNORM`
//!   (`DirectXPixelFormat::B8G8R8A8UIntNormalized`), the SDR fallback. The bytes
//!   are desktop/sRGB-encoded BGRA with 8 bits per channel.
//! * [`CapturePixelFormat::Rgba16Float`] — `DXGI_FORMAT_R16G16B16A16_FLOAT`
//!   (`DirectXPixelFormat::R16G16B16A16Float`), 16-bit half floats per channel.
//!   WGC returns this format as **linear scRGB** (extended-range sRGB); the
//!   renderer must sample/filter/output it as linear light, not as sRGB-encoded
//!   values. `is_hdr()` is true exactly for this format.
//!
//! When `prefer_hdr` is true, [`CaptureSession::start`] first requests
//! `R16G16B16A16Float` and falls back to `Bgra8Unorm` when Windows rejects the
//! HDR frame pool (older OS, capture target or GPU without HDR WGC support).
//! Callers detect the fallback with [`CaptureSession::pixel_format`]. When
//! `prefer_hdr` is false only `Bgra8Unorm` is attempted.
//!
//! # Frame lifetime and dimensions
//!
//! WGC checks out a pool buffer when `TryGetNextFrame` returns a
//! `Direct3D11CaptureFrame` and checks it back in when that frame object is
//! released. [`CapturedFrame`] owns the frame object (kept alive in a private
//! field), so its `texture` stays valid while the engine samples it. Dropping the
//! `CapturedFrame` returns the buffer to the pool. The engine should hold at most
//! the newest frame: with [`FRAME_POOL_BUFFERS`] (2) buffers, an outstanding frame
//! leaves one buffer for WGC to compose into.
//!
//! `texture_size` is the real size of the D3D11 texture (the frame-pool buffer
//! size, read back with `ID3D11Texture2D::GetDesc`). `content_size` is the
//! `Direct3D11CaptureFrame::ContentSize` of that frame and is the region the
//! engine should sample: pixels in `[0, content_size)` are defined, anything
//! beyond it inside `texture_size` is undefined (WGC only clips; it does not
//! stretch). When the content size changes (for example a resized captured
//! window) [`CaptureSession::poll_frame`] recreates the frame pool, consumes that
//! first frame and returns `Ok(None)` for that call; the next poll returns frames
//! in the new size. A zero-sized content (a minimized window) is skipped the same
//! way.
//!
//! # Lifecycle and threading
//!
//! * `GraphicsCaptureItem.Closed` sets an atomic flag: [`CaptureSession::is_closed`]
//!   reports it, and [`CaptureSession::poll_frame`] then returns an error so the
//!   engine can stop with a readable message. WGC only delivers `Closed` on the
//!   thread that created the item and only while that thread pumps messages, so
//!   `start` creates the item on a small dedicated pump thread (`DS-WGC-Closed`),
//!   registers the handler there and pumps its message queue until the session is
//!   dropped. The engine thread therefore does not need a message loop. As a
//!   belt-and-braces fallback, `is_closed` also latches the flag when the captured
//!   window no longer exists (`IsWindow`) or the monitor handle is no longer valid
//!   (`GetMonitorInfoW`).
//! * `Drop` removes both event handlers, closes the capture session and the frame
//!   pool, stops the pump thread, and never panics.
//! * The frame pool is created with `CreateFreeThreaded` first, which works from
//!   an engine thread without a `DispatcherQueue`. If that fails, `Create` is
//!   tried as a fallback. The `FrameArrived` handler only bumps an atomic
//!   counter; `poll_frame` always drains with `TryGetNextFrame`, so capture does
//!   not depend on event delivery or on a message pump.
//! * WGC for window capture produces frames when the window content changes, not
//!   at a fixed rate. A static window may therefore yield only its initial frame
//!   (and later frames only after it repaints). `FrameArrived` counts and
//!   `frames_arrived()` expose that; `poll_frame` truthfully returns `Ok(None)`
//!   while nothing new is available.
//! * Cursor capture is enabled explicitly (and failing to do so is an error,
//!   because the product requires the cursor in the captured image). The yellow
//!   capture border is disabled on a best-effort basis; Windows 11 22H2+ may
//!   refuse without the borderless-capture capability and capture continues with
//!   the border. `MinUpdateInterval` is set to 0 on a best-effort basis.
//! * `CaptureSession` and `CapturedFrame` are `Send + Sync` (asserted in tests).

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;

use anyhow::{Context, Result, anyhow, bail};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{
    CO_E_NOTINITIALIZED, CloseHandle, HANDLE, HWND, S_OK, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, IsIconic, IsWindow, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW,
    QS_ALLINPUT, TranslateMessage, WM_QUIT,
};
use windows::core::{HSTRING, IInspectable, Interface, PCWSTR};

/// Number of buffers requested from WGC. Two is the usual recommendation: while
/// the engine holds the newest frame, WGC still has one buffer to compose into.
pub const FRAME_POOL_BUFFERS: i32 = 2;

/// Upper bound on how many queued frames one `poll_frame` call drains before it
/// returns the newest one. Only the newest frame is kept; older ones are dropped
/// so their buffers go straight back to the pool.
const MAX_FRAMES_PER_POLL: u32 = 8;

/// What a [`CaptureSession`] captures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureTarget {
    /// A monitor, identified by its `HMONITOR` value (an opaque pointer-sized
    /// handle; never persist it — it changes with the display topology).
    Monitor(isize),
    /// A top-level window, identified by its `HWND` value.
    Window(isize),
}

impl CaptureTarget {
    /// The raw handle value, for logging/errors.
    pub fn raw_handle(self) -> isize {
        match self {
            CaptureTarget::Monitor(handle) | CaptureTarget::Window(handle) => handle,
        }
    }

    /// A short label for diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            CaptureTarget::Monitor(_) => "显示器",
            CaptureTarget::Window(_) => "窗口",
        }
    }
}

/// Pixel format of the textures delivered by WGC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CapturePixelFormat {
    /// `DXGI_FORMAT_B8G8R8A8_UNORM`: 8-bit BGRA, sRGB-encoded desktop pixels.
    Bgra8Unorm,
    /// `DXGI_FORMAT_R16G16B16A16_FLOAT`: 16-bit half floats, linear scRGB.
    Rgba16Float,
}

impl CapturePixelFormat {
    /// True for the HDR/scRGB format (`Rgba16Float`).
    pub const fn is_hdr(self) -> bool {
        matches!(self, CapturePixelFormat::Rgba16Float)
    }

    /// Bytes per pixel of the texture format.
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            CapturePixelFormat::Bgra8Unorm => 4,
            CapturePixelFormat::Rgba16Float => 8,
        }
    }

    /// Human-readable label for logs and UI.
    pub const fn label(self) -> &'static str {
        match self {
            CapturePixelFormat::Bgra8Unorm => "B8G8R8A8_UNORM (SDR)",
            CapturePixelFormat::Rgba16Float => "R16G16B16A16_FLOAT (scRGB)",
        }
    }

    /// The WGC/DirectX pixel format to request for this capture format.
    fn directx_pixel_format(self) -> DirectXPixelFormat {
        match self {
            CapturePixelFormat::Bgra8Unorm => DirectXPixelFormat::B8G8R8A8UIntNormalized,
            CapturePixelFormat::Rgba16Float => DirectXPixelFormat::R16G16B16A16Float,
        }
    }
}

/// One captured frame, borrowed zero-copy from WGC.
///
/// The texture belongs to the caller's D3D11 device and stays valid while this
/// value is alive. Dropping it returns the frame-pool buffer to WGC. Keep at
/// most one frame per [`CaptureSession`] alive at a time.
pub struct CapturedFrame {
    /// The D3D11 texture of the engine's device. Size is `texture_size`; only the
    /// top-left `content_size` region contains defined pixels.
    pub texture: ID3D11Texture2D,
    /// Actual size of `texture` (the frame pool's buffer size), in pixels.
    pub texture_size: (u32, u32),
    /// Size of the valid content reported by the frame's `ContentSize`, in pixels.
    pub content_size: (u32, u32),
    /// `Direct3D11CaptureFrame::SystemRelativeTime` (100 ns ticks, QPC time base).
    pub system_relative_time: TimeSpan,
    /// Format of `texture`.
    pub pixel_format: CapturePixelFormat,
    /// Keeps the WinRT frame object alive so the pool buffer behind `texture`
    /// stays checked out and valid. Declared last so `texture` (the AddRef'd
    /// COM interface) is released before the frame is returned to the pool.
    _frame: Direct3D11CaptureFrame,
}

impl CapturedFrame {
    /// True when the texture is `Rgba16Float` linear scRGB (see module docs).
    pub fn is_hdr(&self) -> bool {
        self.pixel_format.is_hdr()
    }

    /// The texture, as a reference.
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    /// `SystemRelativeTime` in 100 ns ticks.
    pub fn system_relative_time_100ns(&self) -> i64 {
        self.system_relative_time.Duration
    }

    /// Bytes per pixel of `texture`.
    pub fn bytes_per_pixel(&self) -> u32 {
        self.pixel_format.bytes_per_pixel()
    }
}

/// A running Windows.Graphics.Capture session whose frames are textures of the
/// caller-owned D3D11 device.
pub struct CaptureSession {
    item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    target: CaptureTarget,
    /// The engine's device (AddRef'd clone). Used to rebuild the WinRT device
    /// wrapper when the frame pool has to be recreated after a resize.
    device: ID3D11Device,
    pixel_format: CapturePixelFormat,
    /// Size the current frame pool was created/recreated with.
    pool_size: (u32, u32),
    /// Latest known `ContentSize` of a captured frame.
    content_size: (u32, u32),
    free_threaded: bool,
    closed: Arc<AtomicBool>,
    frames_arrived: Arc<AtomicU64>,
    frames_arrived_token: Option<i64>,
    closed_token: Option<i64>,
    /// Keeps the item-creator thread pumping messages so `Closed` is delivered;
    /// shut down in `Drop` (and by its own `Drop` on error paths).
    closed_pump: Option<ClosedEventPump>,
}

impl CaptureSession {
    /// Starts a WGC capture of `target` on `device`.
    ///
    /// `device` is used directly: no second device is created and no CPU staging
    /// copy is made. `prefer_hdr` requests `Rgba16Float` (linear scRGB) first and
    /// transparently falls back to `Bgra8Unorm` if that frame pool cannot be
    /// created; inspect [`CaptureSession::pixel_format`] to learn what was chosen.
    ///
    /// Window targets must be existing, non-minimized top-level windows. Monitor
    /// capture always includes the mouse cursor; the call fails if cursor capture
    /// cannot be enabled.
    pub fn start(device: &ID3D11Device, target: CaptureTarget, prefer_hdr: bool) -> Result<Self> {
        Self::start_with_interval(device, target, prefer_hdr, 0)
    }

    /// SDR preview on the panel device. Older systems ignore the WGC throttle,
    /// so the panel also limits how frequently it acquires new frames.
    pub(crate) fn preview(device: &ID3D11Device, target: CaptureTarget) -> Result<Self> {
        Self::start_with_interval(device, target, false, 10_000_000 / 15)
    }

    fn start_with_interval(
        device: &ID3D11Device,
        target: CaptureTarget,
        prefer_hdr: bool,
        interval: i64,
    ) -> Result<Self> {
        ensure_winrt_mta();
        ensure_capture_supported().map_err(|message| anyhow!(message))?;
        validate_target(target)?;

        let winrt_device = winrt_device_from_d3d11(device)?;
        let closed = Arc::new(AtomicBool::new(false));
        // The GraphicsCaptureItem is created on the pump thread (WGC delivers
        // `Closed` only to the creating thread's message queue). The item itself
        // is agile and is used from the engine thread for the frame pool, the
        // capture session and RemoveClosed.
        let (closed_pump, item, closed_token) =
            spawn_closed_event_pump(target, Arc::clone(&closed))?;

        let item_size = item.Size().map_err(|err| {
            winrt_error("读取 WGC 捕获项尺寸失败（GraphicsCaptureItem.Size）", &err)
        })?;
        let (width, height) = sanitize_size(item_size);
        if width == 0 || height == 0 {
            bail!(
                "WGC 捕获项尺寸无效（{}×{}）：目标可能已最小化、隐藏或已断开连接。",
                item_size.Width,
                item_size.Height
            );
        }
        let pool_size = SizeInt32 {
            Width: width as i32,
            Height: height as i32,
        };

        // Request HDR first when asked; fall back to SDR BGRA8 if Windows
        // refuses the scRGB frame pool for this OS/GPU/target combination.
        let mut failures: Vec<String> = Vec::new();
        let mut chosen: Option<(CapturePixelFormat, Direct3D11CaptureFramePool, bool)> = None;
        if prefer_hdr {
            match create_frame_pool(&winrt_device, CapturePixelFormat::Rgba16Float, pool_size) {
                Ok((pool, free_threaded)) => {
                    chosen = Some((CapturePixelFormat::Rgba16Float, pool, free_threaded));
                }
                Err(errors) => {
                    log::warn!(
                        "WGC HDR 帧池（R16G16B16A16_FLOAT）不可用，回退到 SDR BGRA8：{}",
                        errors.join("；")
                    );
                    failures.extend(errors);
                }
            }
        }
        if chosen.is_none() {
            match create_frame_pool(&winrt_device, CapturePixelFormat::Bgra8Unorm, pool_size) {
                Ok((pool, free_threaded)) => {
                    chosen = Some((CapturePixelFormat::Bgra8Unorm, pool, free_threaded));
                }
                Err(errors) => failures.extend(errors),
            }
        }
        let Some((pixel_format, frame_pool, free_threaded)) = chosen else {
            bail!(
                "无法创建 WGC 帧池（{}×{}）：{}。请确认调用方的 ID3D11Device 以 \
                 D3D11_CREATE_DEVICE_BGRA_SUPPORT 创建，且捕获目标当前可用。",
                width,
                height,
                failures.join(" | ")
            );
        };

        let capture_session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|err| winrt_error("创建 WGC 捕获会话失败（CreateCaptureSession）", &err))?;

        // Cursor capture is a product requirement: fail loudly when it cannot be
        // enabled instead of silently producing cursor-less frames.
        capture_session
            .SetIsCursorCaptureEnabled(true)
            .map_err(|err| {
                winrt_error(
                    "无法启用 WGC 光标捕获（SetIsCursorCaptureEnabled(true)；需要 Windows 10 1809 及以上）",
                    &err,
                )
            })?;

        // The yellow border can only be removed without the borderless-capture
        // capability on some systems (Windows 11 22H2+ returns access denied).
        // Capture still works with the border, so this is best effort.
        if let Err(err) = capture_session.SetIsBorderRequired(false) {
            log::debug!(
                "无法关闭 WGC 捕获边框（继续带边框捕获）：{}",
                describe_error(&err)
            );
        }

        if let Err(err) = capture_session.SetMinUpdateInterval(TimeSpan { Duration: interval }) {
            log::debug!(
                "无法设置 WGC MinUpdateInterval={interval}（使用系统默认值）：{}",
                describe_error(&err)
            );
        }

        // The Closed handler is already registered on the pump thread (before
        // StartCapture, so no early notification is missed). Register
        // FrameArrived before StartCapture as well. Both handlers only touch
        // atomics: the actual frame pull always happens in poll_frame on the
        // engine thread.
        let frames_arrived = Arc::new(AtomicU64::new(0));
        let arrived_counter = Arc::clone(&frames_arrived);
        let frame_handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
            move |_sender, _args| {
                arrived_counter.fetch_add(1, Ordering::AcqRel);
                Ok(())
            },
        );
        let frames_arrived_token = frame_pool.FrameArrived(&frame_handler).map_err(|err| {
            winrt_error(
                "注册 WGC FrameArrived 事件失败（Direct3D11CaptureFramePool.FrameArrived）",
                &err,
            )
        })?;

        capture_session.StartCapture().map_err(|err| {
            winrt_error(
                "启动 WGC 捕获失败（GraphicsCaptureSession.StartCapture）",
                &err,
            )
        })?;

        let name = item
            .DisplayName()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        log::info!(
            "WGC 捕获已启动：{} 0x{:X}{}，{}×{}，{}，{}",
            target.label(),
            target.raw_handle() as usize,
            if name.is_empty() {
                String::new()
            } else {
                format!("「{name}」")
            },
            width,
            height,
            pixel_format.label(),
            if free_threaded {
                "自由线程帧池"
            } else {
                "DispatcherQueue 帧池"
            },
        );

        Ok(Self {
            item,
            frame_pool,
            session: capture_session,
            target,
            device: device.clone(),
            pixel_format,
            pool_size: (width, height),
            content_size: (width, height),
            free_threaded,
            closed,
            frames_arrived,
            frames_arrived_token: Some(frames_arrived_token),
            closed_token: Some(closed_token),
            closed_pump: Some(closed_pump),
        })
    }

    /// Non-blocking poll for the newest available frame.
    ///
    /// All queued frames are drained; only the newest one is wrapped and
    /// returned, the older ones are dropped so their pool buffers are returned.
    /// Returns `Ok(None)` when no new frame is available, when the content has
    /// zero size, or on the call that detected a content-size change and rebuilt
    /// the frame pool (poll again for the next frame). Returns an error after the
    /// capture item was closed (see [`Self::is_closed`]) or on a real WGC/D3D
    /// failure.
    pub fn poll_frame(&mut self) -> Result<Option<CapturedFrame>> {
        if self.is_closed() {
            bail!("WGC 捕获目标已关闭（窗口已关闭或显示器已断开连接）。");
        }

        // Drain every queued frame and keep only the newest. Assigning a new
        // frame to `latest` drops the previous one, which returns its pool
        // buffer, so at most one buffer is checked out while draining.
        let mut latest: Option<Direct3D11CaptureFrame> = None;
        let mut taken: u32 = 0;
        while taken < MAX_FRAMES_PER_POLL {
            match self.frame_pool.TryGetNextFrame() {
                Ok(frame) => {
                    taken += 1;
                    latest = Some(frame);
                }
                // `TryGetNextFrame` returns a null frame when the pool is empty.
                // windows-rs maps a null COM pointer to `Error::empty()`, whose
                // `code()` is S_OK (HRESULT(0)). Real failures are negative
                // HRESULTs and must not be mistaken for "no frame".
                Err(err) if is_no_frame_error(&err) => break,
                Err(err) => {
                    return Err(winrt_error(
                        "读取 WGC 下一帧失败（Direct3D11CaptureFramePool.TryGetNextFrame）",
                        &err,
                    ));
                }
            }
        }
        let Some(frame) = latest else {
            return Ok(None);
        };

        let content = frame.ContentSize().map_err(|err| {
            winrt_error(
                "读取 WGC 帧内容尺寸失败（Direct3D11CaptureFrame.ContentSize）",
                &err,
            )
        })?;
        let (content_width, content_height) = sanitize_size(content);

        // A minimized window reports zero content. Skip the frame (dropping it
        // returns the buffer) and keep polling; don't recreate a 0×0 pool.
        if content_width == 0 || content_height == 0 {
            self.content_size = (content_width, content_height);
            log::debug!(
                "WGC 帧内容尺寸为 0（{}×{}），跳过该帧；目标窗口可能已最小化",
                content.Width,
                content.Height
            );
            return Ok(None);
        }

        if (content_width, content_height) != self.pool_size {
            // The old-size surface would clip (growth) or carry undefined
            // pixels (shrink) and WGC expects the pool to be recreated when the
            // content size changes. Release the frame first: Recreate discards
            // all frames still held by the pool.
            drop(frame);
            log::info!(
                "WGC 内容尺寸变化：{}×{} → {}×{}，重建帧池（{}）",
                self.pool_size.0,
                self.pool_size.1,
                content_width,
                content_height,
                self.pixel_format.label()
            );
            self.recreate_pool(content_width, content_height)?;
            self.content_size = (content_width, content_height);
            return Ok(None);
        }
        self.content_size = (content_width, content_height);

        // Zero-copy access path: WinRT surface -> IDXGI interface access ->
        // the pool's ID3D11Texture2D on the engine's device. No copy is issued.
        let surface = frame.Surface().map_err(|err| {
            winrt_error(
                "读取 WGC 帧表面失败（Direct3D11CaptureFrame.Surface）",
                &err,
            )
        })?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|err| {
            winrt_error(
                "无法从 WGC 表面获取 IDirect3DDxgiInterfaceAccess（执行 QueryInterface）",
                &err,
            )
        })?;
        // SAFETY: `GetInterface` is a COM QueryInterface for the requested
        // interface; the surface is alive (`frame` is alive), and the returned
        // texture is reference counted.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface::<ID3D11Texture2D>() }
            .map_err(|err| {
                winrt_error(
                    "无法从 WGC 表面取得 ID3D11Texture2D（IDirect3DDxgiInterfaceAccess.GetInterface）",
                    &err,
                )
            })?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid, writable D3D11_TEXTURE2D_DESC and `texture`
        // is a live ID3D11Texture2D; GetDesc has no other preconditions.
        unsafe { texture.GetDesc(&mut desc) };
        let texture_size = (desc.Width, desc.Height);

        let system_relative_time = frame.SystemRelativeTime().map_err(|err| {
            winrt_error(
                "读取 WGC 帧时间戳失败（Direct3D11CaptureFrame.SystemRelativeTime）",
                &err,
            )
        })?;

        Ok(Some(CapturedFrame {
            texture,
            texture_size,
            content_size: (content_width, content_height),
            system_relative_time,
            pixel_format: self.pixel_format,
            _frame: frame,
        }))
    }

    /// Recreates the frame pool for a new content size. The `FrameArrived`
    /// handler stays registered on the same pool object. Existing frames are
    /// discarded by WGC; callers must have released their previous frame.
    fn recreate_pool(&mut self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            bail!("拒绝以 0 尺寸重建 WGC 帧池（{width}×{height}）");
        }
        let winrt_device = winrt_device_from_d3d11(&self.device)?;
        let size = SizeInt32 {
            Width: width as i32,
            Height: height as i32,
        };
        self.frame_pool
            .Recreate(
                &winrt_device,
                self.pixel_format.directx_pixel_format(),
                FRAME_POOL_BUFFERS,
                size,
            )
            .map_err(|err| {
                winrt_error(
                    &format!(
                        "重建 WGC 帧池失败（{width}×{height}，{}）",
                        self.pixel_format.label()
                    ),
                    &err,
                )
            })?;
        self.pool_size = (width, height);
        Ok(())
    }

    /// True once the capture item was closed: the WinRT `Closed` event fired
    /// (window closed, monitor disconnected, capture ended by the system), or
    /// the fallback validity check below found the target gone. The result is
    /// latched, so it stays true.
    pub fn is_closed(&self) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return true;
        }
        // Fallback for the case where the Closed event was not (yet) delivered.
        // `is_closed` is checked on every poll_frame, so a vanished window or
        // unplugged monitor is noticed without relying on the event alone.
        let target_gone = match self.target {
            CaptureTarget::Window(handle) => {
                let hwnd = HWND(handle as *mut c_void);
                // SAFETY: IsWindow only queries the window manager about the
                // handle value and is safe for any value; invalid handles give
                // FALSE.
                !unsafe { IsWindow(Some(hwnd)) }.as_bool()
            }
            CaptureTarget::Monitor(handle) => {
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let monitor = HMONITOR(handle as *mut c_void);
                // SAFETY: `info` is a valid, correctly sized MONITORINFO; the
                // function only fills it in and returns FALSE for a stale
                // HMONITOR.
                !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool()
            }
        };
        if target_gone {
            self.closed.store(true, Ordering::Release);
        }
        target_gone
    }

    /// The actual pixel format of the frame pool (after any HDR→SDR fallback).
    pub fn pixel_format(&self) -> CapturePixelFormat {
        self.pixel_format
    }

    /// Convenience: whether `pixel_format()` is the linear scRGB `Rgba16Float`.
    pub fn is_hdr(&self) -> bool {
        self.pixel_format.is_hdr()
    }

    /// Latest known content size in pixels (`ContentSize` of the last frame).
    /// Starts as the capture item's size and updates as frames arrive or the
    /// content is resized. May be `(0, 0)` while a captured window is minimized.
    pub fn content_size(&self) -> (u32, u32) {
        self.content_size
    }

    /// Size of the frame-pool buffers, i.e. the size of every `CapturedFrame`
    /// texture. Equal to the content size after the first resize-triggered
    /// `Recreate`. Use `CapturedFrame::texture_size` for the authoritative size
    /// of a particular frame's texture.
    pub fn texture_size(&self) -> (u32, u32) {
        self.pool_size
    }

    /// True when the pool was created with `CreateFreeThreaded` (the normal
    /// case, works without a `DispatcherQueue`); false for the `Create` fallback.
    pub fn is_free_threaded(&self) -> bool {
        self.free_threaded
    }

    /// Monotonic count of `FrameArrived` notifications since the session started.
    /// Diagnostic only: frames are actually pulled with `TryGetNextFrame`.
    pub fn frames_arrived(&self) -> u64 {
        self.frames_arrived.load(Ordering::Acquire)
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        // Unhook the handlers first so no callback (or Arc cycle through the
        // item/pool) survives while the objects are being closed.
        if let Some(token) = self.frames_arrived_token.take() {
            if let Err(err) = self.frame_pool.RemoveFrameArrived(token) {
                log::debug!(
                    "注销 WGC FrameArrived 事件失败（忽略）：{}",
                    describe_error(&err)
                );
            }
        }
        if let Some(token) = self.closed_token.take() {
            if let Err(err) = self.item.RemoveClosed(token) {
                log::debug!("注销 WGC Closed 事件失败（忽略）：{}", describe_error(&err));
            }
        }
        // Stop and join the item-creator message pump before closing the WinRT
        // objects. (If the thread already exited, join returns immediately.)
        if let Some(mut pump) = self.closed_pump.take() {
            pump.shutdown();
        }
        // Stop capture and release the pool's buffers. Errors are ignored here:
        // dropping is not allowed to panic, and the COM objects are released
        // right after this method anyway.
        if let Err(err) = self.session.Close() {
            log::debug!(
                "关闭 WGC GraphicsCaptureSession 失败（忽略）：{}",
                describe_error(&err)
            );
        }
        if let Err(err) = self.frame_pool.Close() {
            log::debug!(
                "关闭 WGC Direct3D11CaptureFramePool 失败（忽略）：{}",
                describe_error(&err)
            );
        }
        log::info!(
            "WGC 捕获已停止（{}，{}×{}）",
            self.pixel_format.label(),
            self.pool_size.0,
            self.pool_size.1
        );
    }
}

/// Owns the thread that created the `GraphicsCaptureItem` and keeps pumping its
/// message queue until the session is dropped.
///
/// WGC raises `GraphicsCaptureItem.Closed` on the item-creating thread and only
/// while that thread pumps messages; an engine worker thread normally does not.
/// Creating the item on this tiny pump thread makes `is_closed()` work without
/// requiring the engine to run a Win32 message loop.
struct ClosedEventPump {
    thread: Option<JoinHandle<()>>,
    /// Manual-reset Win32 event used to stop the pump. Stored as an `isize`
    /// (not a `HANDLE`, which is `!Send + !Sync`) so `CaptureSession` stays
    /// `Send + Sync`. The handle is owned by this struct.
    shutdown_event: Option<isize>,
}

impl ClosedEventPump {
    /// Signals the pump thread and waits for it to exit, then closes the event.
    /// Idempotent; never panics.
    fn shutdown(&mut self) {
        let event = self.shutdown_event.take();
        if let Some(event) = event {
            // SAFETY: `event` is our live event handle; SetEvent only signals it.
            unsafe {
                let _ = SetEvent(HANDLE(event as *mut c_void));
            }
        }
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                log::warn!("WGC Closed 事件线程异常退出（捕获会话仍可轮询取帧）");
            }
        }
        if let Some(event) = event {
            // SAFETY: the pump thread has been joined, so nothing can still be
            // waiting on the event; close our only handle to it.
            unsafe {
                let _ = CloseHandle(HANDLE(event as *mut c_void));
            }
        }
    }
}

impl Drop for ClosedEventPump {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Creates the capture item and registers its `Closed` handler on a dedicated
/// message-pumping thread.
///
/// Returns the pump guard, the agile item and the event registration token.
/// On failure the pump thread has already been joined and the Win32 event closed.
fn spawn_closed_event_pump(
    target: CaptureTarget,
    closed: Arc<AtomicBool>,
) -> Result<(ClosedEventPump, GraphicsCaptureItem, i64)> {
    // Manual-reset event, initially unsignaled. A Win32 event (rather than
    // PostThreadMessage(WM_QUIT)) avoids any thread-id reuse hazard.
    // SAFETY: CreateEventW only creates a new, unnamed event object.
    let shutdown_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .context("无法创建 WGC 事件线程的停止事件（CreateEventW）")?;
    let shutdown_raw = shutdown_event.0 as isize;

    let (tx, rx) =
        std::sync::mpsc::sync_channel::<std::result::Result<(GraphicsCaptureItem, i64), String>>(1);
    let builder = std::thread::Builder::new().name("DS-WGC-Closed".into());
    let thread_result = builder.spawn(move || {
        // Everything WinRT-related happens in this closure on the new thread.
        // The very first WinRT call is the activation factory for the interop
        // interface, which needs COM initialized on this thread
        // (`get_item_interop_factory` handles that).
        let startup = (|| -> std::result::Result<(GraphicsCaptureItem, i64), String> {
            let item = create_capture_item(target).map_err(|err| format!("{err:#}"))?;
            let flag = Arc::clone(&closed);
            let handler = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
                move |_sender, _args| {
                    flag.store(true, Ordering::Release);
                    Ok(())
                },
            );
            let token = item.Closed(&handler).map_err(|err| {
                format!(
                    "注册 WGC 捕获项 Closed 事件失败（GraphicsCaptureItem.Closed）：{}",
                    describe_error(&err)
                )
            })?;
            Ok((item, token))
        })();

        let started_ok = startup.is_ok();
        let send_failed = tx.send(startup).is_err();
        if !started_ok || send_failed {
            return;
        }

        // Pump messages until the shutdown event is signaled. WGC's Closed
        // notification is delivered through this thread's message queue.
        let handles = [HANDLE(shutdown_raw as *mut c_void)];
        loop {
            // SAFETY: `handles` contains the live event handle owned by the
            // caller; MsgWaitForMultipleObjects only reads the slice during the
            // call. QS_ALLINPUT makes it return when messages are queued too.
            let wait =
                unsafe { MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT) };
            if wait == WAIT_OBJECT_0 {
                break; // shutdown requested
            }
            if wait.0 == WAIT_OBJECT_0.0 + 1 {
                // Messages are queued: dispatch all of them.
                let mut msg = MSG::default();
                // SAFETY: `msg` is a valid writable MSG for PeekMessageW.
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    // SAFETY: DispatchMessageW dispatches a message belonging
                    // to this thread's queue. The pump thread creates no
                    // windows of its own; this exists for WGC's plumbing.
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            } else if wait == WAIT_FAILED {
                log::warn!("WGC Closed 事件线程的消息等待失败，Closed 事件将不再送达");
                break;
            }
        }
    });
    let thread = match thread_result {
        Ok(thread) => thread,
        Err(err) => {
            // SAFETY: the thread was never started, so we still own the event.
            unsafe {
                let _ = CloseHandle(shutdown_event);
            }
            return Err(anyhow!(
                "无法创建 WGC Closed 事件线程（DS-WGC-Closed）：{err}"
            ));
        }
    };

    match rx.recv() {
        Ok(Ok((item, token))) => Ok((
            ClosedEventPump {
                thread: Some(thread),
                shutdown_event: Some(shutdown_raw),
            },
            item,
            token,
        )),
        Ok(Err(message)) => {
            // The thread reported the failure and returned by itself.
            let _ = thread.join();
            // SAFETY: the thread is gone and never used the event after
            // reporting failure; close our handle now.
            unsafe {
                let _ = CloseHandle(shutdown_event);
            }
            Err(anyhow!(message))
        }
        Err(_) => {
            // Sender dropped without a result (the thread panicked/aborted).
            let _ = thread.join();
            // SAFETY: the thread is gone; close our handle now.
            unsafe {
                let _ = CloseHandle(shutdown_event);
            }
            Err(anyhow!("WGC Closed 事件线程在创建捕获项之前异常退出"))
        }
    }
}

/// Ensures the process-wide implicit COM/WinRT MTA stays alive for the
/// lifetime of the process.
///
/// Without an explicit `CoIncrementMTAUsage` reference, if a worker thread
/// (such as the engine thread) calls `RoInitialize(RO_INIT_MULTITHREADED)` and
/// later exits, Windows tears down the MTA and unloads WinRT activation
/// factories while `windows-core`'s static `FactoryCache` still holds cached
/// COM pointers — causing a `0xC0000005` access violation on the next WinRT
/// call. Calling `CoIncrementMTAUsage` once prevents MTA teardown for the
/// process lifetime (matching `windows-core`'s own lazy MTA pattern).
fn ensure_winrt_mta() {
    static MTA_GUARD: std::sync::Once = std::sync::Once::new();
    MTA_GUARD.call_once(|| {
        // SAFETY: `CoIncrementMTAUsage` increments the process-wide implicit
        // MTA reference count; intentionally never decremented.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// Whether Windows.Graphics.Capture is supported on this system/GPU/OS.
///
/// Uses `GraphicsCaptureSession.IsSupported()`; returns false when the API is
/// missing or reports no support. Errors are logged, never propagated.
pub fn capture_supported() -> bool {
    ensure_winrt_mta();
    match GraphicsCaptureSession::IsSupported() {
        Ok(true) => true,
        Ok(false) => {
            log::warn!("Windows.Graphics.Capture 报告当前系统/显卡不支持屏幕捕获");
            false
        }
        Err(err) => {
            log::warn!(
                "无法查询 Windows.Graphics.Capture 支持状态（需要 Windows 10 1809 及以上）：{}",
                describe_error(&err)
            );
            false
        }
    }
}

/// `Err(readable message)` when WGC is not supported, `Ok(())` otherwise.
fn ensure_capture_supported() -> std::result::Result<(), String> {
    match GraphicsCaptureSession::IsSupported() {
        Ok(true) => Ok(()),
        Ok(false) => Err(
            "当前系统或显卡不支持 Windows.Graphics.Capture（GraphicsCaptureSession.IsSupported = false）；\
             需要 Windows 10 1809 及以上并启用图形捕获。"
                .into(),
        ),
        Err(err) => Err(format!(
            "无法查询 Windows.Graphics.Capture 支持状态（需要 Windows 10 1809 及以上）：{}",
            describe_error(&err)
        )),
    }
}

/// Rejects obviously unusable handles before asking WGC to create an item, so
/// the caller gets a readable message instead of a bare HRESULT.
fn validate_target(target: CaptureTarget) -> Result<()> {
    match target {
        CaptureTarget::Monitor(handle) => {
            if handle == 0 {
                bail!("无效的显示器句柄 HMONITOR=0。");
            }
            Ok(())
        }
        CaptureTarget::Window(handle) => {
            if handle == 0 {
                bail!("无效的窗口句柄 HWND=0。");
            }
            let hwnd = HWND(handle as *mut c_void);
            // SAFETY: IsWindow/IsIconic only query the window manager about a
            // handle value; any value is safe to pass and invalid handles simply
            // return FALSE.
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                bail!("窗口句柄 0x{handle:X} 无效或窗口已关闭。");
            }
            if unsafe { IsIconic(hwnd) }.as_bool() {
                bail!("窗口 0x{handle:X} 已最小化，WGC 无法捕获没有合成内容的窗口；请先还原窗口。");
            }
            Ok(())
        }
    }
}

/// Creates the `GraphicsCaptureItem` for `target` through the classic
/// `IGraphicsCaptureItemInterop` activation factory.
///
/// `IGraphicsCaptureItemInterop` is not a WinRT class; it is retrieved with
/// `RoGetActivationFactory` for the `GraphicsCaptureItem` class name.
fn create_capture_item(target: CaptureTarget) -> Result<GraphicsCaptureItem> {
    let interop = item_interop_factory().map_err(|err| {
        winrt_error(
            "获取 IGraphicsCaptureItemInterop 激活工厂失败（需要 Windows 10 1809 及以上）",
            &err,
        )
    })?;

    match target {
        CaptureTarget::Monitor(handle) => {
            let monitor = HMONITOR(handle as *mut c_void);
            // SAFETY: `interop` is a live IGraphicsCaptureItemInterop and
            // `monitor` is the HMONITOR value supplied by the caller; the
            // factory validates it and returns E_INVALIDARG if it is not a
            // current monitor.
            unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(monitor) }.map_err(|err| {
                winrt_error(
                    &format!("为显示器创建 WGC 捕获项失败（HMONITOR=0x{handle:X}）"),
                    &err,
                )
            })
        }
        CaptureTarget::Window(handle) => {
            let hwnd = HWND(handle as *mut c_void);
            // SAFETY: same as above; `hwnd` was checked with IsWindow and
            // CreateForWindow returns an error for unsupported windows
            // (for example protected content).
            unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(hwnd) }.map_err(|err| {
                winrt_error(
                    &format!(
                        "为窗口创建 WGC 捕获项失败（HWND=0x{handle:X}；窗口可能已关闭或受保护）"
                    ),
                    &err,
                )
            })
        }
    }
}

/// Retrieves the `IGraphicsCaptureItemInterop` activation factory for the
/// `GraphicsCaptureItem` runtime class.
///
/// A direct `RoGetActivationFactory` call does not initialize COM for the calling
/// thread; on a fresh worker thread it fails with `CO_E_NOTINITIALIZED`. The
/// windows-core class-factory cache (used by WinRT static APIs such as
/// `GraphicsCaptureSession.IsSupported`) handles this by incrementing the process
/// MTA usage and retrying, so this helper does the same. The MTA usage cookie is
/// intentionally kept for the process lifetime (there is no matching decrement,
/// exactly like windows-core's cache).
fn item_interop_factory() -> windows::core::Result<IGraphicsCaptureItemInterop> {
    ensure_winrt_mta();
    let class_id = HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureItem");
    // SAFETY: RoGetActivationFactory returns an AddRef'd interface for the
    // requested IID; `class_id` lives across both attempts.
    let first = unsafe { RoGetActivationFactory::<IGraphicsCaptureItemInterop>(&class_id) };
    match first {
        Ok(factory) => Ok(factory),
        Err(err) if err.code() == CO_E_NOTINITIALIZED => {
            // SAFETY: CoIncrementMTAUsage takes no pointers in this binding; it
            // only increments the process-wide implicit MTA usage count.
            let _cookie = unsafe { CoIncrementMTAUsage() };
            // SAFETY: same as above; COM is now initialized for this thread.
            unsafe { RoGetActivationFactory::<IGraphicsCaptureItemInterop>(&class_id) }
        }
        Err(err) => Err(err),
    }
}

/// Wraps the caller's `ID3D11Device` in a WinRT `IDirect3DDevice` **without
/// creating a second device**: the WinRT object is an agile wrapper around the
/// same DXGI device. No AddRef cycle is created beyond the wrapper's own.
fn winrt_device_from_d3d11(device: &ID3D11Device) -> Result<IDirect3DDevice> {
    let dxgi_device: IDXGIDevice = device
        .cast()
        .context("ID3D11Device 无法 QueryInterface 到 IDXGIDevice（设备不是有效的 D3D11 设备）")?;
    // SAFETY: `dxgi_device` is a live IDXGIDevice; the function returns an
    // AddRef'd IInspectable wrapper around it.
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(|err| {
        winrt_error(
            "CreateDirect3D11DeviceFromDXGIDevice 失败（无法用调用方的 D3D11 设备创建 WinRT IDirect3DDevice）",
            &err,
        )
    })?;
    inspectable
        .cast()
        .context("CreateDirect3D11DeviceFromDXGIDevice 的返回值无法转换为 IDirect3DDevice")
}

/// Attempts to create a frame pool for one pixel format: `CreateFreeThreaded`
/// first (no `DispatcherQueue` required), then `Create` as a fallback.
/// Returns the pool and whether it is free-threaded.
fn create_frame_pool(
    device: &IDirect3DDevice,
    format: CapturePixelFormat,
    size: SizeInt32,
) -> std::result::Result<(Direct3D11CaptureFramePool, bool), Vec<String>> {
    let directx_format = format.directx_pixel_format();
    let mut errors = Vec::new();

    match Direct3D11CaptureFramePool::CreateFreeThreaded(
        device,
        directx_format,
        FRAME_POOL_BUFFERS,
        size,
    ) {
        Ok(pool) => return Ok((pool, true)),
        Err(err) => errors.push(format!(
            "CreateFreeThreaded({}) 失败：{}",
            format.label(),
            describe_error(&err)
        )),
    }

    // `Create` needs a DispatcherQueue on the calling thread for FrameArrived
    // delivery (and may fail without one). It is only a fallback for systems
    // where CreateFreeThreaded is unavailable; polling still works.
    match Direct3D11CaptureFramePool::Create(device, directx_format, FRAME_POOL_BUFFERS, size) {
        Ok(pool) => {
            log::warn!(
                "WGC CreateFreeThreaded 不可用，改用 Direct3D11CaptureFramePool.Create（非自由线程帧池；FrameArrived 依赖调用线程的 DispatcherQueue，TryGetNextFrame 轮询不受影响）：{}",
                errors.join("；")
            );
            Ok((pool, false))
        }
        Err(err) => {
            errors.push(format!(
                "Create({}) 失败：{}",
                format.label(),
                describe_error(&err)
            ));
            Err(errors)
        }
    }
}

/// True when a `TryGetNextFrame` error means "the pool is empty" rather than a
/// real failure.
///
/// `TryGetNextFrame` returns a null frame when no frame is waiting. windows-rs
/// converts a null COM out-pointer into `Error::empty()`, whose `code()` is
/// `HRESULT(0)` (`S_OK`). Engine/device failures come back as negative HRESULTs
/// and are *not* treated as "no frame".
fn is_no_frame_error(err: &windows::core::Error) -> bool {
    err.code() == S_OK
}

/// Clamps a WinRT `SizeInt32` to non-negative `u32` dimensions. Negative values
/// (which WGC should never produce) collapse to 0 and are treated as "no content".
fn sanitize_size(size: SizeInt32) -> (u32, u32) {
    (
        u32::try_from(size.Width).unwrap_or(0),
        u32::try_from(size.Height).unwrap_or(0),
    )
}

/// Formats a WinRT error with its message and HRESULT in hex.
fn describe_error(err: &windows::core::Error) -> String {
    format!("{}（HRESULT 0x{:08X}）", err.message(), err.code().0 as u32)
}

/// Builds an `anyhow::Error` with a readable context string and the original
/// WinRT message/HRESULT appended.
fn winrt_error(context: &str, err: &windows::core::Error) -> anyhow::Error {
    anyhow!("{context}：{}", describe_error(err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_format_properties_and_directx_mapping() {
        assert!(CapturePixelFormat::Rgba16Float.is_hdr());
        assert!(!CapturePixelFormat::Bgra8Unorm.is_hdr());
        assert_eq!(CapturePixelFormat::Bgra8Unorm.bytes_per_pixel(), 4);
        assert_eq!(CapturePixelFormat::Rgba16Float.bytes_per_pixel(), 8);
        assert_eq!(
            CapturePixelFormat::Bgra8Unorm.directx_pixel_format(),
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        );
        assert_eq!(
            CapturePixelFormat::Rgba16Float.directx_pixel_format(),
            DirectXPixelFormat::R16G16B16A16Float
        );
    }

    #[test]
    fn empty_error_is_no_frame_but_real_failures_are_not() {
        // windows-rs turns the null frame returned by TryGetNextFrame into
        // Error::empty(), whose code() is HRESULT(0).
        assert_eq!(windows::core::Error::empty().code(), S_OK);
        assert!(is_no_frame_error(&windows::core::Error::empty()));

        let failed =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x80004005u32 as i32));
        assert!(!is_no_frame_error(&failed));

        let access_denied =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x80070005u32 as i32));
        assert!(!is_no_frame_error(&access_denied));
    }

    #[test]
    fn sizes_are_clamped_to_non_negative_dimensions() {
        assert_eq!(
            sanitize_size(SizeInt32 {
                Width: 1920,
                Height: 1080
            }),
            (1920, 1080)
        );
        assert_eq!(
            sanitize_size(SizeInt32 {
                Width: 0,
                Height: 0
            }),
            (0, 0)
        );
        assert_eq!(
            sanitize_size(SizeInt32 {
                Width: -1,
                Height: -1080
            }),
            (0, 0)
        );
        assert_eq!(
            sanitize_size(SizeInt32 {
                Width: i32::MIN,
                Height: 7
            }),
            (0, 7)
        );
    }

    #[test]
    fn target_helpers_preserve_handles() {
        let monitor = CaptureTarget::Monitor(0x1234);
        assert_eq!(monitor.raw_handle(), 0x1234);
        assert_eq!(monitor.label(), "显示器");
        let window = CaptureTarget::Window(-1);
        assert_eq!(window.raw_handle(), -1);
        assert_eq!(window.label(), "窗口");
    }

    #[test]
    fn session_and_frame_are_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<CaptureSession>();
        assert_send_sync::<CapturedFrame>();
    }
}
