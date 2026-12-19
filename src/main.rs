//! DisplayStretch application entry point.
//!
//! Normal mode runs the tray/UI on the process main thread, the capture/render
//! engine on its own thread, and the global-hotkey watchdog on a third thread.
//! Auxiliary subcommands (`--diagnose`, `--smoke-calibration`, `--vdd-helper`)
//! are provided for field diagnostics and reproducible validation.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::json;

use displaystretch::calibration::Calibration;
use displaystretch::engine;
use displaystretch::hotkey;
use displaystretch::logging;
use displaystretch::model::{APP_NAME, EngineCommand, SharedControl, unix_millis};
use displaystretch::platform::capture_wgc;
use displaystretch::platform::display_topo;
use displaystretch::platform::render_d3d11::{OutputCreateOptions, OutputSurface};
use displaystretch::platform::runtime;
use displaystretch::platform::vdd_bridge;
use displaystretch::profile_store::{self, StorePaths};
use displaystretch::ui::{UiContext, run_ui};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let code = real_main();
    if code != 0 {
        std::process::exit(code);
    }
}

fn real_main() -> i32 {
    let full_args: Vec<String> = std::env::args().collect();
    // The VDD helper is the same executable, elevated only on demand. It must
    // run before any UI, engine thread, logger or persistent settings access.
    if let Some(code) = vdd_bridge::run_helper_from_args(&full_args) {
        return code;
    }
    let args: Vec<String> = full_args.iter().skip(1).cloned().collect();

    match parse_cli(&args) {
        Ok(CliAction::Help) => {
            println!("{USAGE}");
            0
        }
        Ok(CliAction::Version) => {
            println!("{APP_NAME} {VERSION}");
            0
        }
        Ok(CliAction::Diagnose { output }) => run_diagnose(output.as_deref()),
        Ok(CliAction::SmokeCalibration {
            duration_ms,
            display_index,
        }) => run_calibration_smoke(duration_ms, display_index),
        Ok(CliAction::Run(options)) => match run_application(options) {
            Ok(exit) => exit.exit_code,
            Err(error) => {
                let message = format!("{error:#}");
                log::error!("fatal startup error: {message}");
                eprintln!("{APP_NAME}: {message}");
                runtime::show_error_box(
                    "DisplayStretch 启动失败",
                    &format!("{message}\n\n详细日志位于 %LOCALAPPDATA%\\DisplayStretch\\logs。"),
                );
                1
            }
        },
        Err(message) => {
            eprintln!("{APP_NAME}: {message}\n\n{USAGE}");
            2
        }
    }
}

const USAGE: &str = "\
DisplayStretch — LED 大屏几何预变形工具（Windows 10 2004+ / Windows 11 x64）

用法:
  displaystretch.exe [--minimized] [--data-dir <目录>]
  displaystretch.exe --diagnose [--out <JSON 文件>]
  displaystretch.exe --smoke-calibration [毫秒] [显示器索引]
  displaystretch.exe --help | --version

选项:
  --minimized          启动时只驻留托盘，不打开控制面板
  --data-dir <目录>    覆盖默认数据目录（默认 %LOCALAPPDATA%\\DisplayStretch）
  --diagnose           输出显示器、捕获窗口、VDD 状态和 WGC 支持 JSON
  --out <文件>         --diagnose 同时把 JSON 写入文件（无控制台的 Release 版本推荐）
  --smoke-calibration  在指定显示器上短暂显示真实 HLSL 校准图形并自检，然后关闭
                       （毫秒 100–10000，默认 1500；索引默认 0，即枚举到的第一个显示器）

权限:
  主程序与 UI 始终以普通用户 asInvoker 运行。只有虚拟显示器配置会按需启动
  `displaystretch.exe --vdd-helper ...` 的 UAC 提权子命令。
";

#[derive(Clone, Debug, Default)]
struct RunOptions {
    minimized: bool,
    data_dir: Option<PathBuf>,
}

enum CliAction {
    Help,
    Version,
    Diagnose {
        output: Option<PathBuf>,
    },
    SmokeCalibration {
        duration_ms: u64,
        display_index: usize,
    },
    Run(RunOptions),
}

fn parse_cli(args: &[String]) -> std::result::Result<CliAction, String> {
    if args.is_empty() {
        return Ok(CliAction::Run(RunOptions::default()));
    }
    match args[0].as_str() {
        "--help" | "-h" | "/?" => return Ok(CliAction::Help),
        "--version" | "-V" => return Ok(CliAction::Version),
        "--diagnose" => {
            let mut output = None;
            let mut index = 1;
            while index < args.len() {
                match args[index].as_str() {
                    "--out" => {
                        let path = args
                            .get(index + 1)
                            .ok_or_else(|| "--out 需要一个文件路径".to_string())?;
                        output = Some(PathBuf::from(path));
                        index += 2;
                    }
                    other if other.starts_with("--") => {
                        return Err(format!("--diagnose 不支持参数 {other}"));
                    }
                    path => {
                        output = Some(PathBuf::from(path));
                        index += 1;
                    }
                }
            }
            return Ok(CliAction::Diagnose { output });
        }
        "--smoke-calibration" => {
            let duration_ms = args
                .get(1)
                .map(|value| {
                    value
                        .parse::<u64>()
                        .map_err(|_| "--smoke-calibration 的毫秒值必须是整数".to_string())
                })
                .transpose()?
                .unwrap_or(1500)
                .clamp(100, 10_000);
            let display_index = args
                .get(2)
                .map(|value| {
                    value
                        .parse::<usize>()
                        .map_err(|_| "--smoke-calibration 的显示器索引必须是非负整数".to_string())
                })
                .transpose()?
                .unwrap_or(0);
            return Ok(CliAction::SmokeCalibration {
                duration_ms,
                display_index,
            });
        }
        _ => {}
    }

    let mut options = RunOptions::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--minimized" | "--tray-only" => {
                options.minimized = true;
                index += 1;
            }
            "--data-dir" => {
                let path = args
                    .get(index + 1)
                    .ok_or_else(|| "--data-dir 需要一个目录路径".to_string())?;
                options.data_dir = Some(PathBuf::from(path));
                index += 2;
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(CliAction::Run(options))
}

struct ApplicationExit {
    #[allow(dead_code)]
    exit_code: i32,
}

fn run_application(options: RunOptions) -> Result<ApplicationExit> {
    runtime::init_process_dpi_awareness();

    let mut startup_warnings: Vec<String> = Vec::new();
    let paths = match &options.data_dir {
        Some(dir) => StorePaths::new(dir),
        None => StorePaths::discover(),
    };
    if let Err(error) = paths.ensure_root() {
        startup_warnings.push(format!(
            "数据目录不可写：{error:#}。设置、配置与日志可能无法保存。"
        ));
    }

    let log_result = logging::init_logging(&paths.logs);
    if let Err(error) = &log_result {
        eprintln!("{APP_NAME}: 无法初始化文件日志：{error:#}");
    }

    let loaded_settings = profile_store::load_settings(&paths.settings);
    let loaded_profiles = profile_store::load_profiles(&paths.profiles);
    startup_warnings.extend(loaded_settings.warnings.iter().cloned());
    startup_warnings.extend(loaded_profiles.warnings.iter().cloned());
    for warning in &startup_warnings {
        log::warn!("{warning}");
    }
    log::info!(
        "{APP_NAME} {VERSION} starting; data_root={}; settings_existed={}; profiles_existed={}; warnings={}",
        paths.root.display(),
        loaded_settings.existed,
        loaded_profiles.existed,
        startup_warnings.len()
    );

    let shared = SharedControl::default();
    {
        let mut current = shared
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *current = loaded_settings.value.clone();
    }

    let (command_tx, command_rx) = mpsc::channel::<EngineCommand>();

    let mut hotkeys = hotkey::spawn_hotkeys(
        loaded_settings.value.hotkeys.clone(),
        command_tx.clone(),
        shared.escape_requested.clone(),
        shared.overlay_hwnd.clone(),
    )
    .context("无法启动全局热键看门狗线程")?;

    let engine_handle = match engine::spawn_engine(shared.clone(), command_rx) {
        Ok(handle) => handle,
        Err(error) => {
            hotkeys.shutdown();
            return Err(error);
        }
    };

    let ui_result = run_ui(
        UiContext {
            shared: shared.clone(),
            command_tx: command_tx.clone(),
            store: loaded_profiles.value,
            paths: paths.clone(),
            startup_warnings,
            open_panel_on_start: !options.minimized,
        },
        &hotkeys,
    );

    // UI has removed the tray icon and destroyed its panel. Stop the engine
    // (which hides any output and releases capture/swap chain/VDD state), join
    // it, then unregister the global hotkeys and exit.
    let _ = command_tx.send(EngineCommand::Shutdown);
    if let Err(error) = engine_handle.join() {
        log::error!("capture/render engine thread panicked during shutdown: {error:?}");
    }
    hotkeys.shutdown();
    log::info!("{APP_NAME} exiting");

    match ui_result {
        Ok(exit) => Ok(ApplicationExit {
            exit_code: exit.exit_code,
        }),
        Err(error) => Err(error.context("控制面板/托盘线程异常退出")),
    }
}

fn run_diagnose(output: Option<&Path>) -> i32 {
    let displays = display_topo::enumerate_displays();
    let connected = display_topo::connected_displays();
    let automatic = displaystretch::model::AppSettings::default();
    let windows = display_topo::list_capture_windows();
    let mut vdd = vdd_bridge::probe();
    vdd.display_present = displays.iter().any(|d| d.is_vdd);
    let report = json!({
        "application": APP_NAME,
        "version": VERSION,
        "generated_unix_ms": unix_millis(),
        "platform": "windows-x64",
        "display_count": displays.len(),
        "auto_source": automatic.mirror_display(&connected),
        "auto_target": automatic.output_display(&connected),
        "connected_displays": connected,
        "capture_window_count": windows.len(),
        "displays": displays,
        "capture_windows": windows.iter().take(40).collect::<Vec<_>>(),
        "wgc_capture_supported": capture_wgc::capture_supported(),
        "global_hotkeys_default": {
            "emergency": "Ctrl+Alt+Shift+Esc",
            "toggle_output": "Ctrl+Alt+Shift+Space",
            "toggle_mode_ab": "Ctrl+Alt+Shift+M",
            "enter_calibration": "Ctrl+Alt+Shift+C",
        },
        "vdd": {
            "installed": vdd.installed,
            "pipe_reachable": vdd.pipe_reachable,
            "config_present": vdd.config_present,
            "ready": vdd.ready(),
            "standby": vdd.standby,
            "available": vdd.can_start(),
            "can_install": vdd.can_install,
            "config_path": vdd.config_path,
            "pipe_name": vdd.pipe_name,
            "detail": vdd.detail,
            "display_present": vdd.display_present,
            "probe_error": vdd.probe_error,
        }
    });
    let text = match serde_json::to_string_pretty(&report) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("无法序列化诊断报告：{error}");
            return 1;
        }
    };
    println!("{text}");
    if let Some(path) = output {
        if let Err(error) = fs::write(path, &text) {
            eprintln!("无法写入诊断报告 {}：{error}", path.display());
            return 1;
        }
        eprintln!("诊断报告已写入 {}", path.display());
    }
    0
}

/// Reproducible real-GPU runtime check used during development and acceptance:
/// create the actual WS_POPUP topmost output window + flip-discard swap chain on
/// the selected display and draw the real procedural calibration shader for a
/// short bounded time. This does not capture or persist any desktop pixels.
fn run_calibration_smoke(duration_ms: u64, display_index: usize) -> i32 {
    let result: Result<()> = (|| {
        runtime::init_process_dpi_awareness();
        let displays = display_topo::enumerate_displays();
        if displays.is_empty() {
            return Err(anyhow!("没有枚举到活动显示器"));
        }
        let display = displays.get(display_index).cloned().ok_or_else(|| {
            anyhow!(
                "显示器索引 {display_index} 超出范围（共 {} 个）",
                displays.len()
            )
        })?;
        println!(
            "smoke target: index={} name={} gdi={} {}x{} at ({}, {}) hdr_supported={} hdr_enabled={} sdr_white={:.1}",
            display_index,
            display.friendly_name,
            display.key.gdi_device,
            display.width,
            display.height,
            display.x,
            display.y,
            display.hdr_supported,
            display.hdr_enabled,
            display.sdr_white_nits
        );
        let options = OutputCreateOptions {
            x: display.x,
            y: display.y,
            width: display.width,
            height: display.height,
            adapter_luid: display.key.adapter_luid,
            hdr_requested: display.hdr_enabled,
            hdr_supported: display.hdr_supported,
            hdr_enabled: display.hdr_enabled,
            sdr_white_nits: display.sdr_white_nits,
        };
        let mut output = OutputSurface::create(&options)?;
        let calibration = Calibration {
            left: 0.04,
            right: 0.04,
            top: 0.04,
            bottom: 0.04,
            reference_aspect: 1.0,
            ..Default::default()
        };
        let started = Instant::now();
        let mut frames = 0_u32;
        let duration = Duration::from_millis(duration_ms);
        while started.elapsed() < duration {
            let frame_started = Instant::now();
            output.render_calibration(&calibration, None)?;
            frames += 1;
            if frame_started.elapsed() < Duration::from_millis(8) {
                std::thread::sleep(Duration::from_millis(4));
            }
        }
        let submit_ms = output.last_submit_ms();
        let hdr = output.hdr_active();
        let hdr_fallback = output.hdr_fallback_reason().map(str::to_owned);
        let color = output.color_space_label().to_string();
        drop(output);
        let elapsed = started.elapsed().as_secs_f32();
        println!(
            "smoke calibration OK: frames={frames} elapsed={elapsed:.2}s fps={:.1} last_submit_ms={submit_ms:.3} color=\"{color}\" hdr_active={hdr} fallback={hdr_fallback:?}",
            frames as f32 / elapsed.max(0.001)
        );
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("smoke calibration FAILED: {error:#}");
            1
        }
    }
}
