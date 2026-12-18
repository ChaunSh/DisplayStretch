//! Panel-only WGC previews. The renderer samples the capture texture directly.
//! No CPU pixels, readbacks, files, or references to the output device.
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use egui_directx11::Renderer;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;

use super::logic;
use crate::model::{AppSettings, DisplayInfo, EngineSnapshot, MonitorKey, OutputMode};
use crate::platform::{
    capture_wgc::{CaptureSession, CaptureTarget, CapturedFrame},
    display_topo,
    render_d3d11::create_texture_srv,
    runtime,
};

#[derive(Clone, PartialEq, Eq)]
enum Input {
    Screen(MonitorKey),
    Window(i64, String),
}

impl Input {
    fn open(&self, device: &ID3D11Device) -> Result<CaptureSession> {
        let target = match self {
            Self::Screen(key) => {
                let Some(handle) = display_topo::monitor_handle_for_key(key) else {
                    bail!("显示器已断开");
                };
                CaptureTarget::Monitor(handle)
            }
            Self::Window(hwnd, title) => {
                let state = runtime::window_state(*hwnd as isize);
                if !state.visible
                    || state.minimized
                    || state.capture_protected
                    || state.title.trim() != title.trim()
                {
                    bail!("窗口不可捕获，请还原或重新选择");
                }
                CaptureTarget::Window(*hwnd as isize)
            }
        };
        CaptureSession::preview(device, target)
    }
}

fn inputs(settings: &AppSettings, snapshot: &EngineSnapshot) -> [Option<Input>; 2] {
    let screen = |display: &DisplayInfo| {
        display
            .has_desktop()
            .then(|| Input::Screen(display.key.clone()))
    };
    let source = if settings.mode == OutputMode::Window {
        settings.source.window().and_then(|(hwnd, title)| {
            snapshot
                .windows
                .iter()
                .any(|w| w.hwnd == hwnd && w.title.trim() == title.trim())
                .then(|| Input::Window(hwnd, title.to_owned()))
        })
    } else {
        logic::source_display(settings, snapshot).and_then(screen)
    };
    let target = logic::selected_display(settings, snapshot).and_then(screen);
    [source, target]
}

#[derive(Default)]
pub(super) struct Feed {
    input: Option<Input>,
    // Keep the frame checked out until its SRV is unregistered. The second
    // pool buffer remains available to the compositor.
    frame: Option<(egui::TextureId, CapturedFrame)>,
    session: Option<CaptureSession>,
    next_poll: Option<Instant>,
    waiting_since: Option<Instant>,
    error: Option<String>,
}

impl Feed {
    pub(super) fn image(&self) -> Option<(egui::TextureId, (u32, u32))> {
        self.frame.as_ref().map(|(id, f)| (*id, f.content_size))
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn release_frame(&mut self, renderer: &mut Renderer) {
        if let Some((id, _frame)) = self.frame.take() {
            renderer.unregister_user_texture(id);
        }
    }

    fn reset(&mut self, renderer: &mut Renderer) {
        self.release_frame(renderer);
        *self = Self::default();
    }

    fn poll(&mut self, device: &ID3D11Device, renderer: &mut Renderer, now: Instant) -> Result<()> {
        let Some(input) = &self.input else {
            return Ok(());
        };
        if self.session.is_none() {
            self.session = Some(input.open(device)?);
            self.waiting_since = Some(now);
        }
        if let Input::Window(hwnd, _) = input {
            let state = runtime::window_state(*hwnd as isize);
            if !state.visible || state.minimized || state.capture_protected {
                bail!("窗口不可见或受保护");
            }
        }
        let session = self.session.as_mut().unwrap();
        if let Some(frame) = session.poll_frame()? {
            let srv = create_texture_srv(device, frame.texture())?;
            if self.frame.is_none() {
                log::info!(
                    "实时预览收到首帧 {}×{}",
                    frame.content_size.0,
                    frame.content_size.1
                );
            }
            self.release_frame(renderer);
            self.frame = Some((renderer.register_user_texture(srv), frame));
            self.waiting_since = None;
            self.error = None;
        } else if self
            .waiting_since
            .is_some_and(|t| now.duration_since(t) > Duration::from_secs(5))
        {
            bail!("预览超时");
        } else if session.content_size().0 == 0 {
            self.release_frame(renderer);
            self.waiting_since.get_or_insert(now);
        }
        Ok(())
    }

    fn update(&mut self, device: &ID3D11Device, renderer: &mut Renderer, input: Option<Input>) {
        if self.input != input {
            self.reset(renderer);
            self.input = input;
        }
        let now = Instant::now();
        if self.input.is_none() || self.next_poll.is_some_and(|t| now < t) {
            return;
        }
        self.next_poll = Some(now + Duration::from_millis(66));
        if let Err(e) = self.poll(device, renderer, now) {
            self.release_frame(renderer);
            self.session = None;
            if self.error.is_none() {
                log::warn!("实时预览暂不可用：{e:#}");
            }
            self.error = Some(format!("{e:#}"));
            self.next_poll = Some(now + Duration::from_secs(3));
        }
    }
}

#[derive(Default)]
pub(super) struct Previews(pub(super) [Feed; 2]);

impl Previews {
    pub(super) fn stop(&mut self, renderer: &mut Renderer) {
        for feed in &mut self.0 {
            feed.reset(renderer);
        }
    }

    pub(super) fn update(
        &mut self,
        device: &ID3D11Device,
        renderer: &mut Renderer,
        settings: &AppSettings,
        snapshot: &EngineSnapshot,
    ) {
        for (feed, input) in self.0.iter_mut().zip(inputs(settings, snapshot)) {
            feed.update(device, renderer, input);
        }
    }
}
