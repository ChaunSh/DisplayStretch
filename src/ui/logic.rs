//! Pure UI decisions: start/switch validation, mapping text and the keyboard
//! micro-adjust step. Everything here is deterministic and unit-tested so the
//! Win32/egui layer stays a thin presentation shell.

use crate::calibration::{
    Calibration, MAX_MARGIN, MAX_REFERENCE_ASPECT, MIN_REFERENCE_ASPECT,
    validate_mode_a3_resolution,
};
use crate::model::{
    ActiveMode, AppSettings, CaptureWindowInfo, DisplayInfo, EnginePhase, EngineSnapshot,
    OutputMode, SourceChoice,
};

pub(crate) const FALLBACK_OUTPUT: (u32, u32) = (1920, 1080);

/// Calibration parameters reachable through the keyboard micro-adjust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalParam {
    Left,
    Right,
    Top,
    Bottom,
    ReferenceAspect,
}

impl CalParam {
    pub(crate) const ALL: [CalParam; 5] = [
        CalParam::Left,
        CalParam::Right,
        CalParam::Top,
        CalParam::Bottom,
        CalParam::ReferenceAspect,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            CalParam::Left => "左边距",
            CalParam::Right => "右边距",
            CalParam::Top => "上边距",
            CalParam::Bottom => "下边距",
            CalParam::ReferenceAspect => "参考框宽高比",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0)
    }

    pub(crate) fn step(self, fine: bool) -> f32 {
        match self {
            CalParam::ReferenceAspect => {
                if fine {
                    0.004
                } else {
                    0.02
                }
            }
            _ => {
                if fine {
                    0.001
                } else {
                    0.005
                }
            }
        }
    }

    pub(crate) fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub(crate) fn previous(self) -> Self {
        let len = Self::ALL.len();
        Self::ALL[(self.index() + len - 1) % len]
    }
}

/// Apply one Left/Right keyboard step to `calibration`. `direction` is -1 for
/// Left and +1 for Right. Values are clamped and then sanitized (which also
/// enforces the opposing-margin sum limit).
pub(crate) fn nudge_calibration(
    calibration: &mut Calibration,
    param: CalParam,
    direction: i32,
    fine: bool,
) {
    let delta = if direction < 0 { -1.0 } else { 1.0 } * param.step(fine);
    match param {
        CalParam::Left => {
            calibration.left = (calibration.left + delta).clamp(0.0, MAX_MARGIN);
        }
        CalParam::Right => {
            calibration.right = (calibration.right + delta).clamp(0.0, MAX_MARGIN);
        }
        CalParam::Top => {
            calibration.top = (calibration.top + delta).clamp(0.0, MAX_MARGIN);
        }
        CalParam::Bottom => {
            calibration.bottom = (calibration.bottom + delta).clamp(0.0, MAX_MARGIN);
        }
        CalParam::ReferenceAspect => {
            calibration.reference_aspect = (calibration.reference_aspect + delta)
                .clamp(MIN_REFERENCE_ASPECT, MAX_REFERENCE_ASPECT);
        }
    }
    calibration.sanitize();
}

pub(crate) fn selected_display<'a>(
    settings: &AppSettings,
    snapshot: &'a EngineSnapshot,
) -> Option<&'a DisplayInfo> {
    if let Some(key) = snapshot
        .active_target
        .as_ref()
        .filter(|_| snapshot.active_mode.is_some())
    {
        return snapshot.displays.iter().find(|d| d.key.same_connector(key));
    }
    settings.output_display(&snapshot.displays)
}

pub(crate) fn source_display<'a>(
    settings: &AppSettings,
    snapshot: &'a EngineSnapshot,
) -> Option<&'a DisplayInfo> {
    if let Some(ActiveMode::Output(mode)) = snapshot.active_mode {
        if mode == settings.mode {
            if let Some(key) = snapshot.active_source.as_ref() {
                return snapshot.displays.iter().find(|d| &d.key == key);
            }
        }
    }
    match settings.mode {
        OutputMode::MirrorPrimary => settings.mirror_display(&snapshot.displays),
        OutputMode::Window => None,
        _ => snapshot
            .displays
            .iter()
            .find(|d| d.is_vdd && d.has_desktop()),
    }
}

pub(crate) fn selected_window<'a>(
    settings: &AppSettings,
    snapshot: &'a EngineSnapshot,
) -> Option<&'a CaptureWindowInfo> {
    match &settings.source {
        SourceChoice::Window { hwnd, .. } => {
            snapshot.windows.iter().find(|window| window.hwnd == *hwnd)
        }
        SourceChoice::PrimaryMonitor => None,
    }
}

/// Resolution used for W_eff/H_eff, k, R_led and the default quad. Falls back
/// to 1920×1080 while no (reachable) target is selected. The boolean is true
/// when the fallback was used.
pub(crate) fn output_size(settings: &AppSettings, snapshot: &EngineSnapshot) -> (u32, u32, bool) {
    match selected_display(settings, snapshot) {
        Some(display) if display.width > 0 && display.height > 0 => {
            (display.width, display.height, false)
        }
        _ => (FALLBACK_OUTPUT.0, FALLBACK_OUTPUT.1, true),
    }
}

/// True when the VDD may be used for A3/B: probe succeeded, no probe error.
pub(crate) fn vdd_usable(snapshot: &EngineSnapshot) -> bool {
    !snapshot.vdd_busy && snapshot.vdd.can_start()
}

/// A specific, actionable reason why A3/B cannot be used right now.
pub(crate) fn vdd_block_reason(snapshot: &EngineSnapshot) -> Option<String> {
    if vdd_usable(snapshot) {
        return None;
    }
    if snapshot.vdd_busy {
        return Some("VDD 正在处理驱动操作，请稍候。".into());
    }
    let vdd = &snapshot.vdd;
    let reason = vdd
        .probe_error
        .as_deref()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or(&vdd.detail);
    Some(format!(
        "{}。{reason} 请在“驱动与高级设置”中检查 VDD。",
        vdd.short_label()
    ))
}

/// Why no output can be started because of the target selection.
pub(crate) fn target_error(settings: &AppSettings, snapshot: &EngineSnapshot) -> Option<String> {
    if selected_display(settings, snapshot).is_some() {
        None
    } else if settings.target.is_some() {
        Some("已选的输出目标已断开，请重新选择输出目标。".into())
    } else {
        Some("尚未选择输出目标，请连接外接屏或在右侧选择目标。".into())
    }
}

pub(crate) fn confirmation_reason(
    settings: &AppSettings,
    snapshot: &EngineSnapshot,
) -> Option<String> {
    selected_display(settings, snapshot)
        .filter(|display| display.needs_confirmation())
        .map(DisplayInfo::confirmation_reason)
}

fn clean_window_title(window: &CaptureWindowInfo) -> String {
    let trimmed = window.title.trim();
    if trimmed.is_empty() {
        "（无标题窗口）".into()
    } else {
        trimmed.chars().take(60).collect()
    }
}

/// Why `mode` cannot be used with the current settings/snapshot. Independent
/// of whether a target is selected.
pub(crate) fn mode_problem(
    mode: OutputMode,
    settings: &AppSettings,
    snapshot: &EngineSnapshot,
) -> Option<String> {
    match mode {
        OutputMode::MirrorPrimary => match settings.mirror_display(&snapshot.displays) {
            None => Some("未找到信号源，请重新选择屏幕。".into()),
            Some(d)
                if selected_display(settings, snapshot)
                    .is_some_and(|t| d.key.same_connector(&t.key)) =>
            {
                Some("信号源和输出目标不能是同一块屏幕。".into())
            }
            _ => None,
        },
        OutputMode::Window => match &settings.source {
            SourceChoice::PrimaryMonitor => {
                Some("A2 需要先选择一个捕获窗口，请展开左侧“信号源”下拉框。".into())
            }
            SourceChoice::Window { hwnd, title } => {
                if let Some(window) = snapshot.windows.iter().find(|window| window.hwnd == *hwnd) {
                    if window.title.trim() != title.trim() {
                        Some("窗口标题已更改，请在左侧“信号源”下拉框中重新选择。".into())
                    } else if window.minimized {
                        Some(format!(
                            "所选捕获窗口“{}”已最小化。请先还原该窗口，再开始输出。",
                            clean_window_title(window)
                        ))
                    } else {
                        None
                    }
                } else {
                    let recorded = title.trim();
                    let label = if recorded.is_empty() {
                        "（无标题窗口）".to_string()
                    } else {
                        format!("“{}”", recorded.chars().take(60).collect::<String>())
                    };
                    Some(format!(
                        "所选捕获窗口{label}已关闭或不在当前窗口列表中。请点击“刷新窗口列表”后重新选择。"
                    ))
                }
            }
        },
        OutputMode::VirtualStandard | OutputMode::VirtualWide => {
            if let Some(reason) = vdd_block_reason(snapshot) {
                return Some(reason);
            }
            if selected_display(settings, snapshot).is_some_and(|d| d.is_vdd) {
                return Some("A3 / B 使用 MttVDD 作为信号源，请选择其他输出目标。".into());
            }
            let (output_w, output_h, _) = output_size(settings, snapshot);
            match mode {
                OutputMode::VirtualStandard => {
                    if let Err(error) = validate_mode_a3_resolution(
                        settings.virtual_display.a3_width,
                        settings.virtual_display.a3_height,
                    ) {
                        return Some(format!(
                            "模式 A3 的虚拟屏分辨率无效：{error}。请在“驱动与高级设置 → 虚拟显示器”中选择一个 16:9 预设。"
                        ));
                    }
                }
                OutputMode::VirtualWide => {
                    if let Err(error) = settings.virtual_display.resolution_for(
                        OutputMode::VirtualWide,
                        &settings.calibration,
                        output_w,
                        output_h,
                        settings.calibration.rotation,
                    ) {
                        return Some(format!(
                            "模式 B 的虚拟屏分辨率无效：{error}。请调整校准参数，或在“驱动与高级设置 → 虚拟显示器”中关闭“自动计算”并填写有效的手动分辨率。"
                        ));
                    }
                }
                _ => {}
            }
            None
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StartCheck {
    pub(crate) errors: Vec<String>,
    /// Present when the selected target needs the second confirmation.
    pub(crate) confirm_reason: Option<String>,
    pub(crate) target: Option<DisplayInfo>,
    /// Guidance shown even when starting is otherwise possible (zero external
    /// physical displays, or an empty display list).
    pub(crate) guidance: Option<String>,
}

/// Validate the resolved routing, including a uniquely identified external target.
pub(crate) fn check_start(
    settings: &AppSettings,
    snapshot: &EngineSnapshot,
    mode: OutputMode,
) -> StartCheck {
    let target = selected_display(settings, snapshot).cloned();
    let mut errors = Vec::new();
    if snapshot.vdd_busy && !mode.needs_vdd() {
        errors.push("驱动操作进行中，请稍后再启动输出。".into());
    }
    if let Some(error) = target_error(settings, snapshot) {
        errors.push(error);
    }
    if let Some(error) = mode_problem(mode, settings, snapshot) {
        errors.push(error);
    }
    let has_external_physical = snapshot
        .displays
        .iter()
        .any(DisplayInfo::is_external_physical);
    let guidance = if snapshot.displays.is_empty() {
        Some("尚未获取到显示器列表，请点击“刷新设备”。".to_string())
    } else if !has_external_physical {
        Some("未检测到外接物理显示器。连接后可刷新设备，开始输出时会自动检查扩展模式。".to_string())
    } else {
        None
    };
    StartCheck {
        errors,
        confirm_reason: target
            .as_ref()
            .filter(|display| display.needs_confirmation())
            .map(DisplayInfo::confirmation_reason),
        target,
        guidance,
    }
}

/// Validation for entering calibration: the target must exist; a risky target
/// returns the confirmation reason.
pub(crate) fn check_calibration(
    settings: &AppSettings,
    snapshot: &EngineSnapshot,
) -> Result<Option<String>, String> {
    if snapshot.vdd_busy {
        return Err("驱动操作进行中，请稍后进入校准。".into());
    }
    if let Some(error) = target_error(settings, snapshot) {
        return Err(error);
    }
    Ok(confirmation_reason(settings, snapshot))
}

/// Validation for switching mode while output is running. The target must
/// still exist and the new mode's source/VDD requirements must hold.
pub(crate) fn check_switch(
    mode: OutputMode,
    settings: &AppSettings,
    snapshot: &EngineSnapshot,
) -> Result<(), String> {
    if let Some(error) = target_error(settings, snapshot) {
        return Err(error);
    }
    if let Some(error) = mode_problem(mode, settings, snapshot) {
        return Err(error);
    }
    Ok(())
}

pub(crate) fn calibration_active(snapshot: &EngineSnapshot) -> bool {
    matches!(snapshot.active_mode, Some(ActiveMode::Calibration))
        || snapshot.phase == EnginePhase::Calibrating
}

/// Aspect ratio (width / height) of the captured source for the current mode.
pub(crate) fn source_aspect(settings: &AppSettings, snapshot: &EngineSnapshot) -> f32 {
    const SIXTEEN_NINE: f32 = 16.0 / 9.0;
    let ratio = |w: u32, h: u32| -> Option<f32> { (w > 0 && h > 0).then(|| w as f32 / h as f32) };
    if snapshot.active_mode == Some(ActiveMode::Output(settings.mode)) {
        if let Some([w, h]) = snapshot.capture_size {
            if let Some(actual) = ratio(w, h) {
                return actual;
            }
        }
    }
    match settings.mode {
        OutputMode::MirrorPrimary => source_display(settings, snapshot)
            .and_then(|display| ratio(display.width, display.height))
            .unwrap_or(SIXTEEN_NINE),
        OutputMode::Window => selected_window(settings, snapshot)
            .and_then(|window| ratio(window.width, window.height))
            .unwrap_or(SIXTEEN_NINE),
        OutputMode::VirtualStandard => ratio(
            settings.virtual_display.a3_width,
            settings.virtual_display.a3_height,
        )
        .unwrap_or(SIXTEEN_NINE),
        OutputMode::VirtualWide => SIXTEEN_NINE,
    }
}

pub(crate) fn fill_canvas(settings: &AppSettings) -> bool {
    settings.mode == OutputMode::VirtualWide
}

/// Human-readable capture source for the current mode and settings.
pub(crate) fn source_text(settings: &AppSettings, snapshot: &EngineSnapshot) -> String {
    match settings.mode {
        OutputMode::MirrorPrimary => source_display(settings, snapshot)
            .map(|d| {
                if d.friendly_name == d.key.gdi_device || d.friendly_name.is_empty() {
                    d.device_kind.label().to_string()
                } else {
                    format!("{} · {}", d.device_kind.label(), d.short_name())
                }
            })
            .unwrap_or_else(|| "未找到信号源".into()),
        OutputMode::Window => match &settings.source {
            SourceChoice::PrimaryMonitor => "未选择捕获窗口".into(),
            SourceChoice::Window { hwnd, title } => {
                let title = title.trim();
                let shown = if title.is_empty() {
                    "（无标题窗口）".to_string()
                } else {
                    title.chars().take(48).collect::<String>()
                };
                let suffix = snapshot
                    .windows
                    .iter()
                    .find(|window| window.hwnd == *hwnd)
                    .map(|window| {
                        if window.minimized {
                            " · 已最小化"
                        } else {
                            ""
                        }
                    })
                    .unwrap_or(" · 不在窗口列表");
                format!("窗口“{shown}”{suffix}")
            }
        },
        OutputMode::VirtualStandard => format!(
            "16:9 虚拟屏 {}×{}",
            settings.virtual_display.a3_width, settings.virtual_display.a3_height
        ),
        OutputMode::VirtualWide => {
            let (ow, oh, _) = output_size(settings, snapshot);
            match settings.virtual_display.resolution_for(
                OutputMode::VirtualWide,
                &settings.calibration,
                ow,
                oh,
                settings.calibration.rotation,
            ) {
                Ok((w, h)) => format!(
                    "宽幅虚拟屏 {w}×{h}（{}）",
                    if settings.virtual_display.b_auto {
                        "自动"
                    } else {
                        "手动"
                    }
                ),
                Err(_) => "宽幅虚拟屏（分辨率无效）".into(),
            }
        }
    }
}

/// "捕获源 → 目标屏" shown in the top status strip.
pub(crate) fn mapping_text(settings: &AppSettings, snapshot: &EngineSnapshot) -> String {
    let target = match (&settings.target, selected_display(settings, snapshot)) {
        (_, Some(display)) => display.short_name().chars().take(40).collect(),
        (Some(_), None) => "目标屏已断开".to_string(),
        (None, _) => "未选择目标屏".to_string(),
    };
    format!("{} → {}", source_text(settings, snapshot), target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ActiveMode, DeviceKind, EnginePhase, EngineSnapshot, LogLevel, MonitorKey, OutputMode,
        PerfStats, Profile, SourceChoice, VddStatus, VirtualDisplayRuntime,
    };

    fn key(gdi: &str, target_id: u32) -> MonitorKey {
        MonitorKey {
            gdi_device: gdi.into(),
            adapter_luid: 0x0000_0001_0000_0002,
            target_id,
        }
    }

    fn display(gdi: &str, target_id: u32, kind: DeviceKind, primary: bool) -> DisplayInfo {
        DisplayInfo {
            key: key(gdi, target_id),
            friendly_name: format!("Display {gdi}"),
            adapter_name: "Test GPU".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            refresh_hz: 60.0,
            rotation_deg: 0,
            is_primary: primary,
            device_kind: kind,
            is_vdd: kind == DeviceKind::Virtual,
            output_technology: "DisplayPort".into(),
            hdr_supported: false,
            hdr_enabled: false,
            bits_per_color: 8,
            sdr_white_nits: 200.0,
        }
    }

    fn ready_snapshot() -> EngineSnapshot {
        EngineSnapshot {
            displays: vec![
                display("\\\\.\\DISPLAY1", 1, DeviceKind::Internal, true),
                display("\\\\.\\DISPLAY2", 2, DeviceKind::External, false),
            ],
            vdd: VddStatus {
                installed: true,
                standby: false,
                can_install: true,
                pipe_reachable: true,
                config_present: true,
                config_path: "C:\\VirtualDisplayDriver\\config.txt".into(),
                pipe_name: "\\\\.\\pipe\\VirtualDisplayDriver".into(),
                detail: "ok".into(),
                display_present: false,
                probe_error: None,
            },
            phase: EnginePhase::Idle,
            active_mode: None,
            ..Default::default()
        }
    }

    #[test]
    fn unique_external_is_automatic_but_multiple_targets_need_a_choice() {
        let settings = AppSettings::default();
        let mut snapshot = ready_snapshot();
        snapshot.displays[0].is_primary = false;
        snapshot.displays[1].is_primary = true;
        snapshot.displays[0].height = 1200;
        assert_eq!(
            source_display(&settings, &snapshot),
            Some(&snapshot.displays[0])
        );
        assert_eq!(source_aspect(&settings, &snapshot), 1.6);
        assert_eq!(
            selected_display(&settings, &snapshot),
            Some(&snapshot.displays[1])
        );
        let check = check_start(&settings, &snapshot, settings.mode);
        assert!(check.errors.is_empty());
        assert!(check.confirm_reason.unwrap().contains("主屏"));
        snapshot
            .displays
            .push(display("other", 3, DeviceKind::External, false));
        assert!(target_error(&settings, &snapshot).is_some());
    }

    #[test]
    fn auto_detects_inactive_laptop_and_rebinds_manual_selection_after_extend() {
        let mut settings = AppSettings::default();
        let mut snapshot = ready_snapshot();
        snapshot.displays[1].is_primary = true;
        snapshot.displays[0].width = 0;
        snapshot.displays[0].is_primary = false;
        assert!(!source_display(&settings, &snapshot).unwrap().has_desktop());
        settings.mirror_source = Some(snapshot.displays[1].key.clone());
        settings.target = Some(snapshot.displays[0].key.clone());
        snapshot.displays[0].key.gdi_device = "new-name".into();
        snapshot.displays[0].width = 1600;
        assert_eq!(
            selected_display(&settings, &snapshot),
            Some(&snapshot.displays[0])
        );
        assert_eq!(
            source_display(&settings, &snapshot),
            Some(&snapshot.displays[1])
        );
        snapshot.displays.pop();
        assert!(mode_problem(settings.mode, &settings, &snapshot).is_some());
    }

    #[test]
    fn desktop_prefers_physical_primary_and_excludes_it_from_auto_target() {
        let settings = AppSettings::default();
        let mut snapshot = ready_snapshot();
        snapshot.displays[0].device_kind = DeviceKind::External;
        assert_eq!(
            source_display(&settings, &snapshot),
            Some(&snapshot.displays[0])
        );
        assert_eq!(
            selected_display(&settings, &snapshot),
            Some(&snapshot.displays[1])
        );
        snapshot.displays.pop();
        assert!(target_error(&settings, &snapshot).is_some());
    }

    #[test]
    fn external_physical_target_starts_without_confirmation() {
        let mut settings = AppSettings::default();
        let snapshot = ready_snapshot();
        settings.target = Some(snapshot.displays[1].key.clone());
        let check = check_start(&settings, &snapshot, OutputMode::MirrorPrimary);
        assert!(check.errors.is_empty(), "{:?}", check.errors);
        assert!(check.confirm_reason.is_none());
        assert!(check.guidance.is_none());
        assert_eq!(output_size(&settings, &snapshot), (1920, 1080, false));
    }

    #[test]
    fn primary_or_virtual_target_requires_confirmation() {
        let snapshot = ready_snapshot();
        let mut settings = AppSettings::default();
        settings.target = Some(snapshot.displays[0].key.clone());
        let check = check_start(&settings, &snapshot, OutputMode::MirrorPrimary);
        assert!(check.errors.iter().any(|e| e.contains("同一块屏幕")));
        assert!(check.confirm_reason.as_deref().unwrap().contains("主屏"));

        let mut virtual_snapshot = ready_snapshot();
        virtual_snapshot.displays[1].device_kind = DeviceKind::Virtual;
        virtual_snapshot.displays[1].is_vdd = true;
        settings.target = Some(virtual_snapshot.displays[1].key.clone());
        let check = check_start(&settings, &virtual_snapshot, OutputMode::MirrorPrimary);
        assert!(
            check.errors.is_empty(),
            "user may still confirm another target"
        );
        assert!(check.confirm_reason.is_some());
        assert!(
            check
                .guidance
                .as_deref()
                .unwrap()
                .contains("未检测到外接物理显示器")
        );
    }

    #[test]
    fn missing_target_is_blocked_even_when_previously_selected() {
        let mut settings = AppSettings::default();
        settings.target = Some(key("\\\\.\\DISPLAY9", 9));
        let snapshot = ready_snapshot();
        let check = check_start(&settings, &snapshot, OutputMode::MirrorPrimary);
        assert!(check.confirm_reason.is_none());
        assert!(
            check
                .errors
                .iter()
                .any(|e| e.contains("已选的输出目标已断开"))
        );
    }

    #[test]
    fn window_mode_needs_a_window_and_rejects_minimized_or_closed_window() {
        let mut settings = AppSettings::default();
        settings.mode = OutputMode::Window;
        settings.target = Some(key("\\\\.\\DISPLAY2", 2));
        let mut snapshot = ready_snapshot();
        let check = check_start(&settings, &snapshot, OutputMode::Window);
        assert!(
            check
                .errors
                .iter()
                .any(|e| e.contains("需要先选择一个捕获窗口"))
        );

        snapshot.windows.push(CaptureWindowInfo {
            hwnd: 0x1234,
            title: "Slides".into(),
            width: 1280,
            height: 720,
            minimized: false,
        });
        settings.source = SourceChoice::Window {
            hwnd: 0x1234,
            title: "Slides".into(),
        };
        let check = check_start(&settings, &snapshot, OutputMode::Window);
        assert!(check.errors.is_empty(), "{:?}", check.errors);

        snapshot.windows[0].title = "Other".into();
        let changed = check_start(&settings, &snapshot, OutputMode::Window);
        assert!(changed.errors.iter().any(|e| e.contains("标题已更改")));
        snapshot.windows[0].title = "Slides".into();
        snapshot.windows[0].minimized = true;
        let check = check_start(&settings, &snapshot, OutputMode::Window);
        assert!(check.errors.iter().any(|e| e.contains("已最小化")));
        assert_eq!(source_aspect(&settings, &snapshot), 1280.0 / 720.0);

        snapshot.windows.clear();
        let check = check_start(&settings, &snapshot, OutputMode::Window);
        assert!(
            check
                .errors
                .iter()
                .any(|e| e.contains("已关闭或不在当前窗口列表"))
        );
    }

    #[test]
    fn parked_vdd_can_wake_without_a_pipe_but_requires_a_valid_installation() {
        let mut snapshot = ready_snapshot();
        snapshot.vdd.pipe_reachable = false;
        assert!(!vdd_usable(&snapshot));
        snapshot.vdd.standby = true;
        assert!(!snapshot.vdd.ready());
        assert!(vdd_usable(&snapshot));
        snapshot.vdd_busy = true;
        assert!(!vdd_usable(&snapshot));
        snapshot.vdd_busy = false;
        snapshot.vdd.probe_error = Some("missing binary".into());
        assert!(!vdd_usable(&snapshot));
        snapshot.vdd.probe_error = None;
        snapshot.vdd.config_present = false;
        assert!(!vdd_usable(&snapshot));
        snapshot.vdd.config_present = true;
        snapshot.vdd.installed = false;
        assert!(!vdd_usable(&snapshot));
    }

    #[test]
    fn vdd_modes_blocked_specifically_while_a1_a2_remain_usable() {
        let mut settings = AppSettings::default();
        let mut snapshot = ready_snapshot();
        settings.target = Some(key("\\\\.\\DISPLAY2", 2));
        snapshot.vdd = VddStatus {
            detail: "pipe not found".into(),
            ..Default::default()
        };
        assert!(!vdd_usable(&snapshot));
        for mode in [OutputMode::VirtualStandard, OutputMode::VirtualWide] {
            let problem = mode_problem(mode, &settings, &snapshot).unwrap();
            assert!(problem.contains("VDD"), "{problem}");
            assert!(
                check_start(&settings, &snapshot, mode)
                    .errors
                    .iter()
                    .any(|e| e.contains("VDD"))
            );
        }
        assert!(mode_problem(OutputMode::MirrorPrimary, &settings, &snapshot).is_none());

        // Probe error blocks even if the readiness booleans look fine.
        snapshot.vdd = ready_snapshot().vdd;
        snapshot.vdd.probe_error = Some("access denied".into());
        assert!(!vdd_usable(&snapshot));
        assert!(
            mode_problem(OutputMode::VirtualWide, &settings, &snapshot)
                .unwrap()
                .contains("access denied")
        );
        snapshot.vdd.probe_error = None;
        assert!(mode_problem(OutputMode::VirtualWide, &settings, &snapshot).is_none());
    }

    #[test]
    fn calibration_checks_only_the_target_and_confirmation() {
        let mut settings = AppSettings::default();
        let snapshot = ready_snapshot();
        assert_eq!(check_calibration(&settings, &snapshot), Ok(None));
        settings.target = Some(snapshot.displays[1].key.clone());
        assert_eq!(check_calibration(&settings, &snapshot), Ok(None));
        settings.target = Some(snapshot.displays[0].key.clone());
        assert!(check_calibration(&settings, &snapshot).unwrap().is_some());
    }

    #[test]
    fn switch_validation_reapplies_mode_requirements() {
        let mut settings = AppSettings::default();
        let mut snapshot = ready_snapshot();
        settings.target = Some(key("\\\\.\\DISPLAY2", 2));
        assert!(check_switch(OutputMode::Window, &settings, &snapshot).is_err());
        assert!(check_switch(OutputMode::MirrorPrimary, &settings, &snapshot).is_ok());
        snapshot.vdd.installed = false;
        snapshot.vdd.pipe_reachable = false;
        assert!(check_switch(OutputMode::VirtualWide, &settings, &snapshot).is_err());
        settings.target = None;
        snapshot.displays.pop();
        assert!(check_switch(OutputMode::MirrorPrimary, &settings, &snapshot).is_err());
    }

    #[test]
    fn keyboard_nudge_steps_and_clamps() {
        let mut cal = Calibration::default();
        nudge_calibration(&mut cal, CalParam::Left, 1, false);
        assert!((cal.left - 0.005).abs() < 1e-6);
        nudge_calibration(&mut cal, CalParam::Left, -1, true);
        assert!((cal.left - 0.004).abs() < 1e-6);
        nudge_calibration(&mut cal, CalParam::Left, -1, false);
        assert_eq!(cal.left, 0.0, "never below zero");

        nudge_calibration(&mut cal, CalParam::ReferenceAspect, 1, false);
        assert!((cal.reference_aspect - 1.02).abs() < 1e-6);
        nudge_calibration(&mut cal, CalParam::ReferenceAspect, -1, true);
        assert!((cal.reference_aspect - 1.016).abs() < 1e-6);
        for _ in 0..300 {
            nudge_calibration(&mut cal, CalParam::ReferenceAspect, 1, false);
        }
        assert_eq!(cal.reference_aspect, MAX_REFERENCE_ASPECT);
        for _ in 0..1000 {
            nudge_calibration(&mut cal, CalParam::Bottom, 1, false);
            nudge_calibration(&mut cal, CalParam::Top, 1, false);
        }
        assert!(cal.top + cal.bottom <= 0.90001);
        assert!(cal.top <= MAX_MARGIN + 1e-6 && cal.bottom <= MAX_MARGIN + 1e-6);
    }

    #[test]
    fn nudge_cycle_wraps_both_ways() {
        assert_eq!(CalParam::Left.next(), CalParam::Right);
        assert_eq!(CalParam::Left.previous(), CalParam::ReferenceAspect);
        assert_eq!(CalParam::ReferenceAspect.next(), CalParam::Left);
    }

    #[test]
    fn internal_display_uses_one_readable_name_and_a_specific_warning() {
        let mut screen = display(r"\\.\DISPLAY2", 2, DeviceKind::Internal, false);
        screen.friendly_name = screen.key.gdi_device.clone();
        assert_eq!(screen.short_name(), "DISPLAY2");
        assert_eq!(screen.display_title().matches("DISPLAY2").count(), 1);
        assert!(screen.confirmation_reason().contains("内置屏"));
        assert!(!screen.confirmation_reason().contains("虚拟"));
    }

    #[test]
    fn window_preview_tracks_live_capture_size() {
        let mut settings = AppSettings::default();
        settings.mode = OutputMode::Window;
        let mut snapshot = ready_snapshot();
        snapshot.active_mode = Some(ActiveMode::Output(OutputMode::Window));
        snapshot.capture_size = Some([720, 1280]);
        assert_eq!(source_aspect(&settings, &snapshot), 9.0 / 16.0);
        snapshot.capture_size = None;
        assert_eq!(source_aspect(&settings, &snapshot), 16.0 / 9.0);
    }

    #[test]
    fn mapping_text_reads_like_source_to_target() {
        let mut settings = AppSettings::default();
        let snapshot = ready_snapshot();
        settings.target = Some(key("\\\\.\\DISPLAY2", 2));
        settings.calibration.reference_aspect = 0.5;
        let text = mapping_text(&settings, &snapshot);
        assert!(text.contains("内置屏 · Display "), "{text}");
        assert!(text.contains("Display \\\\.\\DISPLAY2"), "{text}");
        settings.mode = OutputMode::VirtualWide;
        // 32:9 physical -> 3840x1080 virtual canvas
        let text = mapping_text(&settings, &snapshot);
        assert!(text.contains("3840×1080"), "{text}");
    }

    #[test]
    fn calibration_active_tracks_phase_or_active_mode() {
        let mut snapshot = EngineSnapshot::default();
        assert!(!calibration_active(&snapshot));
        snapshot.phase = EnginePhase::Calibrating;
        assert!(calibration_active(&snapshot));
        snapshot.phase = EnginePhase::Running;
        snapshot.active_mode = Some(ActiveMode::Calibration);
        assert!(calibration_active(&snapshot));
        snapshot.active_mode = Some(ActiveMode::Output(OutputMode::MirrorPrimary));
        assert!(!calibration_active(&snapshot));
    }

    #[test]
    fn profiles_do_not_capture_target_or_window_identity() {
        let mut settings = AppSettings::default();
        settings.target = Some(key("\\\\.\\DISPLAY2", 2));
        settings.source = SourceChoice::Window {
            hwnd: 42,
            title: "Deck".into(),
        };
        let profile = Profile::from_settings("stage", &settings);
        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains("DISPLAY2"));
        assert!(!json.contains("Deck"));
        let _ = (
            LogLevel::Info,
            PerfStats::default(),
            VirtualDisplayRuntime::default(),
        );
    }
}
