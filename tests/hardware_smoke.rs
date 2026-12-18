//! Ignored-by-default hardware smoke tests. Run explicitly on an interactive
//! Windows desktop:
//!
//! ```text
//! cargo test --test hardware_smoke -- --ignored --nocapture --test-threads=1
//! ```
//!
//! These tests briefly open the real topmost output window and draw frames.
//! They do not write any captured pixels to disk.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use displaystretch::calibration::Calibration;
use displaystretch::platform::capture_wgc::{CaptureSession, CaptureTarget};
use displaystretch::platform::display_topo;
use displaystretch::platform::render_d3d11::{
    OutputCreateOptions, OutputSurface, create_texture_srv,
};
use displaystretch::platform::runtime;

fn first_display_and_options() -> (displaystretch::model::DisplayInfo, OutputCreateOptions) {
    runtime::init_process_dpi_awareness();
    let displays = display_topo::enumerate_displays();
    assert!(
        !displays.is_empty(),
        "an interactive desktop with a display is required"
    );
    let display = displays
        .iter()
        .find(|display| !display.is_primary)
        .unwrap_or(&displays[0])
        .clone();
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
    (display, options)
}

#[test]
#[ignore = "requires an interactive Windows desktop with a display; briefly opens a topmost window"]
fn calibration_overlay_renders_on_real_gpu() {
    let (display, options) = first_display_and_options();
    let mut output =
        OutputSurface::create(&options).expect("create output surface on target adapter");
    assert_eq!(output.size(), (display.width, display.height));
    let calibration = Calibration {
        left: 0.04,
        right: 0.04,
        top: 0.04,
        bottom: 0.04,
        perspective_enabled: true,
        quad: [[0.1, 0.1], [0.9, 0.08], [0.82, 0.9], [0.18, 0.92]],
        ..Default::default()
    };
    for _ in 0..3 {
        output
            .render_calibration(&calibration, Some(2))
            .expect("calibration shader must render");
    }
    assert!(!output.device_removed());
    println!(
        "calibration smoke OK on {} ({}×{}), color={}, last_submit_ms={:.3}",
        display.friendly_name,
        display.width,
        display.height,
        output.color_space_label(),
        output.last_submit_ms()
    );
}

#[test]
#[ignore = "requires an interactive Windows desktop and a capturable primary monitor; briefly opens a topmost window"]
fn wgc_monitor_capture_and_shader_binding_work_together() {
    let (_display, options) = first_display_and_options();
    let output = OutputSurface::create(&options).expect("create output surface on target adapter");
    let primary = display_topo::primary_monitor_handle();
    assert_ne!(primary, 0);
    let mut capture =
        CaptureSession::start(output.device(), CaptureTarget::Monitor(primary), false)
            .expect("start real WGC capture on the shared D3D11 device");
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut frame_count = 0_u32;
    let mut bound_srv = false;
    while Instant::now() < deadline && frame_count < 3 {
        match capture.poll_frame() {
            Ok(Some(frame)) => {
                frame_count += 1;
                let srv = create_texture_srv(output.device(), frame.texture())
                    .expect("create SRV for the WGC-owned D3D11 texture");
                bound_srv = true;
                println!(
                    "WGC frame {frame_count}: texture={:?} content={:?} format={:?}",
                    frame.texture_size, frame.content_size, frame.pixel_format
                );
                drop(srv);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => panic!("WGC poll failed: {error:#}"),
        }
    }
    assert!(
        frame_count > 0,
        "WGC did not deliver any monitor frame within 6 seconds"
    );
    assert!(bound_srv);
    assert!(!capture.is_closed());
    drop(capture);
    drop(output);
}

#[test]
#[ignore = "diagnostic only; prints the real display topology on this machine"]
fn diagnose_topology_snapshot() {
    let displays = display_topo::enumerate_displays();
    assert!(!displays.is_empty());
    for (index, display) in displays.iter().enumerate() {
        println!(
            "[{index}] {} | gdi={} | luid={} target={} | {}x{}@{} at ({},{}) kind={:?} primary={} vdd={} hdr_supported={} hdr_enabled={} white={:.1}",
            display.friendly_name,
            display.key.gdi_device,
            display.key.luid_text(),
            display.key.target_id,
            display.width,
            display.height,
            display.refresh_hz,
            display.x,
            display.y,
            display.device_kind,
            display.is_primary,
            display.is_vdd,
            display.hdr_supported,
            display.hdr_enabled,
            display.sdr_white_nits
        );
    }
    let _ = (Arc::new(AtomicBool::new(false)).load(Ordering::Relaxed),);
}

#[test]
#[ignore = "requires an interactive Windows desktop with VDD installed and advertising 1920x1080@60; briefly opens a topmost window and attaches/detaches the virtual display"]
fn vdd_a3_engine_end_to_end_when_vdd_present() {
    use std::sync::mpsc;

    use displaystretch::engine::spawn_engine;
    use displaystretch::model::{
        ActiveMode, AppSettings, EngineCommand, EnginePhase, OutputMode, SharedControl,
    };
    use displaystretch::platform::vdd_bridge;

    runtime::init_process_dpi_awareness();
    let probe = vdd_bridge::probe();
    assert!(
        probe.ready(),
        "VDD must be installed and ready for this test: {:?}",
        probe
    );
    let displays_before = display_topo::enumerate_displays();
    let target = displays_before
        .iter()
        .find(|d| !d.is_vdd && !d.is_primary)
        .or_else(|| displays_before.iter().find(|d| !d.is_vdd))
        .expect("a physical output target display is required")
        .clone();

    let mut settings = AppSettings {
        target: Some(target.key.clone()),
        mode: OutputMode::VirtualStandard,
        ..Default::default()
    };
    settings.virtual_display.a3_width = 1920;
    settings.virtual_display.a3_height = 1080;
    settings.virtual_display.refresh_hz = 60;
    settings.virtual_display.disable_on_exit = true;

    let shared = SharedControl::default();
    *shared.settings.lock().unwrap() = settings;
    let (tx, rx) = mpsc::channel();
    let handle = spawn_engine(shared.clone(), rx).expect("spawn real engine thread");

    tx.send(EngineCommand::Start(OutputMode::VirtualStandard))
        .expect("send Start(VirtualStandard)");

    let deadline = Instant::now() + Duration::from_secs(25);
    let running_snapshot = loop {
        let snap = shared.snapshot.lock().unwrap().clone();
        if snap.phase == EnginePhase::Running {
            break snap;
        }
        if snap.phase == EnginePhase::Error {
            let _ = tx.send(EngineCommand::Shutdown);
            let _ = handle.join();
            panic!(
                "A3 start failed: {} — {}",
                snap.status_headline, snap.status_detail
            );
        }
        if Instant::now() >= deadline {
            let _ = tx.send(EngineCommand::Shutdown);
            let _ = handle.join();
            panic!(
                "A3 start timed out in phase {:?}: {} — {}",
                snap.phase, snap.status_headline, snap.status_detail
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    assert_eq!(
        running_snapshot.active_mode,
        Some(ActiveMode::Output(OutputMode::VirtualStandard))
    );
    assert!(running_snapshot.virtual_display.active);
    let vdd_key = running_snapshot
        .virtual_display
        .virtual_monitor
        .clone()
        .expect("virtual_monitor must be populated when running A3");
    assert!(
        running_snapshot.single_gpu,
        "expected same-GPU affinity for VDD {:?} vs target {:?}; note={:?}",
        vdd_key, target.adapter_name, running_snapshot.gpu_affinity_note
    );
    assert!(running_snapshot.zero_copy);
    assert!(running_snapshot.gpu_affinity_note.is_none());
    assert_eq!(running_snapshot.capture_size, Some([1920, 1080]));
    assert_eq!(
        running_snapshot.output_size,
        Some([target.width, target.height])
    );

    // Let the live A3 pipeline run briefly, then verify emergency stop + ghost-display cleanup.
    std::thread::sleep(Duration::from_millis(1500));
    let mid_snapshot = shared.snapshot.lock().unwrap().clone();
    assert_eq!(mid_snapshot.phase, EnginePhase::Running);
    println!(
        "VDD A3 live OK: source={} (1920x1080, luid={}) -> target={} ({}x{}), color={}, single_gpu={}, zero_copy={}, fps={:.1}, submit_ms={:.3}",
        vdd_key.gdi_device,
        vdd_key.luid_text(),
        target.key.gdi_device,
        target.width,
        target.height,
        mid_snapshot.color_space,
        mid_snapshot.single_gpu,
        mid_snapshot.zero_copy,
        mid_snapshot.perf.fps,
        mid_snapshot.perf.frame_ms
    );

    tx.send(EngineCommand::Emergency).expect("send Emergency");
    let stop_deadline = Instant::now() + Duration::from_secs(10);
    let stopped = loop {
        let snap = shared.snapshot.lock().unwrap().clone();
        if snap.phase == EnginePhase::Idle && snap.emergency_triggered {
            break snap;
        }
        if Instant::now() >= stop_deadline {
            let _ = tx.send(EngineCommand::Shutdown);
            let _ = handle.join();
            panic!(
                "Emergency did not return engine to Idle within 10s: {:?}",
                snap.phase
            );
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    assert!(stopped.active_mode.is_none());
    assert!(!stopped.virtual_display.active);

    tx.send(EngineCommand::Shutdown).expect("send Shutdown");
    handle.join().expect("engine thread joined cleanly");

    // Verify no ghost VDD display remains attached to the Windows desktop.
    std::thread::sleep(Duration::from_millis(500));
    let displays_after = display_topo::enumerate_displays();
    let vdd_remaining = displays_after.iter().filter(|d| d.is_vdd).count();
    println!(
        "VDD A3 cleanup OK: active displays after EmergencyStop = {} (vdd_remaining={})",
        displays_after.len(),
        vdd_remaining
    );
    assert_eq!(
        vdd_remaining, 0,
        "expected VDD virtual display to be detached cleanly without ghost monitor remaining"
    );
}

#[test]
#[ignore = "requires an interactive Windows desktop; verifies engine thread exit does not tear down WinRT MTA before subsequent WGC capture"]
fn engine_a1_then_main_thread_wgc_survives_mta_lifecycle() {
    use std::sync::mpsc;

    use displaystretch::engine::spawn_engine;
    use displaystretch::model::{
        ActiveMode, AppSettings, EngineCommand, EnginePhase, OutputMode, SharedControl,
    };

    runtime::init_process_dpi_awareness();
    let (target, options) = first_display_and_options();
    let source = display_topo::enumerate_displays()
        .into_iter()
        .find(|d| d.key != target.key && !d.is_vdd)
        .expect("A1 requires two independent monitors");
    let settings = AppSettings {
        target: Some(target.key.clone()),
        mirror_source: Some(source.key.clone()),
        mode: OutputMode::MirrorPrimary,
        ..Default::default()
    };

    let shared = SharedControl::default();
    *shared.settings.lock().unwrap() = settings;
    let (tx, rx) = mpsc::channel();
    let handle = spawn_engine(shared.clone(), rx).expect("spawn real engine thread");

    tx.send(EngineCommand::Start(OutputMode::MirrorPrimary))
        .expect("send Start(MirrorPrimary)");

    let deadline = Instant::now() + Duration::from_secs(10);
    let running = loop {
        let snap = shared.snapshot.lock().unwrap().clone();
        if snap.phase == EnginePhase::Running {
            break snap;
        }
        if snap.phase == EnginePhase::Error {
            let _ = tx.send(EngineCommand::Shutdown);
            let _ = handle.join();
            panic!(
                "A1 start failed: {} — {}",
                snap.status_headline, snap.status_detail
            );
        }
        assert!(Instant::now() < deadline, "A1 start timed out");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        running.active_mode,
        Some(ActiveMode::Output(OutputMode::MirrorPrimary))
    );
    assert_eq!(running.active_source, Some(source.key));
    assert_eq!(running.active_target, Some(target.key));
    assert!(!running.extended_by_app);
    std::thread::sleep(Duration::from_millis(400));

    tx.send(EngineCommand::Emergency).expect("send Emergency");
    let stop_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = shared.snapshot.lock().unwrap().clone();
        if snap.phase == EnginePhase::Idle && snap.emergency_triggered {
            break;
        }
        assert!(Instant::now() < stop_deadline, "Emergency timed out");
        std::thread::sleep(Duration::from_millis(30));
    }
    tx.send(EngineCommand::Shutdown).expect("send Shutdown");
    handle.join().expect("engine thread joined cleanly");

    // Now immediately start WGC on the main test thread; without
    // `CoIncrementMTAUsage()`, exiting the `RoInitialize` engine thread tore
    // down COM MTA and caused a 0xC0000005 crash in WinRT FactoryCache here.
    let output = OutputSurface::create(&options).expect("create output surface after engine exit");
    let primary = display_topo::primary_monitor_handle();
    assert_ne!(primary, 0);
    let mut capture =
        CaptureSession::start(output.device(), CaptureTarget::Monitor(primary), false)
            .expect("start WGC on main thread after engine exit");
    let frame_deadline = Instant::now() + Duration::from_secs(5);
    let mut got_frame = false;
    while Instant::now() < frame_deadline {
        if let Some(frame) = capture.poll_frame().expect("poll frame after engine exit") {
            let _srv = create_texture_srv(output.device(), frame.texture())
                .expect("create SRV after engine exit");
            got_frame = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        got_frame,
        "expected at least one WGC frame after engine exit"
    );
    println!("MTA lifecycle regression OK: A1 engine exit followed by main-thread WGC succeeded");
}

#[test]
#[ignore = "requires an interactive Windows desktop with VDD advertising 2592x1080@60 (from calibration k=1.5 on 3200x2000); verifies Mode B ultrawide capture and cleanup"]
fn vdd_b_ultrawide_engine_end_to_end() {
    use std::sync::mpsc;

    use displaystretch::engine::spawn_engine;
    use displaystretch::model::{
        ActiveMode, AppSettings, EngineCommand, EnginePhase, OutputMode, SharedControl,
    };
    use displaystretch::platform::vdd_bridge;

    runtime::init_process_dpi_awareness();
    let probe = vdd_bridge::probe();
    assert!(probe.ready(), "VDD must be ready: {:?}", probe);
    let displays_before = display_topo::enumerate_displays();
    let target = displays_before
        .iter()
        .find(|d| !d.is_vdd && !d.is_primary)
        .or_else(|| displays_before.iter().find(|d| !d.is_vdd))
        .expect("a physical output target display is required")
        .clone();

    // Configure an ultrawide calibration (reference_aspect = 2/3 -> k = 1.5).
    // On a 3200x2000 target, R_led = 2.4 -> Mode B auto computes 2592x1080 (8-px aligned).
    let calibration = Calibration {
        reference_aspect: 2.0 / 3.0,
        ..Default::default()
    };
    let (expected_w, expected_h) = displaystretch::calibration::auto_mode_b_resolution(
        &calibration,
        target.width,
        target.height,
    )
    .expect("compute auto Mode B resolution");
    assert_eq!(expected_w % 8, 0);
    assert_eq!(expected_h % 8, 0);

    let mut settings = AppSettings {
        target: Some(target.key.clone()),
        mode: OutputMode::VirtualWide,
        calibration,
        ..Default::default()
    };
    settings.virtual_display.b_auto = true;
    settings.virtual_display.refresh_hz = 60;
    settings.virtual_display.disable_on_exit = true;

    let shared = SharedControl::default();
    *shared.settings.lock().unwrap() = settings;
    let (tx, rx) = mpsc::channel();
    let handle = spawn_engine(shared.clone(), rx).expect("spawn real engine thread");

    tx.send(EngineCommand::Start(OutputMode::VirtualWide))
        .expect("send Start(VirtualWide)");

    let deadline = Instant::now() + Duration::from_secs(25);
    let running_snapshot = loop {
        let snap = shared.snapshot.lock().unwrap().clone();
        if snap.phase == EnginePhase::Running {
            break snap;
        }
        if snap.phase == EnginePhase::Error {
            let _ = tx.send(EngineCommand::Shutdown);
            let _ = handle.join();
            panic!(
                "Mode B start failed: {} — {}",
                snap.status_headline, snap.status_detail
            );
        }
        if Instant::now() >= deadline {
            let _ = tx.send(EngineCommand::Shutdown);
            let _ = handle.join();
            panic!(
                "Mode B start timed out in phase {:?}: {} — {}",
                snap.phase, snap.status_headline, snap.status_detail
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    assert_eq!(
        running_snapshot.active_mode,
        Some(ActiveMode::Output(OutputMode::VirtualWide))
    );
    assert!(running_snapshot.virtual_display.active);
    assert!(running_snapshot.single_gpu);
    assert!(running_snapshot.zero_copy);
    assert!(running_snapshot.gpu_affinity_note.is_none());
    assert_eq!(
        running_snapshot.capture_size,
        Some([expected_w, expected_h])
    );

    std::thread::sleep(Duration::from_millis(1500));
    let mid = shared.snapshot.lock().unwrap().clone();
    assert_eq!(mid.phase, EnginePhase::Running);
    println!(
        "VDD Mode B live OK: virtual={}x{} -> target={} ({}x{}), color={}, single_gpu={}, zero_copy={}, fps={:.1}, submit_ms={:.3}",
        expected_w,
        expected_h,
        target.key.gdi_device,
        target.width,
        target.height,
        mid.color_space,
        mid.single_gpu,
        mid.zero_copy,
        mid.perf.fps,
        mid.perf.frame_ms
    );

    tx.send(EngineCommand::Emergency).expect("send Emergency");
    let stop_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = shared.snapshot.lock().unwrap().clone();
        if snap.phase == EnginePhase::Idle && snap.emergency_triggered {
            break;
        }
        assert!(Instant::now() < stop_deadline, "Mode B Emergency timed out");
        std::thread::sleep(Duration::from_millis(30));
    }
    tx.send(EngineCommand::Shutdown).expect("send Shutdown");
    handle.join().expect("engine thread joined cleanly");

    std::thread::sleep(Duration::from_millis(500));
    let remaining = display_topo::enumerate_displays()
        .into_iter()
        .filter(|d| d.is_vdd)
        .count();
    println!("VDD Mode B cleanup OK: vdd_remaining={remaining}");
    assert_eq!(remaining, 0);
}
