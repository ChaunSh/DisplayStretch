//! egui control-panel contents. Pure presentation: all decisions live in
//! `logic.rs`, all engine mutations go through `UiState` methods.

use egui::{Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke, Ui};

use super::logic::{self, CalParam};
use super::theme::{self, Palette};
use super::{ConfirmAction, ToastKind, UiState, log_level_label, preview};
use crate::calibration::{
    A3_PRESETS, MAX_MARGIN, MAX_REFERENCE_ASPECT, MIN_REFERENCE_ASPECT, mode_b_rounding_residual,
    validate_quad,
};
use crate::model::{
    APP_NAME, DisplayInfo, EnginePhase, LogLevel, OutputMode, SamplingFilter, SourceChoice,
    ThemePreference,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Page {
    #[default]
    Output,
    Geometry,
    Profiles,
    Settings,
    Logs,
}

impl Page {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Output, "输出控制"),
        (Self::Geometry, "几何校准"),
        (Self::Profiles, "场地配置"),
        (Self::Settings, "驱动与高级设置"),
        (Self::Logs, "事件日志"),
    ];
}

pub(crate) fn show(ui: &mut Ui, state: &mut UiState) {
    let snapshot = state.snapshot();
    let settings = state.settings();
    let pal = Palette::for_dark(ui.visuals().dark_mode);
    ui.painter().rect_filled(ui.max_rect(), 0.0, pal.window_bg);
    handle_calibration_keys(ui.ctx(), state, &snapshot);
    let calibrating = logic::calibration_active(&snapshot);
    if calibrating && !state.ui.was_calibrating {
        state.ui.page = Page::Geometry;
    }
    state.ui.was_calibrating = calibrating;

    egui::Panel::bottom("status")
        .resizable(false)
        .exact_size(42.)
        .frame(
            egui::Frame::new()
                .fill(pal.card)
                .inner_margin(Margin::symmetric(20, 6)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let keys = state.hotkey_status();
                if keys.emergency_ok {
                    if let Some(key) = keys.registered.first() {
                        muted(ui, &pal, key);
                    }
                } else {
                    ui.colored_label(pal.danger, "紧急停止热键未注册");
                }
                if keys.emergency_ok && !keys.failures.is_empty() {
                    ui.label(RichText::new("快捷键冲突").color(pal.warning).size(12.5))
                        .on_hover_text(keys.failures.join("\n"));
                }
                ui.separator();
                if snapshot.phase.is_active() {
                    let perf = &snapshot.perf;
                    let path = if calibrating {
                        "校准图"
                    } else if snapshot.single_gpu && snapshot.zero_copy {
                        "单卡零拷贝"
                    } else {
                        "跨显卡"
                    };
                    muted(
                        ui,
                        &pal,
                        format!(
                            "{:.1} FPS   ·   {:.2} ms   ·   {}   ·   {path}",
                            perf.fps,
                            perf.frame_ms,
                            if snapshot.hdr_active {
                                "HDR scRGB"
                            } else {
                                "SDR"
                            }
                        ),
                    );
                } else {
                    muted(ui, &pal, "关闭面板后可从系统托盘重新打开");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(egui::Button::new("退出应用").frame(false)).clicked() {
                        state.request_exit();
                    }
                    muted(ui, &pal, format!("v{}", env!("CARGO_PKG_VERSION")));
                });
            });
        });

    egui::Frame::new()
        .fill(pal.card)
        .inner_margin(Margin {
            left: 22,
            right: 22,
            top: 16,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                brand(ui);
                ui.label(RichText::new(APP_NAME).size(22.).strong().color(pal.text));
                ui.add_space(6.);
                let (label, color) = phase_style(snapshot.phase, &pal);
                pill(ui, label, color, &pal);
                let available = (ui.available_width() - 236.).max(40.);
                let mapping = logic::mapping_text(&settings, &snapshot);
                ui.add_sized(
                    [available, 36.],
                    egui::Label::new(RichText::new(&mapping).size(13.).color(pal.text_secondary))
                        .truncate()
                        .halign(Align::Min),
                )
                .on_hover_text(mapping);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let active = snapshot.phase.is_active();
                    let action = if calibrating {
                        "完成校准"
                    } else if active {
                        "停止输出"
                    } else {
                        "开始输出"
                    };
                    let button =
                        egui::Button::new(RichText::new(action).strong().color(pal.on_accent))
                            .fill(if active && !calibrating {
                                pal.danger
                            } else {
                                pal.accent
                            })
                            .stroke(Stroke::NONE)
                            .min_size(egui::vec2(116., 38.));
                    if ui
                        .add_enabled(snapshot.phase != EnginePhase::Stopping, button)
                        .clicked()
                    {
                        if active {
                            state.send_command(crate::model::EngineCommand::Stop);
                        } else {
                            state.request_start(settings.mode);
                        }
                    }
                    if !calibrating
                        && ui
                            .add(egui::Button::new("进入校准").min_size(egui::vec2(100., 38.)))
                            .clicked()
                    {
                        state.request_calibration();
                    }
                });
            });
            ui.add_space(6.);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.;
                for (page, label) in Page::ALL {
                    let active = state.ui.page == page;
                    let color = if active {
                        pal.accent
                    } else {
                        pal.text_secondary
                    };
                    let response = ui.add(
                        egui::Button::new(RichText::new(label).color(color).size(15.))
                            .frame(false)
                            .min_size(egui::vec2(86., 42.)),
                    );
                    if active {
                        let r = response.rect;
                        ui.painter().rect_filled(
                            egui::Rect::from_min_max(
                                r.left_bottom() - egui::vec2(-6., 3.),
                                r.right_bottom() - egui::vec2(6., 0.),
                            ),
                            2.,
                            pal.accent,
                        );
                    }
                    if response.clicked() {
                        state.ui.page = page;
                    }
                }
            });
        });

    if let Some(toast) = &state.ui.toast {
        let (bg, fg) = match toast.kind {
            ToastKind::Info => (pal.accent_soft, pal.accent),
            ToastKind::Success => (pal.success_soft, pal.success),
            ToastKind::Error => (pal.danger_soft, pal.danger),
        };
        egui::Frame::new()
            .fill(bg)
            .corner_radius(6.)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(fg, &toast.text);
            });
    }
    let page = state.ui.page;
    egui::ScrollArea::vertical()
        .id_salt(page)
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(Margin::symmetric(20, 14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    notices(ui, state, &pal, &snapshot);
                    match page {
                        Page::Output | Page::Geometry => {
                            let width = ui.available_width();
                            let controls = |ui: &mut Ui, state: &mut UiState| {
                                if page == Page::Output {
                                    output_control_section(ui, state, &pal, &settings, &snapshot);
                                } else {
                                    calibration_section(ui, state, &pal, &settings, &snapshot);
                                }
                            };
                            if width >= 860. {
                                let side = (width * 0.37).clamp(314., 490.);
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 16.;
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(width - side - 16., 0.),
                                        Layout::top_down(Align::Min),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 8.;
                                            controls(ui, state);
                                        },
                                    );
                                    ui.vertical(|ui| {
                                        ui.set_width(side);
                                        ui.spacing_mut().item_spacing.x = 8.;
                                        preview::panel(ui, state, &pal, &snapshot);
                                    });
                                });
                            } else {
                                controls(ui, state);
                                ui.add_space(6.);
                                preview::panel(ui, state, &pal, &snapshot);
                            }
                        }
                        Page::Profiles => profiles_section(ui, state, &pal, &settings, &snapshot),
                        Page::Settings => advanced_section(ui, state, &pal, &settings, &snapshot),
                        Page::Logs => log_section(ui, &pal, &snapshot),
                    }
                });
        });
    if state.ui.show_perf_overlay && snapshot.phase.is_active() {
        perf_overlay(ui, &pal, &snapshot);
    }
    toast_and_modal(ui, state, &pal);
}

fn brand(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(36., 36.), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 9., Color32::from_rgb(32, 95, 214));
    let c = r.center();
    let line = Stroke::new(2., Color32::WHITE);
    let point = |x, y| c + egui::vec2(x, y);
    p.rect_stroke(
        egui::Rect::from_center_size(point(0., -2.), egui::vec2(24., 16.)),
        3.,
        line,
        egui::StrokeKind::Middle,
    );
    p.line_segment([point(-6., 10.), point(6., 10.)], line);
    for sign in [-1., 1.] {
        for y in [-5., 1.] {
            p.line_segment([point(4. * sign, y), point(7. * sign, -2.)], line);
        }
    }
}

fn notices(
    ui: &mut Ui,
    state: &mut UiState,
    pal: &Palette,
    snapshot: &crate::model::EngineSnapshot,
) {
    if snapshot.phase == EnginePhase::Error {
        card_with_fill(ui, pal, pal.danger_soft, |ui| {
            ui.colored_label(
                pal.danger,
                snapshot
                    .last_error
                    .as_deref()
                    .unwrap_or(&snapshot.status_detail),
            );
            if ui.button("清除错误状态").clicked() {
                state.send_command(crate::model::EngineCommand::Stop);
            }
        });
    }
    if snapshot.phase.is_active() {
        if let Some(note) = &snapshot.gpu_affinity_note {
            ui.colored_label(pal.warning, note);
        }
        if let Some(reason) = &snapshot.color_fallback_reason {
            if snapshot.hdr_requested && !snapshot.hdr_active {
                ui.colored_label(pal.warning, format!("HDR 回退 SDR：{reason}"));
            }
        }
        if !snapshot.status_detail.is_empty() && !logic::calibration_active(snapshot) {
            muted(ui, pal, &snapshot.status_detail);
        }
    }
    if !state.ui.warnings_dismissed && !state.startup_warnings.is_empty() {
        card_with_fill(ui, pal, pal.warning_soft, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("启动警告").strong().color(pal.warning));
                if ui.small_button("忽略").clicked() {
                    state.ui.warnings_dismissed = true;
                }
            });
            for warning in &state.startup_warnings {
                ui.label(RichText::new(warning).color(pal.warning));
            }
        });
        ui.add_space(6.0);
    }
    if !state.ui.font_warning_dismissed {
        if let Some(warning) = state.ui.font_warning.clone() {
            card_with_fill(ui, pal, pal.warning_soft, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(warning).color(pal.warning));
                    if ui.small_button("忽略").clicked() {
                        state.ui.font_warning_dismissed = true;
                    }
                });
            });
            ui.add_space(6.0);
        }
    }
}

fn phase_style(phase: EnginePhase, pal: &Palette) -> (&'static str, Color32) {
    match phase {
        EnginePhase::Idle => ("空闲", pal.neutral_fg),
        EnginePhase::Starting | EnginePhase::Stopping => ("准备中", pal.warning),
        EnginePhase::Running => ("运行中", pal.success),
        EnginePhase::Calibrating => ("校准中", pal.accent),
        EnginePhase::Error => ("需处理", pal.danger),
    }
}

fn pill(ui: &mut Ui, text: &str, color: Color32, pal: &Palette) {
    egui::Frame::new()
        .fill(if color == pal.accent {
            pal.accent_soft
        } else if color == pal.success {
            pal.success_soft
        } else if color == pal.warning {
            pal.warning_soft
        } else if color == pal.danger {
            pal.danger_soft
        } else {
            pal.neutral_soft
        })
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(10, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(color).strong().size(12.5));
        });
}

pub(super) fn card<R>(ui: &mut Ui, pal: &Palette, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(pal.card)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(17))
        .show(ui, add)
        .inner
}

fn card_with_fill<R>(
    ui: &mut Ui,
    pal: &Palette,
    fill: Color32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(11))
        .show(ui, add)
        .inner
}

pub(super) fn muted(ui: &mut Ui, pal: &Palette, text: impl Into<String>) {
    ui.label(RichText::new(text).size(12.5).color(pal.text_muted));
}

pub(super) fn section_title(ui: &mut Ui, pal: &Palette, label: &str) {
    ui.label(RichText::new(label).color(pal.text).size(17.).strong());
}

pub(super) fn choice_button(
    pal: &Palette,
    label: &str,
    selected: bool,
    width: f32,
) -> egui::Button<'static> {
    let text = RichText::new(label).color(if selected { pal.accent } else { pal.text });
    egui::Button::new(text)
        .fill(if selected {
            pal.accent_soft
        } else {
            pal.card_alt
        })
        .stroke(Stroke::new(
            1.,
            if selected { pal.accent } else { pal.border },
        ))
        .min_size(egui::vec2(width, 36.))
}

fn output_control_section(
    ui: &mut Ui,
    state: &mut UiState,
    pal: &Palette,
    settings: &crate::model::AppSettings,
    snapshot: &crate::model::EngineSnapshot,
) {
    let active = snapshot.phase.is_active();
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        section_title(ui, pal, "捕获源");
        ui.add_space(3.);
        let columns = if ui.available_width() >= 500. { 4 } else { 2 };
        let w = ((ui.available_width() + 8.) / columns as f32).floor() - 8.;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().button_padding.x = 6.;
            for (mode, label) in OutputMode::ALL.into_iter().zip([
                "A1  主屏镜像",
                "A2  指定窗口",
                "A3  标准虚拟屏",
                "B  宽幅虚拟屏",
            ]) {
                let problem = logic::mode_problem(mode, settings, snapshot);
                let selected = settings.mode == mode;
                let enabled = !matches!(
                    snapshot.phase,
                    EnginePhase::Starting | EnginePhase::Stopping
                ) && (selected
                    || problem.is_none()
                    || (mode == OutputMode::Window && snapshot.phase != EnginePhase::Running));
                let response = ui.add_enabled(enabled, choice_button(pal, label, selected, w));
                if response.clicked() && !selected {
                    state.handle_mode_click(mode);
                }
                response
                    .on_disabled_hover_text(problem.unwrap_or_default())
                    .on_hover_text(mode.help());
            }
        });
        ui.add_space(3.);
        if let Some(problem) = logic::mode_problem(settings.mode, settings, snapshot) {
            ui.colored_label(pal.warning, problem);
        }
        match settings.mode {
            OutputMode::MirrorPrimary => {
                if let Some(primary) = snapshot.displays.iter().find(|d| d.is_primary) {
                    ui.label(
                        RichText::new(format!(
                            "{}    ·    {}",
                            primary.short_name(),
                            primary.size_text()
                        ))
                        .color(pal.text_secondary),
                    );
                }
                muted(ui, pal, "保持主屏画面比例，未覆盖的区域自动留黑。");
            }
            OutputMode::Window => {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("刷新窗口列表").clicked() {
                        state.send_command(crate::model::EngineCommand::RefreshDisplays);
                    }
                    if active {
                        muted(ui, pal, "停止输出后可重新选择窗口。");
                    }
                });
                let selected_hwnd = settings.source.window().map(|(hwnd, _)| hwnd);
                egui::ScrollArea::vertical()
                    .id_salt("source_windows")
                    .max_height(154.)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for window in &snapshot.windows {
                            let selected = selected_hwnd == Some(window.hwnd);
                            let response = ui.add_enabled(
                                !active,
                                egui::Button::new(window.label())
                                    .truncate()
                                    .selected(selected),
                            );
                            if response.clicked() {
                                state.write_settings(|s| {
                                    s.source = SourceChoice::Window {
                                        hwnd: window.hwnd,
                                        title: window.title.clone(),
                                    }
                                });
                            }
                        }
                    });
                if snapshot.windows.is_empty() {
                    muted(ui, pal, "请打开要捕获的窗口，然后刷新列表。");
                }
                muted(ui, pal, "请保持源窗口可见。受保护的内容可能显示为黑屏。");
            }
            _ => {
                ui.label(logic::source_text(settings, snapshot));
                muted(ui, pal, settings.mode.help());
            }
        }
    });
    ui.add_space(8.);
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            section_title(ui, pal, "目标显示器");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("闪现编号")
                    .on_hover_text("在每台显示器上短暂显示列表编号")
                    .clicked()
                {
                    if let Err(error) = crate::platform::display_topo::flash_monitor_numbers(1800) {
                        state.set_toast(ToastKind::Error, format!("无法显示编号：{error}"));
                    }
                }
                if ui.button("刷新列表").clicked() {
                    state.send_command(crate::model::EngineCommand::RefreshDisplays);
                }
            });
        });
        ui.add_space(3.);
        for (index, display) in snapshot.displays.iter().enumerate() {
            let selected = settings.target.as_ref() == Some(&display.key);
            if display_row(ui, pal, index, display, selected, active) && !selected {
                state.write_settings(|s| s.target = Some(display.key.clone()));
            }
        }
        let check = logic::check_start(settings, snapshot, settings.mode);
        if let Some(guidance) = check.guidance {
            ui.colored_label(pal.warning, guidance);
        }
        if active {
            muted(ui, pal, "停止输出后可更换目标显示器。");
        } else if settings.target.is_none() {
            muted(
                ui,
                pal,
                "单击一行选择输出目标。主屏、内置屏和虚拟屏需再次确认。",
            );
        } else if let Some(error) = logic::target_error(settings, snapshot) {
            ui.colored_label(pal.warning, error);
        } else if let Some(reason) = check.confirm_reason {
            ui.label(RichText::new(reason).size(13.).color(pal.warning));
        }
        if !snapshot.displays.is_empty() {
            egui::CollapsingHeader::new("显示器详细信息").show(ui,|ui| {
                for (i,d) in snapshot.displays.iter().enumerate() {
                    ui.label(format!("#{}   {}  ·  {}  ·  {}  ·  {}",i+1,d.key.gdi_device,d.position_text(),d.output_technology,d.adapter_name));
                    muted(ui,pal,format!("LUID {}  ·  目标 ID {}  ·  {} bpc  ·  SDR 白电平 {:.0} nits  ·  系统旋转 {}°",d.key.luid_text(),d.key.target_id,d.bits_per_color,d.sdr_white_nits,d.rotation_deg));
                }
            });
        }
    });
}

fn display_row(
    ui: &mut Ui,
    pal: &Palette,
    index: usize,
    d: &DisplayInfo,
    selected: bool,
    locked: bool,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 72.),
        if locked {
            egui::Sense::hover()
        } else {
            egui::Sense::click()
        },
    );
    let focus = !locked && (response.hovered() || response.has_focus());
    let stroke = if selected || focus {
        pal.accent
    } else {
        pal.border
    };
    let p = ui.painter();
    p.rect_filled(
        rect,
        8.,
        if selected {
            pal.accent_soft
        } else if focus {
            pal.hover_bg
        } else {
            pal.card
        },
    );
    p.rect_stroke(rect, 8., Stroke::new(1., stroke), egui::StrokeKind::Inside);
    let c = rect.left_center() + egui::vec2(36., -2.);
    let ink = if selected {
        pal.accent
    } else {
        pal.text_secondary
    };
    let line = Stroke::new(1.6, ink);
    p.rect_stroke(
        egui::Rect::from_center_size(c, egui::vec2(36., 24.)),
        4.,
        line,
        egui::StrokeKind::Middle,
    );
    p.line_segment([c + egui::vec2(-9., 16.), c + egui::vec2(9., 16.)], line);
    p.text(
        c,
        egui::Align2::CENTER_CENTER,
        index + 1,
        egui::FontId::proportional(14.),
        ink,
    );
    let title = format!(
        "{}{}",
        d.short_name(),
        if d.is_primary { "    ·    主屏" } else { "" }
    );
    let name_box = rect.shrink2(egui::vec2(69., 4.));
    let text = p.with_clip_rect(name_box.intersect(ui.clip_rect()));
    text.text(
        name_box.left_center() - egui::vec2(0., 12.),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(16.),
        pal.text,
    );
    let color = if d.hdr_enabled {
        "HDR"
    } else if d.hdr_supported {
        "HDR 未开启"
    } else {
        "SDR"
    };
    text.text(
        name_box.left_center() + egui::vec2(0., 12.),
        egui::Align2::LEFT_CENTER,
        format!(
            "{}   ·   {}   ·   {color}",
            d.device_kind.label(),
            d.size_text()
        ),
        egui::FontId::proportional(12.5),
        pal.text_secondary,
    );
    let radio = rect.right_center() - egui::vec2(25., 0.);
    p.circle_stroke(
        radio,
        8.,
        Stroke::new(1.6, if selected { pal.accent } else { pal.text_muted }),
    );
    if selected {
        p.circle_filled(radio, 4.5, pal.accent);
    }
    let response = response.on_hover_text(d.display_title());
    if locked {
        false
    } else {
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }
}

fn calibration_section(
    ui: &mut Ui,
    state: &mut UiState,
    pal: &Palette,
    settings: &crate::model::AppSettings,
    snapshot: &crate::model::EngineSnapshot,
) {
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        let cal = settings.calibration.clone();
        let mut next = cal.clone();
        let mut reset = false;
        ui.horizontal(|ui| {
            section_title(ui, pal, "边距和比例");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("重置全部几何").clicked() {
                    reset = true;
                }
            });
        });
        for (param, value, range) in [
            (CalParam::Left, &mut next.left, 0.0..=MAX_MARGIN),
            (CalParam::Right, &mut next.right, 0.0..=MAX_MARGIN),
            (CalParam::Top, &mut next.top, 0.0..=MAX_MARGIN),
            (CalParam::Bottom, &mut next.bottom, 0.0..=MAX_MARGIN),
            (
                CalParam::ReferenceAspect,
                &mut next.reference_aspect,
                MIN_REFERENCE_ASPECT..=MAX_REFERENCE_ASPECT,
            ),
        ] {
            ui.horizontal(|ui| {
                let active = state.ui.cal_param == param;
                let label = RichText::new(param.label()).color(if active {
                    pal.accent
                } else {
                    pal.text_secondary
                });
                if ui
                    .add_sized([124., 30.], egui::Button::new(label).frame(false))
                    .on_hover_text("选中后可在校准中用方向键微调")
                    .clicked()
                {
                    state.ui.cal_param = param;
                }
                ui.spacing_mut().slider_width = (ui.available_width() - 94.).max(90.);
                let slider = ui.add(
                    egui::Slider::new(value, range.clone())
                        .show_value(false)
                        .fixed_decimals(3),
                );
                let number = ui.add(
                    egui::DragValue::new(value)
                        .fixed_decimals(3)
                        .speed(param.step(true))
                        .range(range),
                );
                if slider.changed() || number.changed() {
                    state.ui.cal_param = param;
                }
            });
        }
        // A concurrent output-window drag owns the quad. Only write the
        // values changed on this panel when adjusting margins.
        if reset {
            state.write_calibration(|c| *c = Default::default());
            state.ui.quad_error = None;
        } else if next != cal {
            state.write_calibration(|c| {
                c.left = next.left;
                c.right = next.right;
                c.top = next.top;
                c.bottom = next.bottom;
                c.reference_aspect = next.reference_aspect;
            });
        }
        muted(
            ui,
            pal,
            "边距按比例填写，0.050 表示 5%。调节参考框宽高比，直到屏上的圆形不再变形。",
        );
        ui.add_space(4.);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("键盘微调").strong());
            pill(ui, state.ui.cal_param.label(), pal.accent, pal);
        });
        muted(
            ui,
            pal,
            "校准时 ↑ ↓ 选择参数，← → 调整数值，按住 Shift 精调。Enter 完成，Esc 退出。",
        );
    });
    ui.add_space(8.);
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        let cal = state.settings().calibration;
        let (ow, oh, _) = logic::output_size(settings, snapshot);
        let mut perspective = cal.perspective_enabled;
        ui.horizontal_wrapped(|ui| {
            section_title(ui, pal, "四点透视");
            if ui.checkbox(&mut perspective, "启用").changed() {
                if perspective {
                    let source_aspect = logic::source_aspect(settings, snapshot);
                    let fill = logic::fill_canvas(settings);
                    let quad = cal.default_quad_for(ow, oh, source_aspect, fill);
                    state.write_calibration(|c| {
                        c.quad = quad;
                        c.perspective_enabled = true;
                    });
                    state.ui.quad_error = None;
                } else {
                    state.write_calibration(|c| c.perspective_enabled = false);
                    state.ui.quad_error = None;
                }
            }
            if ui.button("吸附到当前画面").clicked() {
                let source_aspect = logic::source_aspect(settings, snapshot);
                let fill = logic::fill_canvas(settings);
                let quad = cal.default_quad_for(ow, oh, source_aspect, fill);
                state.write_calibration(|c| {
                    c.quad = quad;
                    c.perspective_enabled = true;
                });
                state.ui.quad_error = None;
            }
        });
        muted(
            ui,
            pal,
            "按左上、右上、右下、左下的顺序设置角点。透视开启后，四个角点决定画面边界。",
        );
        let cal_now = state.settings().calibration;
        if cal_now.perspective_enabled {
            let mut quad = cal_now.quad;
            let mut changed = false;
            ui.label("四角归一化坐标（X, Y）：");
            let names = ["TL 左上", "TR 右上", "BR 右下", "BL 左下"];
            for index in 0..4 {
                ui.horizontal(|ui| {
                    ui.label(names[index]);
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut quad[index][0])
                                .speed(0.001)
                                .range(0.0..=1.0)
                                .prefix("x "),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut quad[index][1])
                                .speed(0.001)
                                .range(0.0..=1.0)
                                .prefix("y "),
                        )
                        .changed();
                });
            }
            if changed {
                state.write_calibration(|c| c.quad = quad);
            }
            match validate_quad(quad) {
                Ok(()) => {
                    state.ui.quad_error = None;
                    muted(ui, pal, "四边形有效。校准模式下可直接在副屏拖动四个手柄。");
                }
                Err(error) => {
                    let text = format!("{error}");
                    if state.ui.quad_error.as_deref() != Some(text.as_str()) {
                        state.set_toast(
                            ToastKind::Error,
                            "四点透视无效：输出已临时回退为无透视映射，请修正角点。",
                        );
                    }
                    state.ui.quad_error = Some(text.clone());
                    ui.label(RichText::new(text).color(pal.danger).size(12.5));
                }
            }
        }
    });
}

fn profiles_section(
    ui: &mut Ui,
    state: &mut UiState,
    pal: &Palette,
    settings: &crate::model::AppSettings,
    _snapshot: &crate::model::EngineSnapshot,
) {
    ui.horizontal(|ui| {
        section_title(ui, pal, "场地配置");
        ui.label(
            RichText::new("保存校准参数和输出偏好，不绑定显示器或窗口")
                .size(12.0)
                .color(pal.text_muted),
        );
    });
    ui.add_space(4.0);
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label("配置名称");
            ui.add(
                egui::TextEdit::singleline(&mut state.ui.profile_name)
                    .desired_width(220.0)
                    .hint_text("例如：大厅 A / 2026 年会"),
            );
            if ui.button("保存 / 覆盖").clicked() {
                state.save_profile_overwrite();
            }
            if ui.button("另存为新配置").clicked() {
                state.save_profile_as_new();
            }
        });
        muted(
            ui,
            pal,
            "同名保存会覆盖现有配置。要保留原配置，请选择“另存为新配置”。",
        );
        ui.add_space(4.0);

        let profiles = state.store.profiles.clone();
        let selected = settings.selected_profile.clone();
        if profiles.is_empty() {
            muted(
                ui,
                pal,
                "还没有场地配置。调整好几何参数后，在上方输入名称并点击“保存 / 覆盖”。",
            );
        } else {
            for profile in &profiles {
                let is_selected = selected
                    .as_deref()
                    .map(|name| name.eq_ignore_ascii_case(&profile.name))
                    .unwrap_or(false);
                let matches = profile.matches_settings(settings);
                let confirming_delete =
                    state.ui.delete_confirm.as_deref() == Some(profile.name.as_str());
                egui::Frame::new()
                    .fill(if is_selected {
                        pal.accent_soft
                    } else {
                        pal.card_alt
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if is_selected { pal.accent } else { pal.border },
                    ))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(7))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&profile.name).strong());
                            ui.label(
                                RichText::new(profile.default_mode.label())
                                    .size(12.0)
                                    .color(pal.text_secondary),
                            );
                            if is_selected && matches {
                                pill(ui, "与当前一致", pal.success, pal);
                            } else if is_selected {
                                pill(ui, "已修改 · 未保存", pal.warning, pal);
                            }
                            if !confirming_delete {
                                if ui.small_button("应用").clicked() {
                                    state.apply_profile(&profile.name);
                                }
                                if ui
                                    .small_button("覆盖")
                                    .on_hover_text("用当前设置覆盖这个配置")
                                    .clicked()
                                {
                                    state.overwrite_profile_from_current(&profile.name);
                                }
                                if ui.small_button("删除").clicked() {
                                    state.ui.delete_confirm = Some(profile.name.clone());
                                }
                            }
                        });
                        if confirming_delete {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "确认删除配置“{}”？此操作不可撤销。",
                                        profile.name
                                    ))
                                    .color(pal.danger),
                                );
                                if ui.button("确认删除").clicked() {
                                    state.delete_profile(&profile.name);
                                }
                                if ui.button("取消").clicked() {
                                    state.ui.delete_confirm = None;
                                }
                            });
                        }
                    });
            }
        }

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);
        ui.label(RichText::new("导入 / 导出（JSON 文件路径）").strong());
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut state.ui.profile_path).desired_width(420.0));
            if ui.button("导入并合并").clicked() {
                state.import_profiles_from_path();
            }
            if ui.button("导出全部").clicked() {
                state.export_profiles_to_path();
            }
        });
        muted(
            ui,
            pal,
            "导入时同名配置不会覆盖现有条目，而是追加“(导入 N)”后缀。可填写本地完整路径；不联网。",
        );
        if let Some(feedback) = &state.ui.profile_feedback {
            let color = if feedback.error {
                pal.danger
            } else {
                pal.success
            };
            ui.label(RichText::new(&feedback.text).color(color).size(12.5));
        }
    });
}

fn advanced_section(
    ui: &mut Ui,
    state: &mut UiState,
    pal: &Palette,
    settings: &crate::model::AppSettings,
    snapshot: &crate::model::EngineSnapshot,
) {
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());

        section_title(ui, pal, "渲染与外观");
        ui.horizontal_wrapped(|ui| {
            ui.label("采样滤镜");
            let mut filter = settings.capture_filter;
            egui::ComboBox::from_id_salt("sampling_filter")
                .selected_text(filter.label())
                .width(250.0)
                .show_ui(ui, |ui| {
                    for candidate in SamplingFilter::ALL {
                        ui.selectable_value(&mut filter, candidate, candidate.label());
                    }
                });
            if filter != settings.capture_filter {
                state.write_settings(|s| s.capture_filter = filter);
            }
            let mut theme_pref = settings.theme;
            ui.label("界面主题");
            egui::ComboBox::from_id_salt("theme_preference")
                .selected_text(theme_pref.label())
                .width(112.0)
                .show_ui(ui, |ui| {
                    for candidate in ThemePreference::ALL {
                        ui.selectable_value(&mut theme_pref, candidate, candidate.label());
                    }
                });
            if theme_pref != settings.theme {
                state.write_settings(|s| s.theme = theme_pref);
            }
        });
        let mut hdr_enabled = settings.hdr_enabled;
        if ui
            .checkbox(
                &mut hdr_enabled,
                "请求 HDR（目标不支持或未开启时自动回退 SDR）",
            )
            .changed()
        {
            state.write_settings(|s| s.hdr_enabled = hdr_enabled);
        }
        let status = if snapshot.phase.is_active() {
            if snapshot.hdr_active {
                format!("当前输出：{}", snapshot.color_space)
            } else if snapshot.hdr_requested {
                format!(
                    "当前输出：SDR（回退原因：{}）",
                    snapshot
                        .color_fallback_reason
                        .as_deref()
                        .unwrap_or("目标未启用 HDR")
                )
            } else {
                format!("当前输出：{}（未请求 HDR）", snapshot.color_space)
            }
        } else {
            match logic::selected_display(settings, snapshot) {
                Some(display) if display.hdr_supported && display.hdr_enabled => {
                    "已选目标支持并开启了 Windows HDR；开始输出时会尝试 scRGB FP16。".to_string()
                }
                Some(display) if display.hdr_supported => {
                    "已选目标支持 HDR，但 Windows HDR 未开启；输出将回退 SDR。".to_string()
                }
                _ => "未选目标或目标不支持 HDR；输出将回退 SDR。".to_string(),
            }
        };
        muted(ui, pal, status);
        muted(ui, pal, "采样滤镜实时生效。更改 HDR 后请重新开始输出。");
        ui.checkbox(
            &mut state.ui.show_perf_overlay,
            "输出时显示可拖动的性能浮层",
        );
    });
    ui.add_space(8.);
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        section_title(ui, pal, "虚拟显示器  ·  A3 / B");
        let mut prefs = settings.virtual_display.clone();
        let saved_size = (prefs.b_width, prefs.b_height);
        if state.ui.b_baseline != saved_size {
            (state.ui.b_width_draft, state.ui.b_height_draft) = saved_size;
            state.ui.b_baseline = saved_size;
        }
        let mut changed = false;
        let mut auto = prefs.b_auto;
        ui.horizontal_wrapped(|ui| {
            ui.label("A3 标准 16:9 预设");
            let current_label = prefs.a3_label();
            egui::ComboBox::from_id_salt("a3_preset")
                .selected_text(current_label)
                .width(170.0)
                .show_ui(ui, |ui| {
                    for (w, h, label) in A3_PRESETS {
                        if ui
                            .selectable_label(prefs.a3_width == *w && prefs.a3_height == *h, *label)
                            .clicked()
                        {
                            prefs.a3_width = *w;
                            prefs.a3_height = *h;
                            changed = true;
                        }
                    }
                });
            if ui.checkbox(&mut auto, "B 自动计算分辨率").changed() {
                prefs.b_auto = auto;
                if !auto {
                    state.ui.b_width_draft = prefs.b_width;
                    state.ui.b_height_draft = prefs.b_height;
                    state.ui.b_baseline = (prefs.b_width, prefs.b_height);
                }
                changed = true;
            }
        });
        if !prefs.b_auto {
            ui.horizontal_wrapped(|ui| {
                ui.label("B 手动分辨率");
                let dw = ui.add(
                    egui::DragValue::new(&mut state.ui.b_width_draft)
                        .speed(8.0)
                        .range(640..=7680),
                );
                ui.label("×");
                let dh = ui.add(
                    egui::DragValue::new(&mut state.ui.b_height_draft)
                        .speed(8.0)
                        .range(360..=4320),
                );
                match crate::calibration::validate_custom_virtual_resolution(
                    state.ui.b_width_draft,
                    state.ui.b_height_draft,
                ) {
                    Ok(()) if dw.changed() || dh.changed() => {
                        prefs.b_width = state.ui.b_width_draft;
                        prefs.b_height = state.ui.b_height_draft;
                        changed = true;
                    }
                    Err(error) => {
                        ui.label(
                            RichText::new(format!(
                                "{error}。仍使用 {} × {}。",
                                prefs.b_width, prefs.b_height
                            ))
                            .color(pal.danger)
                            .size(12.5),
                        );
                    }
                    _ => {}
                }
                muted(
                    ui,
                    pal,
                    "手动宽高须为 8 的倍数（宽 640–7680、高 360–4320）。",
                );
            });
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("刷新率");
            if ui
                .add(
                    egui::DragValue::new(&mut prefs.refresh_hz)
                        .speed(1)
                        .range(30..=240)
                        .suffix(" Hz"),
                )
                .changed()
            {
                changed = true;
            }
            if ui
                .checkbox(
                    &mut prefs.disable_on_exit,
                    "停止/退出时禁用虚拟屏（避免幽灵副屏）",
                )
                .changed()
            {
                changed = true;
            }
        });
        if changed {
            state.write_settings(|s| s.virtual_display = prefs.clone());
        }
        let current_prefs = state.settings().virtual_display;
        let (ow, oh, _) = logic::output_size(settings, snapshot);
        let cal_now = state.settings().calibration;
        let preview_mode = if settings.mode.needs_vdd() {
            settings.mode
        } else {
            OutputMode::VirtualWide
        };
        match current_prefs.resolution_for(preview_mode, &cal_now, ow, oh, cal_now.rotation) {
            Ok((w, h)) => {
                muted(
                    ui,
                    pal,
                    format!(
                        "{} 预览：{w}×{h} @ {} Hz{}（以实际开始输出时校验为准）",
                        preview_mode.code(),
                        current_prefs.refresh_hz,
                        if preview_mode == OutputMode::VirtualWide {
                            format!(
                                "，8 像素取整残差系数 {:.5}",
                                mode_b_rounding_residual(&cal_now, ow, oh, w, h)
                            )
                        } else {
                            String::new()
                        }
                    ),
                );
            }
            Err(error) => {
                ui.label(
                    RichText::new(format!("虚拟屏分辨率无效：{error}"))
                        .color(pal.warning)
                        .size(12.5),
                );
            }
        }
        muted(
            ui,
            pal,
            "VDD 按 DXGI 适配器描述绑定 GPU；若虚拟屏实际 LUID 与目标不同，会显示跨显卡警告。",
        );

        ui.add_space(4.0);
        let vdd = &snapshot.vdd;
        ui.horizontal_wrapped(|ui| {
            let ready = vdd.ready();
            pill(
                ui,
                vdd.short_label(),
                if ready { pal.success } else { pal.warning },
                pal,
            );
            if ui.button("重新探测 VDD").clicked() {
                state.send_command(crate::model::EngineCommand::ProbeVdd);
            }
            if ui.button("打开 VDD 配置目录").clicked() {
                match theme::open_vdd_config_directory() {
                    Ok(()) => state.set_toast(ToastKind::Info, "已请求打开 VDD 配置目录。"),
                    Err(error) => {
                        state.set_toast(ToastKind::Error, format!("无法打开 VDD 配置目录：{error}"))
                    }
                }
            }
        });
        muted(
            ui,
            pal,
            format!(
                "配置：{} · 管道：{} · 显示存在：{}",
                vdd.config_path,
                vdd.pipe_name,
                if vdd.display_present { "是" } else { "否" }
            ),
        );
        if !vdd.detail.trim().is_empty() {
            muted(ui, pal, &vdd.detail);
        }
        if let Some(error) = &vdd.probe_error {
            ui.label(RichText::new(error).color(pal.warning).size(12.5));
        }
        muted(
            ui,
            pal,
            "仅 A3 / B 模式需要虚拟显示器驱动。更改驱动配置时可能需要管理员授权。",
        );
    });
    ui.add_space(8.);
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        section_title(ui, pal, "全局快捷键");
        let mut hotkeys = state.ui.hotkey_draft.clone();
        ui.columns(2, |cols| {
            hotkey_field(&mut cols[0], "紧急停止（逃生热键）", &mut hotkeys.emergency);
            hotkey_field(&mut cols[1], "启停输出", &mut hotkeys.toggle_output);
            hotkey_field(&mut cols[0], "切换模式 A/B", &mut hotkeys.toggle_mode_ab);
            hotkey_field(&mut cols[1], "进入校准", &mut hotkeys.enter_calibration);
        });
        if hotkeys != state.ui.hotkey_draft {
            state.ui.hotkey_draft = hotkeys;
            state.ui.hotkey_errors.clear();
        }
        let hotkey_status = state.hotkey_status();
        let pending = state.ui.pending_hotkeys.is_some();
        ui.horizontal_wrapped(|ui| {
            let dirty = state.ui.hotkey_draft != state.ui.hotkey_baseline;
            if ui
                .add_enabled(
                    !pending && (dirty || !hotkey_status.failures.is_empty()),
                    egui::Button::new(if !dirty && !hotkey_status.failures.is_empty() {
                        "重新注册"
                    } else {
                        "应用快捷键"
                    }),
                )
                .clicked()
            {
                state.apply_hotkey_draft();
            }
            if ui
                .add_enabled(!pending, egui::Button::new("恢复默认快捷键"))
                .clicked()
            {
                state.restore_default_hotkeys();
            }
            if pending {
                ui.label("正在注册…");
            } else if dirty {
                ui.label(
                    RichText::new("有未应用的修改")
                        .color(pal.warning)
                        .size(12.5),
                );
            }
        });
        muted(
            ui,
            pal,
            "格式：Ctrl+Alt+Shift+Esc（至少一个修饰键 + 一个按键；支持 A–Z、0–9、F1–F24、方向键、Space、Esc 等）。",
        );
        for error in &state.ui.hotkey_errors {
            ui.label(RichText::new(error).color(pal.danger).size(12.5));
        }
        if hotkey_status.registered.is_empty() {
            ui.label(
                RichText::new("当前没有已注册的全局快捷键。")
                    .color(pal.warning)
                    .size(12.5),
            );
        } else {
            for label in &hotkey_status.registered {
                ui.label(
                    RichText::new(format!("已注册 · {label}"))
                        .color(pal.success)
                        .size(12.5),
                );
            }
        }
        if !hotkey_status.emergency_ok {
            ui.label(
                RichText::new("警告：紧急停止热键尚未成功注册！请检查是否被其他程序占用，并重新应用一个不同的组合。")
                    .strong()
                    .color(pal.danger)
                    .size(12.5),
            );
        }
        for failure in &hotkey_status.failures {
            ui.label(
                RichText::new(format!("注册失败：{failure}"))
                    .color(pal.warning)
                    .size(12.5),
            );
        }
    });
}

fn hotkey_field(ui: &mut Ui, label: &str, value: &mut String) {
    ui.label(RichText::new(label).size(12.5));
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY));
    ui.add_space(3.0);
}

fn log_section(ui: &mut Ui, pal: &Palette, snapshot: &crate::model::EngineSnapshot) {
    ui.horizontal(|ui| {
        section_title(ui, pal, "事件日志");
        ui.label(
            RichText::new("只记录状态与错误，不记录任何捕获画面")
                .size(12.0)
                .color(pal.text_muted),
        );
    });
    ui.add_space(4.0);
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        if snapshot.logs.is_empty() {
            muted(ui, pal, "暂无事件。");
            return;
        }
        let logs: Vec<_> = snapshot.logs.iter().rev().take(80).rev().collect();
        egui::ScrollArea::vertical()
            .id_salt("event_log")
            .max_height((ui.ctx().content_rect().height() - 294.).max(180.))
            .auto_shrink([false, true])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for entry in logs {
                    let color = match entry.level {
                        LogLevel::Info => pal.text_secondary,
                        LogLevel::Warn => pal.warning,
                        LogLevel::Error => pal.danger,
                    };
                    ui.label(
                        RichText::new(format!(
                            "{} [{}] {}",
                            entry.clock_text(),
                            log_level_label(entry.level),
                            entry.message
                        ))
                        .monospace()
                        .size(12.0)
                        .color(color),
                    );
                }
            });
    });
}

fn toast_and_modal(ui: &mut Ui, state: &mut UiState, pal: &Palette) {
    // Expire toasts.
    if let Some(toast) = &state.ui.toast {
        if std::time::Instant::now() >= toast.expires_at {
            state.ui.toast = None;
        }
    }
    let pending = state.ui.confirm.clone();
    let mut cancel = false;
    let mut confirm: Option<ConfirmAction> = None;
    if let Some(confirm_data) = &pending {
        let response = egui::Modal::new(egui::Id::new(("confirm_action", &confirm_data.heading)))
            .frame(egui::Frame::window(ui.style()).inner_margin(Margin::same(20)))
            .show(ui.ctx(), |ui| {
                ui.set_width(440.);
                ui.label(RichText::new(&confirm_data.heading).size(17.0).strong());
                ui.add_space(4.0);
                ui.label(&confirm_data.body);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(&confirm_data.confirm_label)
                                    .strong()
                                    .color(pal.on_accent),
                            )
                            .fill(pal.accent),
                        )
                        .clicked()
                    {
                        confirm = Some(confirm_data.action);
                    }
                });
            });
        if response.should_close() {
            cancel = true;
        }
    }
    if cancel {
        state.ui.confirm = None;
    } else if let Some(action) = confirm {
        state.ui.confirm = None;
        state.execute_confirm(action);
    }
}

fn perf_overlay(ui: &mut Ui, pal: &Palette, snapshot: &crate::model::EngineSnapshot) {
    let perf = &snapshot.perf;
    egui::Window::new("性能浮层")
        .default_pos(ui.ctx().content_rect().right_bottom() - egui::vec2(310., 255.))
        .resizable(false)
        .collapsible(false)
        .title_bar(true)
        .default_width(260.0)
        .show(ui.ctx(), |ui| {
            ui.label(
                RichText::new(format!("FPS  {:.1}", perf.fps))
                    .strong()
                    .color(pal.text),
            );
            if snapshot.phase == EnginePhase::Running {
                ui.label(format!("捕获  {:.1} FPS", perf.capture_fps));
            }
            ui.label(
                RichText::new(format!("单帧提交  {:.2} ms", perf.frame_ms))
                    .color(pal.text_secondary),
            );
            ui.label(
                RichText::new(if snapshot.color_space.is_empty() {
                    "色彩：—"
                } else {
                    &snapshot.color_space
                })
                .color(pal.text_secondary),
            );
            ui.label(
                RichText::new(if snapshot.phase == EnginePhase::Calibrating {
                    "校准图形（无捕获）"
                } else if snapshot.phase.is_active() {
                    if snapshot.single_gpu && snapshot.zero_copy {
                        "单卡零拷贝路径"
                    } else {
                        "跨显卡 / 非零拷贝"
                    }
                } else {
                    "当前未输出"
                })
                .color(if snapshot.phase.is_active() && snapshot.zero_copy {
                    pal.success
                } else {
                    pal.text_secondary
                }),
            );
        });
}

fn handle_calibration_keys(
    ctx: &egui::Context,
    state: &mut UiState,
    snapshot: &crate::model::EngineSnapshot,
) {
    if !logic::calibration_active(snapshot) || state.ui.confirm.is_some() {
        return;
    }
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    let (up, down, left, right, enter, escape, shift) = ctx.input(|input| {
        (
            input.key_pressed(egui::Key::ArrowUp),
            input.key_pressed(egui::Key::ArrowDown),
            input.key_pressed(egui::Key::ArrowLeft),
            input.key_pressed(egui::Key::ArrowRight),
            input.key_pressed(egui::Key::Enter),
            input.key_pressed(egui::Key::Escape),
            input.modifiers.shift,
        )
    });
    if up {
        state.ui.cal_param = state.ui.cal_param.previous();
    }
    if down {
        state.ui.cal_param = state.ui.cal_param.next();
    }
    if left || right {
        let param = state.ui.cal_param;
        let direction = if right { 1 } else { -1 };
        state.write_calibration(|cal| logic::nudge_calibration(cal, param, direction, shift));
    }
    if enter || escape {
        state.send_command(crate::model::EngineCommand::Stop);
    }
}
