//! Geometry-only preview. This panel never reads the WGC texture.
use super::{
    UiState, logic,
    theme::Palette,
    view::{card, choice_button, muted, section_title},
};
use crate::calibration::{
    Calibration, Rotation, mode_b_rounding_residual, solve_homography, validate_quad,
};
use crate::model::{EngineSnapshot, OutputMode};
use egui::{Align, Align2, Color32, FontId, Layout, Rect, RichText, Shape, Stroke, Ui, vec2};

pub(super) fn panel(ui: &mut Ui, state: &mut UiState, pal: &Palette, snapshot: &EngineSnapshot) {
    let settings = state.settings();
    let (w, h, fallback) = logic::output_size(&settings, snapshot);
    let mut cal = settings.calibration.clone();
    let fill = logic::fill_canvas(&settings);
    let source = logic::source_aspect(&settings, snapshot);
    card(ui, pal, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            section_title(ui, pal, "输出示意");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                muted(
                    ui,
                    pal,
                    format!("{}{w} × {h}", if fallback { "示例  " } else { "" }),
                );
            });
        });
        ui.add_space(3.);
        diagram(
            ui,
            &cal,
            w,
            h,
            source,
            fill,
            logic::calibration_active(snapshot),
        );
        ui.add_space(5.);
        ui.label(RichText::new("顺时针旋转").strong());
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding.x = 5.;
            let width = ((ui.available_width() - 24.) / 4.).floor();
            for rotation in Rotation::ALL {
                if ui
                    .add(choice_button(
                        pal,
                        &rotation.to_string(),
                        cal.rotation == rotation,
                        width,
                    ))
                    .clicked()
                {
                    cal.rotation = rotation;
                    state.write_calibration(|c| c.rotation = rotation);
                }
            }
        });
        ui.add_space(6.);
        ui.separator();
        ui.add_space(3.);
        let [ew, eh] = cal.effective_pixels(w, h);
        for (name, value) in [
            ("有效区域", format!("{ew:.1} × {eh:.1} px")),
            ("横向拉伸系数 k", format!("{:.4}", cal.lateral_stretch())),
            ("LED 宽高比", format!("{:.4} : 1", cal.led_aspect(w, h))),
            (
                "画面映射",
                if cal.perspective_enabled && validate_quad(cal.quad).is_ok() {
                    "四点透视"
                } else if fill {
                    "满铺有效区"
                } else {
                    "等比适配"
                }
                .to_owned(),
            ),
        ] {
            ui.horizontal(|ui| {
                ui.label(RichText::new(name).size(13.).color(pal.text_secondary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(value).size(14.).strong());
                });
            });
        }
        if settings.mode.needs_vdd() {
            if let Ok((vw, vh)) =
                settings
                    .virtual_display
                    .resolution_for(settings.mode, &cal, w, h, cal.rotation)
            {
                muted(
                    ui,
                    pal,
                    format!(
                        "虚拟屏  {vw} × {vh} @ {} Hz",
                        settings.virtual_display.refresh_hz
                    ),
                );
                if settings.mode == OutputMode::VirtualWide {
                    muted(
                        ui,
                        pal,
                        format!(
                            "满铺残余比例系数  {:.5}",
                            mode_b_rounding_residual(&cal, w, h, vw, vh)
                        ),
                    );
                }
            }
        }
    });
}

fn diagram(
    ui: &mut Ui,
    cal: &Calibration,
    w: u32,
    h: u32,
    source: f32,
    fill: bool,
    calibrating: bool,
) {
    let width = ui.available_width();
    let (outer, _) = ui.allocate_exact_size(
        vec2(width, (width * 0.62).clamp(180., 300.)),
        egui::Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(outer, 8., Color32::from_rgb(13, 24, 43));
    let scale = ((width - 24.) / w as f32).min((outer.height() - 24.) / h as f32);
    let screen = Rect::from_center_size(outer.center(), vec2(w as f32 * scale, h as f32 * scale));
    let to_screen = |[x, y]: [f32; 2]| screen.min + screen.size() * vec2(x, y);
    painter.rect_filled(screen, 0., Color32::from_rgb(5, 10, 20));
    painter.rect_stroke(
        screen,
        0.,
        Stroke::new(1., Color32::from_rgb(98, 118, 142)),
        egui::StrokeKind::Outside,
    );
    let default = if calibrating {
        cal.effective_rect().corners()
    } else {
        cal.default_quad_for(w, h, source, fill)
    };
    let quad = if cal.perspective_enabled && validate_quad(cal.quad).is_ok() {
        cal.quad
    } else {
        default
    };
    let Ok(map) = solve_homography(quad) else {
        return;
    };
    let at = |x: f32, y: f32| {
        let [u, v] = map
            .forward
            .transform(x as f64, y as f64)
            .unwrap_or([0.5, 0.5]);
        to_screen([u as f32, v as f32])
    };
    let grid = Stroke::new(1., Color32::from_rgb(54, 86, 127));
    let frame = Stroke::new(1.6, Color32::from_rgb(108, 177, 255));
    let amber = Color32::from_rgb(255, 177, 66);
    let white = Stroke::new(1.5, Color32::from_rgb(232, 243, 255));
    painter.add(Shape::convex_polygon(
        quad.map(to_screen).to_vec(),
        Color32::from_rgb(22, 45, 78),
        frame,
    ));
    for n in 1..8 {
        let t = n as f32 / 8.;
        painter.line_segment([at(0., t), at(1., t)], grid);
        painter.line_segment([at(t, 0.), at(t, 1.)], grid);
    }
    // The output preview shows the fitted image (including letterboxing).
    // The calibration layer draws its reference in effective-area pixels.
    let [ew, eh] = if calibrating || (cal.perspective_enabled && validate_quad(cal.quad).is_ok()) {
        cal.effective_pixels(w, h)
    } else {
        [
            (quad[1][0] - quad[0][0]) * w as f32,
            (quad[3][1] - quad[0][1]) * h as f32,
        ]
    };
    let bw = (0.62 * ew).min(0.58 * eh * cal.reference_aspect);
    let (rx, ry) = (bw / ew * 0.5, bw / cal.reference_aspect / eh * 0.5);
    let corners = [
        at(0.5 - rx, 0.5 - ry),
        at(0.5 + rx, 0.5 - ry),
        at(0.5 + rx, 0.5 + ry),
        at(0.5 - rx, 0.5 + ry),
    ];
    painter.add(Shape::closed_line(corners.to_vec(), white));
    let ellipse = (0..64)
        .map(|i| {
            let (s, c) = (std::f32::consts::TAU * i as f32 / 64.).sin_cos();
            at(0.5 + rx * c, 0.5 + ry * s)
        })
        .collect();
    painter.add(Shape::closed_line(ellipse, white));
    let center = at(0.5, 0.5);
    for delta in [vec2(5., 0.), vec2(0., 5.)] {
        painter.line_segment([center - delta, center + delta], Stroke::new(1.8, amber));
    }
    let anchor = match cal.rotation {
        Rotation::Deg0 => at(0.5, 0.078),
        Rotation::Deg90 => at(0.922, 0.5),
        Rotation::Deg180 => at(0.5, 0.922),
        Rotation::Deg270 => at(0.078, 0.5),
    };
    let galley = painter.layout_no_wrap("上（UP）".into(), FontId::proportional(12.), amber);
    painter.add(
        egui::epaint::TextShape::new(anchor - galley.size() * 0.5, galley, amber)
            .with_angle_and_anchor(
                (cal.rotation.degrees() as f32).to_radians(),
                Align2::CENTER_CENTER,
            ),
    );
    if cal.perspective_enabled {
        for point in cal.quad {
            painter.circle_filled(to_screen(point), 3.5, amber);
        }
    }
}
