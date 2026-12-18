//! Direct3D 11 output window, flip-model swap chain and HLSL pipeline.
//!
//! One device is created on the GPU LUID that drives the selected target
//! display. The WGC capture session receives that same `ID3D11Device`, so the
//! captured texture is sampled directly by the pixel shader — no staging copy,
//! no CPU readback and no intermediate full-frame copy.
//!
//! The output window is `WS_POPUP`, topmost, tool-window and no-activate. It is
//! placed on the target monitor's physical desktop rectangle and is destroyed
//! together with the swap chain when the engine stops or the emergency hotkey
//! fires.

use std::ffi::{CString, c_void};
use std::mem::size_of;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::LUID;
use windows::Win32::Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCOMPILE_DEBUG, D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    ID3DBlob, ID3DInclude,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_DEBUG,
    D3D11_CREATE_DEVICE_FLAG, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_SDK_VERSION, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT, D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1, IDXGIFactory2,
    IDXGIFactory6, IDXGISwapChain1, IDXGISwapChain3,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST,
    IDC_ARROW, LoadCursorW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_ERASEBKGND, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, Interface, PCSTR, PCWSTR, w};

use crate::calibration::{Calibration, GeometryError, Mat3, RenderPlan, solve_homography};
use crate::hotkey::WM_APP_ESCAPE;
use crate::model::SamplingFilter;

const OUTPUT_CLASS: PCWSTR = w!("DisplayStretchOutputWindow");

static CLOSE_REQUESTED: AtomicBool = AtomicBool::new(false);
static CLASS_INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();

/// Read and clear a close/hide request raised by the output window procedure.
pub fn take_close_requested() -> bool {
    CLOSE_REQUESTED.swap(false, Ordering::AcqRel)
}

/// Clear the close-request flag before a new output window is created.
pub fn clear_close_request() {
    CLOSE_REQUESTED.store(false, Ordering::Release);
}

unsafe extern "system" fn output_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_ESCAPE => {
            // The watchdog posts this after setting the escape flag. Hide
            // immediately on the owning thread so the desktop is uncovered
            // even if cleanup takes a few milliseconds.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            CLOSE_REQUESTED.store(true, Ordering::Release);
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            CLOSE_REQUESTED.store(true, Ordering::Release);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn register_output_class() -> std::result::Result<(), String> {
    let module = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinstance = HINSTANCE(module.0);
    let cursor =
        unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(|e| format!("LoadCursorW: {e}"))?;
    let class = WNDCLASSW {
        style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(
            CS_HREDRAW.0 | CS_VREDRAW.0,
        ),
        lpfnWndProc: Some(output_wndproc),
        hInstance: hinstance,
        hCursor: cursor,
        lpszClassName: OUTPUT_CLASS,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        let error = unsafe { GetLastError() };
        // ERROR_CLASS_ALREADY_EXISTS = 1410. A previous session in this
        // process already registered the class, so that is fine.
        if error.0 != 1410 {
            return Err(format!(
                "RegisterClassW(DisplayStretchOutputWindow): {error:?}"
            ));
        }
    }
    Ok(())
}

fn ensure_class() -> Result<()> {
    match CLASS_INIT.get_or_init(register_output_class) {
        Ok(()) => Ok(()),
        Err(error) => Err(anyhow!("无法注册输出窗口类：{error}")),
    }
}

struct OwnedWindow {
    hwnd: HWND,
}

impl OwnedWindow {
    fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for OwnedWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Clone, Debug)]
pub struct OutputCreateOptions {
    /// Target monitor desktop rectangle in physical pixels.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Adapter LUID of the target display (from DisplayInfo.key.adapter_luid).
    pub adapter_luid: u64,
    pub hdr_requested: bool,
    pub hdr_supported: bool,
    pub hdr_enabled: bool,
    /// DISPLAYCONFIG_SDR_WHITE_LEVEL of the target, in nits.
    pub sdr_white_nits: f32,
}

/// All values fit in the 16-byte-aligned HLSL cbuffer layout (112 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct RenderConstants {
    inv_map: [[f32; 4]; 4],
    src_size: [f32; 2],
    dst_size: [f32; 2],
    rotation: u32,
    filter_mode: u32,
    source_is_hdr: u32,
    output_is_hdr: u32,
    sdr_white_nits: f32,
    exposure: f32,
    padding: [f32; 2],
}

/// Matches `CalibrationConstants` in shaders/calibration.hlsl (176 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct CalibrationConstants {
    pattern_inv: [[f32; 4]; 4],
    active_uv: [f32; 4],
    dst_size: [f32; 2],
    sdr_white_scale: f32,
    output_is_hdr: u32,
    ref_aspect: f32,
    perspective_enabled: u32,
    selected_handle: u32,
    rotation: u32,
    quad: [[f32; 4]; 4],
}

struct Pipeline {
    render_vs: ID3D11VertexShader,
    render_ps: ID3D11PixelShader,
    calibration_ps: ID3D11PixelShader,
    render_cb: ID3D11Buffer,
    calibration_cb: ID3D11Buffer,
    rasterizer: ID3D11RasterizerState,
}

pub struct OutputSurface {
    // Declaration order matters: D3D resources drop before the HWND is
    // destroyed, so the swap chain is released while its window still exists.
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    render_target: ID3D11RenderTargetView,
    pipeline: Pipeline,
    width: u32,
    height: u32,
    hdr_active: bool,
    hdr_fallback_reason: Option<String>,
    sdr_white_nits: f32,
    last_submit_ms: f32,
    _window: OwnedWindow,
}

impl OutputSurface {
    pub fn create(options: &OutputCreateOptions) -> Result<Self> {
        if options.width == 0 || options.height == 0 {
            bail!("输出分辨率不能为 0");
        }
        if options.width > 16384 || options.height > 16384 {
            bail!("输出分辨率超出 Direct3D 11 安全上限");
        }

        ensure_class()?;
        clear_close_request();

        let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
        let hinstance = HINSTANCE(module.0);
        let ex_style = WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0);
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                OUTPUT_CLASS,
                w!("DisplayStretch Output"),
                style,
                options.x,
                options.y,
                options.width as i32,
                options.height as i32,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .context("无法创建无边框全屏输出窗口")?;
        let window = OwnedWindow { hwnd };

        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                options.x,
                options.y,
                options.width as i32,
                options.height as i32,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            )
            .context("无法将输出窗口置顶并定位到目标显示器")?;
        }

        let factory: IDXGIFactory6 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .context("CreateDXGIFactory2")?;
        let luid = LUID {
            LowPart: options.adapter_luid as u32,
            HighPart: (options.adapter_luid >> 32) as i32,
        };
        let adapter: IDXGIAdapter1 =
            unsafe { factory.EnumAdapterByLuid(luid) }.with_context(|| {
                format!(
                    "找不到目标显示器绑定的显卡 LUID {:08X}:{:08X}",
                    luid.HighPart, luid.LowPart
                )
            })?;
        let adapter_desc = unsafe { adapter.GetDesc1() }.context("读取目标显卡描述失败")?;
        let adapter_name = String::from_utf16_lossy(
            &adapter_desc.Description[..adapter_desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(adapter_desc.Description.len())],
        );
        log::info!(
            "output device: {adapter_name} (LUID {:08X}:{:08X}) -> {}x{} on ({}, {})",
            luid.HighPart,
            luid.LowPart,
            options.width,
            options.height,
            options.x,
            options.y
        );

        let (device, context) = create_device(&adapter)?;

        // Try scRGB FP16 only when the user asked for HDR and Windows reports
        // HDR enabled on the target. Any failure falls back to SDR explicitly.
        let mut hdr_active = false;
        let mut hdr_fallback: Option<String> = None;
        let mut chosen_swap_chain: Option<IDXGISwapChain1> = None;
        if options.hdr_requested {
            if !options.hdr_supported {
                hdr_fallback = Some("目标显示器不支持 Windows HDR".into());
            } else if !options.hdr_enabled {
                hdr_fallback = Some("目标显示器未开启 Windows HDR".into());
            } else {
                match create_swap_chain(
                    &factory,
                    &device,
                    hwnd,
                    options.width,
                    options.height,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                ) {
                    Ok(swap_chain) => match swap_chain.cast::<IDXGISwapChain3>() {
                        Ok(swap3) => {
                            let supported = unsafe {
                                swap3
                                    .CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)
                            }
                            .map(|flags| (flags & 1) != 0)
                            .unwrap_or(false);
                            if supported {
                                match unsafe {
                                    swap3.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)
                                } {
                                    Ok(()) => {
                                        hdr_active = true;
                                        chosen_swap_chain = Some(swap_chain);
                                    }
                                    Err(error) => {
                                        hdr_fallback =
                                            Some(format!("无法设置 scRGB 输出色彩空间：{error}"));
                                    }
                                }
                            } else {
                                hdr_fallback = Some("交换链不支持 scRGB (G10) 色彩空间".into());
                            }
                        }
                        Err(error) => {
                            hdr_fallback = Some(format!("无法查询交换链色彩空间支持：{error}"));
                        }
                    },
                    Err(error) => {
                        hdr_fallback = Some(format!("FP16 HDR 交换链创建失败：{error}"));
                    }
                }
            }
        }
        if !hdr_active {
            if options.hdr_requested && hdr_fallback.is_none() {
                hdr_fallback = Some("HDR 管线不可用".into());
            }
            let swap_chain = create_swap_chain(
                &factory,
                &device,
                hwnd,
                options.width,
                options.height,
                DXGI_FORMAT_R8G8B8A8_UNORM,
            )
            .context("无法创建 SDR 翻转模型交换链")?;
            chosen_swap_chain = Some(swap_chain);
        }
        let swap_chain = chosen_swap_chain.expect("swap chain selection always yields one");
        unsafe {
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        }

        let back_buffer: ID3D11Texture2D =
            unsafe { swap_chain.GetBuffer(0) }.context("无法取得交换链后台纹理")?;
        let mut render_target = None;
        unsafe { device.CreateRenderTargetView(&back_buffer, None, Some(&mut render_target)) }
            .context("无法创建输出渲染目标视图")?;
        let render_target = render_target.ok_or_else(|| anyhow!("渲染目标视图为空"))?;

        let pipeline = Pipeline::new(&device)?;
        let sdr_white_nits = options.sdr_white_nits.clamp(40.0, 1000.0);

        if let Some(reason) = &hdr_fallback {
            if options.hdr_requested {
                log::warn!("HDR requested but output falls back to SDR: {reason}");
            }
        }
        log::info!(
            "output swap chain ready: {}x{}, {}, flip-discard, 2 buffers, SDR white {:.1} nits",
            options.width,
            options.height,
            if hdr_active {
                "scRGB FP16 HDR"
            } else {
                "SDR R8G8B8A8"
            },
            sdr_white_nits
        );

        Ok(Self {
            device,
            context,
            swap_chain,
            render_target,
            pipeline,
            width: options.width,
            height: options.height,
            hdr_active,
            hdr_fallback_reason: hdr_fallback,
            sdr_white_nits,
            last_submit_ms: 0.0,
            _window: window,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn hwnd(&self) -> isize {
        self._window.hwnd().0 as isize
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn hdr_active(&self) -> bool {
        self.hdr_active
    }

    pub fn hdr_fallback_reason(&self) -> Option<&str> {
        self.hdr_fallback_reason.as_deref()
    }

    pub fn color_space_label(&self) -> &'static str {
        if self.hdr_active {
            "HDR scRGB · FP16 (G10 / P709)"
        } else {
            "SDR · R8G8B8A8 UNORM"
        }
    }

    pub fn sdr_white_nits(&self) -> f32 {
        self.sdr_white_nits
    }

    pub fn device_removed(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }

    /// CPU time spent uploading constants and submitting the draw, excluding
    /// the vsync wait inside Present. Used for the performance readout.
    pub fn last_submit_ms(&self) -> f32 {
        self.last_submit_ms
    }

    fn present(&self) -> Result<()> {
        let result = unsafe { self.swap_chain.Present(1, DXGI_PRESENT(0)) }.ok();
        result.map_err(|error| anyhow!("Present 失败（设备可能被移除或输出目标已失效）：{error}"))
    }

    /// Warp one captured texture directly into the output swap chain.
    pub fn render_capture(
        &mut self,
        source: &ID3D11ShaderResourceView,
        source_size: (u32, u32),
        source_is_hdr: bool,
        plan: &RenderPlan,
        filter: SamplingFilter,
    ) -> Result<()> {
        if source_size.0 == 0 || source_size.1 == 0 {
            bail!("捕获纹理尺寸为空");
        }
        let constants = RenderConstants::new(
            plan,
            source_size,
            filter,
            source_is_hdr,
            self.hdr_active,
            self.sdr_white_nits,
        );
        let submit_started = std::time::Instant::now();
        self.pipeline.draw(
            &self.context,
            &self.render_target,
            Draw::Capture(&constants, source),
        )?;
        self.last_submit_ms = submit_started.elapsed().as_secs_f32() * 1000.0;
        self.present()
    }

    /// Draw the procedural calibration layer. No UI library is involved.
    pub fn render_calibration(
        &mut self,
        calibration: &Calibration,
        selected_handle: Option<usize>,
    ) -> Result<()> {
        let constants = CalibrationConstants::new(
            calibration,
            selected_handle,
            self.size(),
            self.hdr_active,
            self.sdr_white_nits,
        );
        let submit_started = std::time::Instant::now();
        self.pipeline.draw(
            &self.context,
            &self.render_target,
            Draw::Calibration(&constants),
        )?;
        self.last_submit_ms = submit_started.elapsed().as_secs_f32() * 1000.0;
        self.present()
    }
}

/// Create a shader resource view for the texture delivered by WGC. The SRV
/// must not outlive the frame that owns the underlying surface; the engine
/// creates and drops it for each captured frame.
pub fn create_texture_srv(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11ShaderResourceView> {
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    unsafe { device.CreateShaderResourceView(texture, None, Some(&mut srv)) }
        .context("CreateShaderResourceView(captured frame)")?;
    srv.ok_or_else(|| anyhow!("捕获帧着色器资源视图为空"))
}

impl Drop for OutputSurface {
    fn drop(&mut self) {
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        // Fields then drop in declaration order; `_window` is last.
    }
}

// Preserve the complete projective last row, including H[8].
fn shader_matrix(m: [f32; 9]) -> [[f32; 4]; 4] {
    [
        [m[0], m[1], m[2], 0.0],
        [m[3], m[4], m[5], 0.0],
        [m[6], m[7], m[8], 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

impl RenderConstants {
    fn new(
        plan: &RenderPlan,
        source_size: (u32, u32),
        filter: SamplingFilter,
        source_is_hdr: bool,
        hdr_active: bool,
        sdr_white_nits: f32,
    ) -> Self {
        Self {
            inv_map: shader_matrix(plan.inverse),
            src_size: [source_size.0 as f32, source_size.1 as f32],
            dst_size: plan.output_size,
            rotation: plan.rotation.quarter_turns(),
            filter_mode: filter.shader_value(),
            source_is_hdr: u32::from(source_is_hdr),
            output_is_hdr: u32::from(hdr_active),
            sdr_white_nits,
            exposure: 1.0,
            padding: [0.0; 2],
        }
    }
}

impl CalibrationConstants {
    fn new(
        calibration: &Calibration,
        selected_handle: Option<usize>,
        (width, height): (u32, u32),
        hdr_active: bool,
        sdr_white_nits: f32,
    ) -> Self {
        let cal = calibration.sanitized();
        let active = cal.effective_rect();
        // Keep the handles visible while a user corrects an invalid quad.
        // The panel reports validation errors once, outside the render loop.
        let pattern_inverse = if cal.perspective_enabled {
            solve_homography(cal.quad)
                .map(|h| h.inverse)
                .unwrap_or_else(|_| affine_matrix_for_rect(active))
        } else {
            affine_matrix_for_rect(active)
        };
        let mut quad = [[0.0_f32; 4]; 4];
        for (slot, point) in quad.iter_mut().zip(cal.quad.iter()) {
            slot[0] = point[0];
            slot[1] = point[1];
        }
        Self {
            pattern_inv: shader_matrix(pattern_inverse.as_f32()),
            active_uv: [active.x, active.y, active.w, active.h],
            dst_size: [width as f32, height as f32],
            sdr_white_scale: (sdr_white_nits / 80.0).max(0.1),
            output_is_hdr: u32::from(hdr_active),
            ref_aspect: cal.reference_aspect,
            perspective_enabled: u32::from(cal.perspective_enabled),
            selected_handle: selected_handle
                .filter(|index| *index < 4)
                .map(|index| index as u32)
                .unwrap_or(u32::MAX),
            rotation: cal.rotation.quarter_turns(),
            quad,
        }
    }
}

enum Draw<'a> {
    Capture(&'a RenderConstants, &'a ID3D11ShaderResourceView),
    Calibration(&'a CalibrationConstants),
}

impl Pipeline {
    fn draw(
        &self,
        context: &ID3D11DeviceContext,
        target: &ID3D11RenderTargetView,
        draw: Draw<'_>,
    ) -> Result<()> {
        unsafe {
            let (shader, buffer, source, [width, height]) = match draw {
                Draw::Capture(constants, srv) => {
                    update_constant_buffer(context, &self.render_cb, constants)?;
                    (
                        &self.render_ps,
                        &self.render_cb,
                        Some(srv.clone()),
                        constants.dst_size,
                    )
                }
                Draw::Calibration(constants) => {
                    update_constant_buffer(context, &self.calibration_cb, constants)?;
                    (
                        &self.calibration_ps,
                        &self.calibration_cb,
                        None,
                        constants.dst_size,
                    )
                }
            };
            context.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0]);
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width,
                Height: height,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.IASetInputLayout(None);
            context.RSSetState(&self.rasterizer);
            context.OMSetBlendState(None, None, u32::MAX);
            context.VSSetShader(&self.render_vs, None);

            context.PSSetShader(shader, None);
            context.PSSetConstantBuffers(0, Some(&[Some(buffer.clone())]));
            context.PSSetShaderResources(0, Some(&[source]));
            context.Draw(3, 0);
            // Release WGC's texture before the frame returns to the pool.
            context.PSSetShaderResources(0, Some(&[None]));
            context.PSSetConstantBuffers(0, Some(&[None]));
        }
        Ok(())
    }

    fn new(device: &ID3D11Device) -> Result<Self> {
        let render_source = include_str!("../../shaders/render.hlsl");
        let calibration_source = include_str!("../../shaders/calibration.hlsl");

        let vs_blob = compile_shader(render_source, "render.hlsl", "VSMain", "vs_5_0")?;
        let ps_blob = compile_shader(render_source, "render.hlsl", "PSRender", "ps_5_0")?;
        let cal_blob = compile_shader(
            calibration_source,
            "calibration.hlsl",
            "PSCalibration",
            "ps_5_0",
        )?;

        let mut render_vs = None;
        let mut render_ps = None;
        let mut calibration_ps = None;
        unsafe {
            device
                .CreateVertexShader(blob_bytes(&vs_blob), None, Some(&mut render_vs))
                .context("CreateVertexShader(VSMain)")?;
            device
                .CreatePixelShader(blob_bytes(&ps_blob), None, Some(&mut render_ps))
                .context("CreatePixelShader(PSRender)")?;
            device
                .CreatePixelShader(blob_bytes(&cal_blob), None, Some(&mut calibration_ps))
                .context("CreatePixelShader(PSCalibration)")?;
        }

        let render_cb = create_constant_buffer(device, size_of::<RenderConstants>())?;
        let calibration_cb = create_constant_buffer(device, size_of::<CalibrationConstants>())?;

        let mut rasterizer: Option<ID3D11RasterizerState> = None;
        let raster_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            FrontCounterClockwise: BOOL(0),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: BOOL(1),
            ScissorEnable: BOOL(0),
            MultisampleEnable: BOOL(0),
            AntialiasedLineEnable: BOOL(0),
        };
        unsafe { device.CreateRasterizerState(&raster_desc, Some(&mut rasterizer)) }
            .context("CreateRasterizerState")?;

        Ok(Self {
            render_vs: render_vs.ok_or_else(|| anyhow!("顶点着色器为空"))?,
            render_ps: render_ps.ok_or_else(|| anyhow!("渲染像素着色器为空"))?,
            calibration_ps: calibration_ps.ok_or_else(|| anyhow!("校准像素着色器为空"))?,
            render_cb,
            calibration_cb,
            rasterizer: rasterizer.ok_or_else(|| anyhow!("光栅化状态为空"))?,
        })
    }
}

fn affine_matrix_for_rect(rect: crate::calibration::NormRect) -> Mat3 {
    let inv_w = 1.0 / rect.w.max(f32::EPSILON) as f64;
    let inv_h = 1.0 / rect.h.max(f32::EPSILON) as f64;
    Mat3([
        inv_w,
        0.0,
        -(rect.x as f64) * inv_w,
        0.0,
        inv_h,
        -(rect.y as f64) * inv_h,
        0.0,
        0.0,
        1.0,
    ])
}

fn create_device(adapter: &IDXGIAdapter1) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let adapter_base: windows::Win32::Graphics::Dxgi::IDXGIAdapter =
        adapter.cast().context("IDXGIAdapter cast")?;
    let create = |flags: D3D11_CREATE_DEVICE_FLAG| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL::default();
        unsafe {
            D3D11CreateDevice(
                Some(&adapter_base),
                D3D_DRIVER_TYPE_UNKNOWN,
                windows::Win32::Foundation::HMODULE::default(),
                flags,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut feature),
                Some(&mut context),
            )?;
        }
        Ok((
            device.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?,
            context.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?,
        ))
    };

    let base_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let result = if cfg!(debug_assertions) {
        create(D3D11_CREATE_DEVICE_FLAG(
            base_flags.0 | D3D11_CREATE_DEVICE_DEBUG.0,
        ))
        .or_else(|_| create(base_flags))
    } else {
        create(base_flags)
    };
    result.context("无法在目标显示器所在显卡上创建 Direct3D 11 设备")
}

fn create_swap_chain(
    factory: &IDXGIFactory6,
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> Result<IDXGISwapChain1> {
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: format,
        Stereo: BOOL(0),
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
    let factory2: IDXGIFactory2 = factory.cast().context("IDXGIFactory2 cast")?;
    let swap_chain = unsafe { factory2.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) }
        .with_context(|| format!("CreateSwapChainForHwnd({width}x{height}, {format:?})"))?;
    Ok(swap_chain)
}

fn compile_shader(source: &str, filename: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let entry = CString::new(entry).context("shader entry contains NUL")?;
    let target = CString::new(target).context("shader target contains NUL")?;
    let filename_c = CString::new(filename).context("shader filename contains NUL")?;
    let flags = D3DCOMPILE_ENABLE_STRICTNESS
        | if cfg!(debug_assertions) {
            D3DCOMPILE_DEBUG
        } else {
            D3DCOMPILE_OPTIMIZATION_LEVEL3
        };
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let result = unsafe {
        D3DCompile(
            source.as_ptr() as *const c_void,
            source.len(),
            PCSTR(filename_c.as_ptr() as *const u8),
            None,
            None::<&ID3DInclude>,
            PCSTR(entry.as_ptr() as *const u8),
            PCSTR(target.as_ptr() as *const u8),
            flags,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(error) = result {
        let detail = errors
            .map(|blob| String::from_utf8_lossy(blob_bytes(&blob)).into_owned())
            .unwrap_or_else(|| "no compiler diagnostic".into());
        bail!("HLSL 编译失败（{filename} / {target:?}）：{error}\n{detail}");
    }
    code.ok_or_else(|| anyhow!("HLSL 编译器没有返回字节码（{filename}）"))
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe {
        let size = blob.GetBufferSize();
        let pointer = blob.GetBufferPointer() as *const u8;
        if size == 0 || pointer.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(pointer, size)
        }
    }
}

fn create_constant_buffer(device: &ID3D11Device, byte_width: usize) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: byte_width as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buffer = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer)) }
        .with_context(|| format!("CreateBuffer(constant, {byte_width} bytes)"))?;
    buffer.ok_or_else(|| anyhow!("常量缓冲区为空"))
}

unsafe fn update_constant_buffer<T: Copy>(
    context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    value: &T,
) -> Result<()> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context.Map(
            &buffer.clone(),
            0,
            D3D11_MAP_WRITE_DISCARD,
            0,
            Some(&mut mapped),
        )
    }
    .context("Map(constant buffer)")?;
    if !mapped.pData.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(
                value as *const T as *const u8,
                mapped.pData as *mut u8,
                size_of::<T>(),
            );
        }
    }
    unsafe { context.Unmap(buffer, 0) };
    Ok(())
}

// Keep geometry and GDI imports used even when a build has no optional log path.
#[allow(dead_code)]
fn _type_anchors() {
    let _ = (
        GeometryError::ZeroOutput,
        HBRUSH::default(),
        BOOL(0),
        DXGI_SWAP_CHAIN_FLAG(0),
        D3D11_BIND_RENDER_TARGET,
    );
}

#[cfg(test)]
mod tests;
