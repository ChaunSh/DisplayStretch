//! Developer hardware probe. Runs real display / renderer / WGC operations for
//! acceptance evidence. It briefly opens real topmost windows when requested.
//!
//!   cargo run --example hw_probe -- topology
//!   cargo run --example hw_probe -- calibration [display_index] [frames]
//!   cargo run --example hw_probe -- capture [display_index] [seconds]

use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use displaystretch::calibration::Calibration;
use displaystretch::platform::capture_wgc::{CaptureSession, CaptureTarget};
use displaystretch::platform::display_topo;
use displaystretch::platform::render_d3d11::{
    OutputCreateOptions, OutputSurface, create_texture_srv,
};
use displaystretch::platform::runtime;

fn main() {
    runtime::init_process_dpi_awareness();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("topology");
    let result = match mode {
        "topology" => topology(),
        "calibration" => calibration(
            args.get(1)
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            args.get(2)
                .and_then(|value| value.parse().ok())
                .unwrap_or(12),
        ),
        "capture" => capture(
            args.get(1)
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            args.get(2)
                .and_then(|value| value.parse().ok())
                .unwrap_or(3),
        ),
        _ => Err(anyhow!("unknown mode {mode}")),
    };
    if let Err(error) = result {
        eprintln!("hw_probe {mode} FAILED: {error:#}");
        std::process::exit(1);
    }
}

fn topology() -> Result<()> {
    let displays = display_topo::enumerate_displays();
    println!("displays: {}", displays.len());
    for (index, display) in displays.iter().enumerate() {
        println!(
            "[{index}] friendly={:?}\n     gdi={} luid={} target_id={} rect=({}, {}) {}x{} @ {:.3}Hz rot={}\n     adapter={:?} kind={:?} primary={} is_vdd={} output_tech={}\n     hdr_supported={} hdr_enabled={} bpc={} sdr_white={:.1}nits",
            display.friendly_name,
            display.key.gdi_device,
            display.key.luid_text(),
            display.key.target_id,
            display.x,
            display.y,
            display.width,
            display.height,
            display.refresh_hz,
            display.rotation_deg,
            display.adapter_name,
            display.device_kind,
            display.is_primary,
            display.is_vdd,
            display.output_technology,
            display.hdr_supported,
            display.hdr_enabled,
            display.bits_per_color,
            display.sdr_white_nits,
        );
    }
    let windows = display_topo::list_capture_windows();
    println!("capture windows: {}", windows.len());
    for window in windows.iter().take(12) {
        println!(
            "  hwnd={} minimized={} '{}' {}x{}",
            window.hwnd, window.minimized, window.title, window.width, window.height
        );
    }
    let vdd = displaystretch::platform::vdd_bridge::probe();
    println!("vdd: {:?}", vdd);
    let _ = displaystretch::platform::capture_wgc::capture_supported();
    Ok(())
}

fn select_display(
    index: usize,
) -> Result<(displaystretch::model::DisplayInfo, OutputCreateOptions)> {
    let displays = display_topo::enumerate_displays();
    if displays.is_empty() {
        return Err(anyhow!("no active displays"));
    }
    // Default 0 (primary) for the calibration smoke; the capture probe defaults
    // to a non-primary target if index is 0 and one exists, so the captured
    // desktop is not covered by our own output window.
    let display = if index == 0 {
        displays.first().unwrap().clone()
    } else {
        displays
            .get(index)
            .cloned()
            .ok_or_else(|| anyhow!("display index out of range"))?
    };
    let options = OutputCreateOptions {
        x: display.x,
        y: display.y,
        width: display.width,
        height: display.height,
        adapter_luid: display.key.adapter_luid,
        hdr_requested: false,
        hdr_supported: display.hdr_supported,
        hdr_enabled: display.hdr_enabled,
        sdr_white_nits: display.sdr_white_nits,
    };
    Ok((display, options))
}

fn calibration(display_index: usize, frames: u32) -> Result<()> {
    let (display, mut options) = select_display(display_index)?;
    // Exercise the real HDR swap chain when the target reports Windows HDR
    // enabled. Set DS_SMOKE_SDR=1 to force the SDR path for comparison.
    options.hdr_requested = std::env::var("DS_SMOKE_FORCE_HDR").ok().as_deref() == Some("1")
        || (display.hdr_enabled && std::env::var("DS_SMOKE_SDR").ok().as_deref() != Some("1"));
    println!(
        "calibration smoke target [{display_index}] {:?} ({}) {}x{} at ({}, {})",
        display.friendly_name,
        display.key.gdi_device,
        display.width,
        display.height,
        display.x,
        display.y
    );
    let mut output = OutputSurface::create(&options).context("OutputSurface::create")?;
    let calibration = Calibration {
        left: 0.04,
        right: 0.04,
        top: 0.04,
        bottom: 0.04,
        perspective_enabled: true,
        quad: [[0.1, 0.1], [0.9, 0.08], [0.82, 0.9], [0.18, 0.92]],
        ..Default::default()
    };
    let started = Instant::now();
    for _ in 0..frames {
        output.render_calibration(&calibration, Some(2))?;
        std::thread::sleep(Duration::from_millis(16));
    }
    let elapsed = started.elapsed();
    println!(
        "calibration OK: frames={frames} elapsed={:.2}s color={:?} hdr={} fallback={:?} last_submit_ms={:.4} device_removed={}",
        elapsed.as_secs_f32(),
        output.color_space_label(),
        output.hdr_active(),
        output.hdr_fallback_reason(),
        output.last_submit_ms(),
        output.device_removed()
    );
    drop(output);
    Ok(())
}

fn capture(display_index: usize, seconds: u64) -> Result<()> {
    let displays = display_topo::enumerate_displays();
    if displays.is_empty() {
        return Err(anyhow!("no active displays"));
    }
    let (display, mut options) = select_display(display_index)?;
    options.hdr_requested =
        display.hdr_enabled && std::env::var("DS_SMOKE_SDR").ok().as_deref() != Some("1");
    println!(
        "capture smoke: primary monitor -> output [{display_index}] {:?} ({}) {}x{}",
        display.friendly_name, display.key.gdi_device, display.width, display.height
    );
    let mut output = OutputSurface::create(&options).context("OutputSurface::create")?;
    // Diagnostic override: capture a different monitor than the Windows
    // primary (for example the VDD monitor at index 2) while still presenting
    // to `display_index`. Defaults to the historical primary-monitor source.
    let source_index = std::env::var("DS_SMOKE_CAPTURE_INDEX")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or_else(|| {
            displays
                .iter()
                .position(|display| display.is_primary)
                .unwrap_or(0)
        });
    let capture_display = displays
        .get(source_index)
        .ok_or_else(|| anyhow!("capture source display index {source_index} is out of range"))?;
    let capture_handle = display_topo::monitor_handle_for_key(&capture_display.key)
        .ok_or_else(|| anyhow!("capture source monitor handle is unavailable"))?;
    let prefer_hdr = capture_display.hdr_enabled
        && std::env::var("DS_SMOKE_CAPTURE_SDR").ok().as_deref() != Some("1");
    println!(
        "capture source: [{source_index}] {:?} {}x{} hdr_enabled={} prefer_hdr={prefer_hdr}",
        capture_display.friendly_name,
        capture_display.width,
        capture_display.height,
        capture_display.hdr_enabled
    );
    let mut capture = CaptureSession::start(
        output.device(),
        CaptureTarget::Monitor(capture_handle),
        prefer_hdr,
    )
    .context("CaptureSession::start(Monitor source)")?;
    let duration = Duration::from_secs(seconds.clamp(1, 15));
    let deadline = Instant::now() + duration;
    let mut frame_count = 0_u32;
    let mut srv_count = 0_u32;
    let mut last_error = None;
    while Instant::now() < deadline {
        match capture.poll_frame() {
            Ok(Some(frame)) => {
                frame_count += 1;
                let srv = create_texture_srv(output.device(), frame.texture())
                    .context("create_texture_srv")?;
                // Exercise the actual capture warp once per captured frame.
                let calibration = displaystretch::calibration::Calibration::default();
                let plan = calibration.render_plan(
                    output.size().0,
                    output.size().1,
                    frame.texture_size.0 as f32 / frame.texture_size.1.max(1) as f32,
                    false,
                )?;
                output.render_capture(
                    &srv,
                    frame.texture_size,
                    frame.is_hdr(),
                    &plan,
                    displaystretch::model::SamplingFilter::Bicubic,
                )?;
                srv_count += 1;
                if frame_count <= 3 {
                    println!(
                        "  frame {frame_count}: texture={:?} content={:?} format={:?} srv_ok={}",
                        frame.texture_size, frame.content_size, frame.pixel_format, srv_count
                    );
                }
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(8)),
            Err(error) => {
                last_error = Some(format!("{error:#}"));
                break;
            }
        }
    }
    println!(
        "capture smoke result: captured_frames={frame_count} srv_and_shader_presented={srv_count} capture_is_closed={} capture_is_hdr={} capture_size={:?} output_color={:?} output_hdr={} fallback={:?} last_error={:?}",
        capture.is_closed(),
        capture.is_hdr(),
        capture.texture_size(),
        output.color_space_label(),
        output.hdr_active(),
        output.hdr_fallback_reason(),
        last_error
    );
    drop(capture);
    drop(output);
    if frame_count == 0 || srv_count == 0 {
        return Err(anyhow!("WGC delivered no usable frame"));
    }
    Ok(())
}
