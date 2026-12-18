//! Pure geometry used by the calibration UI, the virtual-display planner and
//! the pixel shaders.
//!
//! # Coordinate convention
//!
//! * Output coordinates are normalized to the HDMI output raster: `(0, 0)` is
//!   the top-left corner and `(1, 1)` the bottom-right corner.
//! * `q` is the normalized coordinate of the *oriented* source canvas. It is
//!   the virtual-desktop / captured image after applying the requested rotation.
//! * A render plan stores the inverse mapping `output uv -> q` so the pixel
//!   shader can perform an inverse warp for every output pixel.
//! * `k` is the physical horizontal stretch applied by the LED processor,
//!   relative to the vertical axis. A centered raster box whose width / height
//!   is `reference_aspect` looks square on the LED wall when `k = 1 /
//!   reference_aspect`. The physical LED aspect is therefore
//!   `R_led = k * (W_eff / H_eff)`.
//!
//! All functions in this module are deterministic, GPU-free and unit-tested.

use std::fmt;

use serde::{Deserialize, Serialize};

pub const MAX_MARGIN: f32 = 0.45;
pub const MAX_MARGIN_SUM: f32 = 0.90;
pub const MIN_REFERENCE_ASPECT: f32 = 0.25;
pub const MAX_REFERENCE_ASPECT: f32 = 4.0;
pub const MIN_SOURCE_ASPECT: f32 = 0.05;
pub const MAX_SOURCE_ASPECT: f32 = 20.0;

pub const VIRTUAL_MIN_WIDTH: u32 = 640;
pub const VIRTUAL_MIN_HEIGHT: u32 = 360;
pub const VIRTUAL_MAX_WIDTH: u32 = 7680;
pub const VIRTUAL_MAX_HEIGHT: u32 = 4320;
pub const VIRTUAL_MAX_PIXELS: u64 = 7680 * 4320;

/// Standard 16:9 virtual display presets for mode A3.
pub const A3_PRESETS: &[(u32, u32, &str)] = &[
    (1280, 720, "1280 × 720"),
    (1920, 1080, "1920 × 1080"),
    (2560, 1440, "2560 × 1440"),
    (3840, 2160, "3840 × 2160"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub const ALL: [Rotation; 4] = [
        Rotation::Deg0,
        Rotation::Deg90,
        Rotation::Deg180,
        Rotation::Deg270,
    ];

    pub const fn degrees(self) -> u16 {
        match self {
            Rotation::Deg0 => 0,
            Rotation::Deg90 => 90,
            Rotation::Deg180 => 180,
            Rotation::Deg270 => 270,
        }
    }

    /// Clockwise rotation swaps width and height for odd quarter turns.
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Rotation::Deg90 | Rotation::Deg270)
    }

    pub const fn quarter_turns(self) -> u32 {
        match self {
            Rotation::Deg0 => 0,
            Rotation::Deg90 => 1,
            Rotation::Deg180 => 2,
            Rotation::Deg270 => 3,
        }
    }
}

impl fmt::Display for Rotation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}°", self.degrees())
    }
}

/// A normalized rectangle in output-raster coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct NormRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NormRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn full() -> Self {
        Self::new(0.0, 0.0, 1.0, 1.0)
    }

    pub fn corners(self) -> [[f32; 2]; 4] {
        [
            [self.x, self.y],
            [self.x + self.w, self.y],
            [self.x + self.w, self.y + self.h],
            [self.x, self.y + self.h],
        ]
    }

    pub fn center(self) -> [f32; 2] {
        [self.x + self.w * 0.5, self.y + self.h * 0.5]
    }

    pub fn is_usable(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.w > 0.0
            && self.h > 0.0
    }
}

/// User-managed geometric calibration. Every field has a safe sanitized range,
/// and malformed JSON is handled by `serde(default)` plus `sanitize`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Calibration {
    /// Fraction of output raster hidden/cropped at the left edge.
    pub left: f32,
    /// Fraction hidden at the right edge.
    pub right: f32,
    /// Fraction hidden at the top edge.
    pub top: f32,
    /// Fraction hidden at the bottom edge.
    pub bottom: f32,
    /// Width / height of the center reference box in output raster pixels.
    /// Adjust until it looks square on the physical LED wall. `k = 1 / this`.
    pub reference_aspect: f32,
    pub rotation: Rotation,
    /// Enable the optional four-corner projective warp.
    pub perspective_enabled: bool,
    /// Destination quad for the oriented source square, in output-raster
    /// coordinates, ordered TL, TR, BR, BL. Only used when `perspective_enabled`.
    pub quad: [[f32; 2]; 4],
}

impl Default for Calibration {
    fn default() -> Self {
        Self {
            left: 0.0,
            right: 0.0,
            top: 0.0,
            bottom: 0.0,
            reference_aspect: 1.0,
            rotation: Rotation::Deg0,
            perspective_enabled: false,
            quad: [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]],
        }
    }
}

impl Calibration {
    /// Clamp every numeric value into a non-degenerate safe range.
    ///
    /// The requested domain from the specification is `[0, 0.5)` per margin.
    /// We additionally cap each margin at 0.45 and each opposing pair at 0.90,
    /// so the effective area is never smaller than 10% in either axis.
    pub fn sanitize(&mut self) {
        fn finite(value: f32, fallback: f32) -> f32 {
            if value.is_finite() { value } else { fallback }
        }

        self.left = finite(self.left, 0.0).clamp(0.0, MAX_MARGIN);
        self.right = finite(self.right, 0.0).clamp(0.0, MAX_MARGIN);
        let horizontal = self.left + self.right;
        if horizontal > MAX_MARGIN_SUM {
            let scale = MAX_MARGIN_SUM / horizontal;
            self.left *= scale;
            self.right *= scale;
        }

        self.top = finite(self.top, 0.0).clamp(0.0, MAX_MARGIN);
        self.bottom = finite(self.bottom, 0.0).clamp(0.0, MAX_MARGIN);
        let vertical = self.top + self.bottom;
        if vertical > MAX_MARGIN_SUM {
            let scale = MAX_MARGIN_SUM / vertical;
            self.top *= scale;
            self.bottom *= scale;
        }

        self.reference_aspect =
            finite(self.reference_aspect, 1.0).clamp(MIN_REFERENCE_ASPECT, MAX_REFERENCE_ASPECT);

        for (index, point) in self.quad.iter_mut().enumerate() {
            let fallback = Calibration::default().quad[index];
            point[0] = finite(point[0], fallback[0]).clamp(0.0, 1.0);
            point[1] = finite(point[1], fallback[1]).clamp(0.0, 1.0);
        }
    }

    #[must_use]
    pub fn sanitized(&self) -> Self {
        let mut sanitized = self.clone();
        sanitized.sanitize();
        sanitized
    }

    /// The effective, visible part of the HDMI raster after the LED processor
    /// crops its four edges.
    pub fn effective_rect(&self) -> NormRect {
        let c = self.sanitized();
        NormRect::new(
            c.left,
            c.top,
            (1.0 - c.left - c.right).max(0.1),
            (1.0 - c.top - c.bottom).max(0.1),
        )
    }

    /// Physical horizontal stretch of the LED processor: `k = h / w` of the
    /// centered reference box that looks physically square.
    pub fn lateral_stretch(&self) -> f32 {
        1.0 / self.sanitized().reference_aspect
    }

    pub fn effective_pixels(&self, output_width: u32, output_height: u32) -> [f32; 2] {
        let active = self.effective_rect();
        [
            active.w * output_width.max(1) as f32,
            active.h * output_height.max(1) as f32,
        ]
    }

    /// Physical aspect ratio of the effective LED wall, `k * (W_eff / H_eff)`.
    pub fn led_aspect(&self, output_width: u32, output_height: u32) -> f32 {
        let [w, h] = self.effective_pixels(output_width, output_height);
        self.lateral_stretch() * w / h.max(1.0)
    }

    /// Aspect ratio (width / height) of the source after clockwise rotation.
    pub fn oriented_aspect(&self, source_aspect: f32) -> f32 {
        let a = sanitize_source_aspect(source_aspect);
        if self.rotation.swaps_axes() {
            1.0 / a
        } else {
            a
        }
    }

    /// Quad that would be used by the current plan if perspective was enabled.
    /// UI code uses this when ticking "四点透视" so geometry does not jump.
    pub fn default_quad_for(
        &self,
        output_width: u32,
        output_height: u32,
        source_aspect: f32,
        fill_canvas: bool,
    ) -> [[f32; 2]; 4] {
        let active = self.effective_rect();
        if fill_canvas {
            return active.corners();
        }
        fit_content_rect(self, output_width, output_height, source_aspect).corners()
    }

    /// Build the inverse mapping used by the pixel shader.
    ///
    /// * Fit modes (A1/A2/A3) put the largest rectangle with the rotated
    ///   source aspect inside the *physically corrected* effective area, then
    ///   pre-squeeze it horizontally by `1/k` in the output raster. The rest
    ///   of the raster is black.
    /// * Mode B (`fill_canvas`) maps the whole oriented virtual desktop onto the
    ///   whole effective area. The tiny aspect error from 8-pixel rounding is
    ///   absorbed by this anisotropic mapping.
    /// * With perspective enabled, the explicit quad replaces the fit box.
    pub fn render_plan(
        &self,
        output_width: u32,
        output_height: u32,
        source_aspect: f32,
        fill_canvas: bool,
    ) -> Result<RenderPlan, GeometryError> {
        let cal = self.sanitized();
        if output_width == 0 || output_height == 0 {
            return Err(GeometryError::ZeroOutput);
        }
        let output_size = [output_width as f32, output_height as f32];
        let active = cal.effective_rect();
        let k = cal.lateral_stretch();
        let led_aspect = cal.led_aspect(output_width, output_height);
        let oriented_source_aspect = cal.oriented_aspect(source_aspect);
        if !led_aspect.is_finite() || !oriented_source_aspect.is_finite() {
            return Err(GeometryError::NonFinite);
        }

        let fit_rect = fit_content_rect(&cal, output_width, output_height, source_aspect);
        let fit_content = if fill_canvas { active } else { fit_rect };
        let content = fit_content;
        let affine_inverse = affine_inverse_for_rect(content);

        let (inverse, perspective, content) = if cal.perspective_enabled {
            let homography = solve_homography(cal.quad)?;
            // Report the bounding box of the quad as the content rectangle.
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            );
            for [x, y] in cal.quad {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
            (
                homography.inverse.as_f32(),
                true,
                NormRect::new(min_x, min_y, max_x - min_x, max_y - min_y),
            )
        } else {
            (affine_inverse, false, content)
        };

        Ok(RenderPlan {
            output_size,
            active,
            content,
            fit_content,
            effective_size: [active.w * output_size[0], active.h * output_size[1]],
            inverse,
            k,
            led_aspect,
            oriented_source_aspect,
            rotation: cal.rotation,
            fill_canvas,
            perspective,
        })
    }
}

fn sanitize_source_aspect(aspect: f32) -> f32 {
    if aspect.is_finite() {
        aspect.clamp(MIN_SOURCE_ASPECT, MAX_SOURCE_ASPECT)
    } else {
        16.0 / 9.0
    }
}

fn fit_content_rect(
    cal: &Calibration,
    output_width: u32,
    output_height: u32,
    source_aspect: f32,
) -> NormRect {
    let active = cal.effective_rect();
    let ow = output_width.max(1) as f32;
    let oh = output_height.max(1) as f32;
    let w_eff = active.w * ow;
    let h_eff = active.h * oh;
    let k = cal.lateral_stretch();
    let led_aspect = k * w_eff / h_eff;
    let src_aspect = cal.oriented_aspect(source_aspect);

    // Work in physical LED space: available physical width is k * w_eff and
    // physical height is h_eff. Fit the source aspect there, then convert the
    // chosen rectangle back to pre-stretched raster pixels by dividing width by k.
    let (physical_w, physical_h) = if src_aspect >= led_aspect {
        (k * w_eff, k * w_eff / src_aspect)
    } else {
        (src_aspect * h_eff, h_eff)
    };
    let content_w = (physical_w / k / ow).clamp(0.0, active.w);
    let content_h = (physical_h / oh).clamp(0.0, active.h);
    NormRect::new(
        active.x + (active.w - content_w) * 0.5,
        active.y + (active.h - content_h) * 0.5,
        content_w,
        content_h,
    )
}

fn affine_inverse_for_rect(rect: NormRect) -> [f32; 9] {
    // q.x = (u - rect.x) / rect.w, q.y = (v - rect.y) / rect.h.
    let inv_w = 1.0 / rect.w.max(f32::EPSILON);
    let inv_h = 1.0 / rect.h.max(f32::EPSILON);
    [
        inv_w,
        0.0,
        -rect.x * inv_w,
        0.0,
        inv_h,
        -rect.y * inv_h,
        0.0,
        0.0,
        1.0,
    ]
}

/// A fully resolved frame mapping. `inverse` is row-major and maps
/// `[output_u, output_v, 1]` to homogeneous `[q.x, q.y, w]`.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderPlan {
    pub output_size: [f32; 2],
    /// Effective/visible rectangle after LED crop margins.
    pub active: NormRect,
    /// Rectangle used for `fit` modes. Equals `active` for mode B.
    pub fit_content: NormRect,
    /// Effective content box; for perspective warp this is the quad's AABB.
    pub content: NormRect,
    pub effective_size: [f32; 2],
    pub inverse: [f32; 9],
    pub k: f32,
    pub led_aspect: f32,
    pub oriented_source_aspect: f32,
    pub rotation: Rotation,
    pub fill_canvas: bool,
    pub perspective: bool,
}

impl RenderPlan {
    /// Apply the CPU-side inverse mapping to an output UV. Handy for tests and
    /// for mapping pointer positions in the calibration layer.
    pub fn map_output_to_q(&self, uv: [f32; 2]) -> Option<[f32; 2]> {
        let m = &self.inverse;
        let x = m[0] * uv[0] + m[1] * uv[1] + m[2];
        let y = m[3] * uv[0] + m[4] * uv[1] + m[5];
        let w = m[6] * uv[0] + m[7] * uv[1] + m[8];
        if w.abs() < 1e-9 {
            return None;
        }
        Some([x / w, y / w])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeometryError {
    ZeroOutput,
    NonFinite,
    InvalidQuad(&'static str),
    DegenerateMatrix,
    InvalidVirtualResolution(String),
    VirtualResolutionOutOfRange,
}

impl fmt::Display for GeometryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GeometryError::ZeroOutput => write!(f, "输出分辨率不能为 0"),
            GeometryError::NonFinite => write!(f, "几何参数不是有限数值"),
            GeometryError::InvalidQuad(reason) => write!(f, "四点透视参数无效：{reason}"),
            GeometryError::DegenerateMatrix => write!(f, "几何变换矩阵不可逆（区域退化）"),
            GeometryError::InvalidVirtualResolution(reason) => {
                write!(f, "虚拟屏分辨率无效：{reason}")
            }
            GeometryError::VirtualResolutionOutOfRange => write!(
                f,
                "虚拟屏分辨率为空或超出安全范围（宽 640–7680、高 360–4320、宽高均为 8 的倍数）"
            ),
        }
    }
}

impl std::error::Error for GeometryError {}

// ---------------------------------------------------------------------------
// Homography
// ---------------------------------------------------------------------------

/// Row-major 3x3 matrix in double precision for stable CPU geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3(pub [f64; 9]);

impl Mat3 {
    pub const IDENTITY: Mat3 = Mat3([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    pub fn as_f32(self) -> [f32; 9] {
        self.0.map(|value| value as f32)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, rhs: Mat3) -> Mat3 {
        let mut out = [0.0; 9];
        for row in 0..3 {
            for col in 0..3 {
                out[row * 3 + col] = (0..3)
                    .map(|k| self.0[row * 3 + k] * rhs.0[k * 3 + col])
                    .sum();
            }
        }
        Mat3(out)
    }

    /// Multiply by a column vector `[x, y, 1]`, returning homogeneous coords.
    pub fn transform(self, x: f64, y: f64) -> Option<[f64; 2]> {
        let hx = self.0[0] * x + self.0[1] * y + self.0[2];
        let hy = self.0[3] * x + self.0[4] * y + self.0[5];
        let hw = self.0[6] * x + self.0[7] * y + self.0[8];
        if !hw.is_finite() || hw.abs() < 1e-12 {
            return None;
        }
        let point = [hx / hw, hy / hw];
        (point[0].is_finite() && point[1].is_finite()).then_some(point)
    }

    pub fn determinant(self) -> f64 {
        let m = self.0;
        m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6])
            + m[2] * (m[3] * m[7] - m[4] * m[6])
    }

    pub fn inverse(self) -> Result<Mat3, GeometryError> {
        let m = self.0;
        let c00 = m[4] * m[8] - m[5] * m[7];
        let c01 = -(m[3] * m[8] - m[5] * m[6]);
        let c02 = m[3] * m[7] - m[4] * m[6];
        let c10 = -(m[1] * m[8] - m[2] * m[7]);
        let c11 = m[0] * m[8] - m[2] * m[6];
        let c12 = -(m[0] * m[7] - m[1] * m[6]);
        let c20 = m[1] * m[5] - m[2] * m[4];
        let c21 = -(m[0] * m[5] - m[2] * m[3]);
        let c22 = m[0] * m[4] - m[1] * m[3];
        // Adjugate = transpose(cofactor matrix); divide every entry by det.
        let det = m[0] * c00 + m[1] * c01 + m[2] * c02;
        if !det.is_finite() || det.abs() < 1e-12 {
            return Err(GeometryError::DegenerateMatrix);
        }
        let inv = 1.0 / det;
        Ok(Mat3([
            c00 * inv,
            c10 * inv,
            c20 * inv,
            c01 * inv,
            c11 * inv,
            c21 * inv,
            c02 * inv,
            c12 * inv,
            c22 * inv,
        ]))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Homography {
    /// Maps the oriented source unit square `(u, v) ∈ [0,1]²` to the output
    /// quad (normalized output raster coordinates).
    pub forward: Mat3,
    /// Maps normalized output raster coordinates back to source `q` coordinates.
    pub inverse: Mat3,
}

/// Validate a destination quad ordered TL, TR, BR, BL.
///
/// Coordinates must be finite and inside `[0, 1]`; the polygon must be convex
/// and have a non-negligible area. Bow-tie/self-intersecting and concave quads
/// are rejected because an inverse homography would fold the image.
pub fn validate_quad(quad: [[f32; 2]; 4]) -> Result<(), GeometryError> {
    for point in quad {
        if !point[0].is_finite() || !point[1].is_finite() {
            return Err(GeometryError::InvalidQuad("角点包含非有限数值"));
        }
        if point[0] < 0.0 || point[0] > 1.0 || point[1] < 0.0 || point[1] > 1.0 {
            return Err(GeometryError::InvalidQuad(
                "角点必须位于归一化输出范围 [0, 1] 内",
            ));
        }
    }

    let mut sign = 0.0_f64;
    let mut min_cross = f64::INFINITY;
    for i in 0..4 {
        let a = quad[i];
        let b = quad[(i + 1) % 4];
        let c = quad[(i + 2) % 4];
        let abx = (b[0] - a[0]) as f64;
        let aby = (b[1] - a[1]) as f64;
        let bcx = (c[0] - b[0]) as f64;
        let bcy = (c[1] - b[1]) as f64;
        if abx.hypot(aby) < 1e-4 || bcx.hypot(bcy) < 1e-4 {
            return Err(GeometryError::InvalidQuad("存在重合或过短的边"));
        }
        let cross = abx * bcy - aby * bcx;
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross * sign <= 0.0 {
            return Err(GeometryError::InvalidQuad("四点必须构成无自交的凸四边形"));
        }
        min_cross = min_cross.min(cross.abs());
    }
    if sign == 0.0 || min_cross < 1e-8 {
        return Err(GeometryError::InvalidQuad("四边形退化为一条直线或面积为零"));
    }
    // Y increases downwards, so TL -> TR -> BR -> BL has positive winding.
    if sign < 0.0 {
        return Err(GeometryError::InvalidQuad(
            "角点顺序会造成镜像，请按左上、右上、右下、左下顺时针排列",
        ));
    }
    Ok(())
}

/// Solve the 8 unknown coefficients of a unit-square → quad homography.
///
/// With `h33 = 1`, each source corner `(u, v) -> (X, Y)` contributes:
/// `a u + b v + c - g u X - h v X = X`
/// `d u + e v + f - g u Y - h v Y = Y`
///
/// We solve this 8x8 system with Gaussian elimination and partial pivoting,
/// then invert the resulting 3x3 matrix for the shader's inverse mapping.
pub fn solve_homography(quad: [[f32; 2]; 4]) -> Result<Homography, GeometryError> {
    validate_quad(quad)?;
    let source = [(0.0_f64, 0.0_f64), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let mut a = [[0.0_f64; 9]; 8];
    for (row, ((u, v), point)) in source.into_iter().zip(quad.iter()).enumerate() {
        let x = point[0] as f64;
        let y = point[1] as f64;
        let r = row * 2;
        a[r] = [u, v, 1.0, 0.0, 0.0, 0.0, -u * x, -v * x, x];
        a[r + 1] = [0.0, 0.0, 0.0, u, v, 1.0, -u * y, -v * y, y];
    }

    for col in 0..8 {
        let mut pivot_row = col;
        for row in (col + 1)..8 {
            if a[row][col].abs() > a[pivot_row][col].abs() {
                pivot_row = row;
            }
        }
        if a[pivot_row][col].abs() < 1e-11 {
            return Err(GeometryError::DegenerateMatrix);
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
        }
        let pivot = a[col][col];
        for value in &mut a[col][col..9] {
            *value /= pivot;
        }
        for row in 0..8 {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            if factor == 0.0 {
                continue;
            }
            for k in col..9 {
                a[row][k] -= factor * a[col][k];
            }
        }
    }

    let solution = [
        a[0][8], a[1][8], a[2][8], a[3][8], a[4][8], a[5][8], a[6][8], a[7][8],
    ];
    let forward = Mat3([
        solution[0],
        solution[1],
        solution[2],
        solution[3],
        solution[4],
        solution[5],
        solution[6],
        solution[7],
        1.0,
    ]);
    let inverse = forward.inverse()?;
    Ok(Homography { forward, inverse })
}

// ---------------------------------------------------------------------------
// Virtual display resolution planning
// ---------------------------------------------------------------------------

/// Round to the nearest multiple of eight using integer arithmetic. 8-pixel
/// alignment keeps D3D11/WGC buffers and H.264/HEVC virtual-display encoders
/// happy without leaving a large rounding error.
pub fn round_to_multiple_of_8(value: u32) -> u32 {
    let align = 8_u64;
    let rounded = ((u64::from(value) + align / 2) / align) * align;
    let max_aligned = (u64::from(u32::MAX) / align) * align;
    rounded.min(max_aligned) as u32
}

pub fn validate_mode_a3_resolution(width: u32, height: u32) -> Result<(), GeometryError> {
    if width == 0 || height == 0 {
        return Err(GeometryError::InvalidVirtualResolution(
            "分辨率不能为 0".into(),
        ));
    }
    if width % 8 != 0 || height % 8 != 0 {
        return Err(GeometryError::InvalidVirtualResolution(
            "宽高必须是 8 的倍数".into(),
        ));
    }
    if width < 1280 || height < 720 || width > VIRTUAL_MAX_WIDTH || height > VIRTUAL_MAX_HEIGHT {
        return Err(GeometryError::InvalidVirtualResolution(
            "模式 A3 仅支持 1280×720 以上的 16:9 分辨率，最大 7680×4320".into(),
        ));
    }
    if u64::from(width) * 9 != u64::from(height) * 16 {
        return Err(GeometryError::InvalidVirtualResolution(
            "模式 A3 必须是标准 16:9（宽:高 = 16:9）".into(),
        ));
    }
    Ok(())
}

pub fn validate_custom_virtual_resolution(width: u32, height: u32) -> Result<(), GeometryError> {
    if !(VIRTUAL_MIN_WIDTH..=VIRTUAL_MAX_WIDTH).contains(&width)
        || !(VIRTUAL_MIN_HEIGHT..=VIRTUAL_MAX_HEIGHT).contains(&height)
        || width % 8 != 0
        || height % 8 != 0
        || u64::from(width) * u64::from(height) > VIRTUAL_MAX_PIXELS
    {
        return Err(GeometryError::VirtualResolutionOutOfRange);
    }
    Ok(())
}

/// Auto resolution for mode B ("wide virtual desktop, full fill").
///
/// The virtual canvas is laid out so that, after the configured rotation, it
/// has the physical LED aspect `R_led`. We preserve the HD short edge (1080)
/// when the canvas is wider than 16:9, otherwise preserve the HD long edge
/// (1920), and round the varying dimension to a multiple of 8. Extreme
/// calibration values that cannot fit VDD's safe 7680×4320 envelope return an
/// error and the UI asks for a manual resolution or less extreme geometry.
///
/// A 90°/270° rotation swaps axes, so the pre-rotation canvas aspect is the
/// reciprocal of `R_led`.
pub fn auto_mode_b_resolution(
    calibration: &Calibration,
    output_width: u32,
    output_height: u32,
) -> Result<(u32, u32), GeometryError> {
    if output_width == 0 || output_height == 0 {
        return Err(GeometryError::ZeroOutput);
    }
    let cal = calibration.sanitized();
    let led_aspect = cal.led_aspect(output_width, output_height) as f64;
    if !led_aspect.is_finite() || led_aspect <= 0.0 {
        return Err(GeometryError::NonFinite);
    }
    let oriented = if cal.rotation.swaps_axes() {
        1.0 / led_aspect
    } else {
        led_aspect
    };

    let wide = 16.0 / 9.0;
    let (mut w, mut h) = if oriented >= wide {
        let w = round_to_multiple_of_8((1080.0 * oriented).round().clamp(1.0, 100_000.0) as u32);
        (w, 1080_u32)
    } else {
        let h = round_to_multiple_of_8((1920.0 / oriented).round().clamp(1.0, 100_000.0) as u32);
        (1920_u32, h)
    };

    // Scale down proportionally if the HD-anchored result exceeds VDD limits.
    if w > VIRTUAL_MAX_WIDTH || h > VIRTUAL_MAX_HEIGHT || w < 1 || h < 1 {
        let scale_w = VIRTUAL_MAX_WIDTH as f64 / w as f64;
        let scale_h = VIRTUAL_MAX_HEIGHT as f64 / h as f64;
        let scale = scale_w.min(scale_h).min(1.0);
        w = round_to_multiple_of_8((w as f64 * scale).floor() as u32);
        h = round_to_multiple_of_8((h as f64 * scale).floor() as u32);
        // Flooring can undershoot the exact aspect; nudge the longest varying
        // dimension by one 8-pixel step if that brings the aspect closer.
        let target = oriented;
        let mut best = (w.max(8), h.max(8));
        let mut best_err = (w as f64 / h.max(1) as f64 / target - 1.0).abs();
        for dw in 0..=1 {
            for dh in 0..=1 {
                let cw = w.saturating_add(dw * 8).min(VIRTUAL_MAX_WIDTH);
                let ch = h.saturating_add(dh * 8).min(VIRTUAL_MAX_HEIGHT);
                if cw == 0 || ch == 0 {
                    continue;
                }
                let err = (cw as f64 / ch as f64 / target - 1.0).abs();
                if err < best_err {
                    best = (cw, ch);
                    best_err = err;
                }
            }
        }
        w = best.0;
        h = best.1;
    }

    validate_custom_virtual_resolution(w, h)?;
    Ok((w, h))
}

/// Relative aspect mismatch between the virtual canvas and the physical LED
/// wall after rotation. In mode B this mismatch is absorbed by full-canvas
/// mapping, so the final physical aspect is always `R_led`.
pub fn mode_b_rounding_residual(
    calibration: &Calibration,
    output_width: u32,
    output_height: u32,
    virtual_width: u32,
    virtual_height: u32,
) -> f32 {
    if virtual_width == 0 || virtual_height == 0 || output_width == 0 || output_height == 0 {
        return f32::NAN;
    }
    let cal = calibration.sanitized();
    let led = cal.led_aspect(output_width, output_height);
    let mut canvas = virtual_width as f32 / virtual_height as f32;
    if cal.rotation.swaps_axes() {
        canvas = 1.0 / canvas;
    }
    led / canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32, tolerance: f32) {
        assert!((a - b).abs() <= tolerance, "expected {b}, got {a}");
    }

    #[test]
    fn default_calibration_is_identity_fit() {
        let cal = Calibration::default();
        assert_eq!(cal.lateral_stretch(), 1.0);
        approx(cal.led_aspect(1920, 1080), 16.0 / 9.0, 1e-5);
        let plan = cal.render_plan(1920, 1080, 16.0 / 9.0, false).unwrap();
        approx(plan.k, 1.0, 1e-6);
        approx(plan.fit_content.x, 0.0, 1e-6);
        approx(plan.fit_content.y, 0.0, 1e-6);
        approx(plan.fit_content.w, 1.0, 1e-6);
        approx(plan.fit_content.h, 1.0, 1e-6);
        let center = plan.map_output_to_q([0.5, 0.5]).unwrap();
        approx(center[0], 0.5, 1e-5);
        approx(center[1], 0.5, 1e-5);
    }

    #[test]
    fn margins_are_clamped_and_safe() {
        let mut cal = Calibration {
            left: 0.9,
            right: 0.8,
            top: -3.0,
            bottom: f32::NAN,
            reference_aspect: 99.0,
            ..Default::default()
        };
        cal.sanitize();
        assert!((cal.left + cal.right - MAX_MARGIN_SUM).abs() < 1e-6);
        assert!(cal.left <= MAX_MARGIN + 1e-6 && cal.right <= MAX_MARGIN + 1e-6);
        assert_eq!(cal.top, 0.0);
        assert_eq!(cal.bottom, 0.0);
        assert_eq!(cal.reference_aspect, MAX_REFERENCE_ASPECT);
        let rect = cal.effective_rect();
        assert!(rect.w >= 0.099 && rect.h >= 0.1);
        assert!(rect.w > 0.0 && rect.h > 0.0);
    }

    #[test]
    fn lateral_stretch_squeezes_content_horizontally() {
        // k = 2 means the LED processor stretches x by 2. To fill the active
        // height with 16:9 content in a 32:9 physical area, the raster box
        // must be half as wide as the effective raster.
        let cal = Calibration {
            reference_aspect: 0.5,
            ..Default::default()
        };
        let plan = cal.render_plan(1920, 1080, 16.0 / 9.0, false).unwrap();
        approx(plan.k, 2.0, 1e-6);
        approx(plan.led_aspect, 32.0 / 9.0, 1e-4);
        approx(plan.fit_content.x, 0.25, 1e-5);
        approx(plan.fit_content.w, 0.5, 1e-5);
        approx(plan.fit_content.y, 0.0, 1e-5);
        approx(plan.fit_content.h, 1.0, 1e-5);
        // Physical content after the LED's k=2 stretch is again 16:9.
        let physical_aspect = plan.fit_content.w * plan.output_size[0] * plan.k
            / (plan.fit_content.h * plan.output_size[1]);
        approx(physical_aspect, 16.0 / 9.0, 1e-4);
    }

    #[test]
    fn non_16_9_source_gets_letterboxed_or_pillarboxed() {
        let cal = Calibration::default();
        let plan = cal.render_plan(1920, 1080, 4.0 / 3.0, false).unwrap();
        approx(plan.fit_content.w, 0.75, 1e-5);
        approx(plan.fit_content.x, 0.125, 1e-5);
        approx(plan.fit_content.h, 1.0, 1e-5);
        // Outside the content box the inverse maps q outside [0,1].
        let q = plan.map_output_to_q([0.05, 0.5]).unwrap();
        assert!(q[0] < 0.0);
    }

    #[test]
    fn rotation_swaps_source_aspect_for_fit() {
        for rotation in [Rotation::Deg90, Rotation::Deg270] {
            let cal = Calibration {
                rotation,
                ..Default::default()
            };
            let plan = cal.render_plan(1920, 1080, 16.0 / 9.0, false).unwrap();
            approx(plan.oriented_source_aspect, 9.0 / 16.0, 1e-6);
            approx(plan.fit_content.w, 81.0 / 256.0, 1e-4);
            approx(plan.fit_content.h, 1.0, 1e-4);
            approx(plan.fit_content.x, (1.0 - 81.0 / 256.0) * 0.5, 1e-5);
        }
    }

    #[test]
    fn active_margins_offset_content_centering() {
        let cal = Calibration {
            left: 0.1,
            right: 0.2,
            top: 0.05,
            bottom: 0.15,
            ..Default::default()
        };
        let plan = cal.render_plan(1920, 1080, 16.0 / 9.0, false).unwrap();
        approx(plan.active.x, 0.1, 1e-6);
        approx(plan.active.w, 0.7, 1e-6);
        approx(plan.active.y, 0.05, 1e-6);
        approx(plan.active.h, 0.8, 1e-6);
        approx(plan.fit_content.x, 0.1, 1e-5);
        approx(plan.fit_content.w, 0.7, 1e-5);
        approx(plan.fit_content.y, 0.10, 1e-5);
        approx(plan.fit_content.h, 0.70, 1e-5);
    }

    #[test]
    fn mode_b_full_canvas_fills_effective_rect() {
        let cal = Calibration {
            left: 0.05,
            right: 0.05,
            top: 0.1,
            bottom: 0.1,
            ..Default::default()
        };
        let plan = cal.render_plan(2560, 1440, 21.0 / 9.0, true).unwrap();
        assert!(plan.fill_canvas);
        approx(plan.fit_content.x, plan.active.x, 1e-6);
        approx(plan.fit_content.w, plan.active.w, 1e-6);
        assert_eq!(plan.fit_content.y, plan.active.y);
        assert_eq!(plan.fit_content.h, plan.active.h);
        let q = plan
            .map_output_to_q([plan.active.x, plan.active.y])
            .unwrap();
        approx(q[0], 0.0, 1e-5);
        approx(q[1], 0.0, 1e-5);
    }

    #[test]
    fn rounding_to_eight() {
        assert_eq!(round_to_multiple_of_8(1920), 1920);
        assert_eq!(round_to_multiple_of_8(1080), 1080);
        assert_eq!(round_to_multiple_of_8(2538), 2536);
        assert_eq!(round_to_multiple_of_8(2540), 2544);
        assert_eq!(round_to_multiple_of_8(1), 0);
        assert_eq!(round_to_multiple_of_8(u32::MAX) % 8, 0);
    }

    #[test]
    fn auto_mode_b_preserves_hd_baseline_and_alignment() {
        let cal = Calibration {
            reference_aspect: 1.0 / 2.0,
            ..Default::default()
        };
        let (w, h) = auto_mode_b_resolution(&cal, 1920, 1080).unwrap();
        assert_eq!(
            (w, h),
            (3840, 1080),
            "32:9 physical -> 3840x1080, 16:9 + k=2"
        );
        assert_eq!(w % 8, 0);
        assert_eq!(h % 8, 0);
        approx(w as f32 / h as f32, 32.0 / 9.0, 1e-4);
    }

    #[test]
    fn auto_mode_b_handles_narrow_ratio_and_rounding() {
        let cal = Calibration {
            reference_aspect: 1.5,
            ..Default::default()
        };
        let (w, h) = auto_mode_b_resolution(&cal, 1920, 1080).unwrap();
        assert_eq!(w, 1920);
        assert_eq!(h % 8, 0);
        assert!(h > 1080 && h < 1700);
        let residual = mode_b_rounding_residual(&cal, 1920, 1080, w, h);
        assert!((residual - 1.0).abs() < 0.01, "residual {residual}");
        validate_custom_virtual_resolution(w, h).unwrap();
    }

    #[test]
    fn auto_mode_b_swaps_canvas_for_quarter_rotation() {
        let cal = Calibration {
            reference_aspect: 0.5,
            rotation: Rotation::Deg90,
            ..Default::default()
        };
        let (w, h) = auto_mode_b_resolution(&cal, 1920, 1080).unwrap();
        // Physical 32:9; pre-rotation canvas is 9:32 (tall).
        assert!(h > w);
        approx(1.0 / (w as f32 / h as f32), 32.0 / 9.0, 0.02);
        let plan = cal
            .render_plan(1920, 1080, w as f32 / h as f32, true)
            .unwrap();
        // After a 90-degree rotation the oriented canvas matches physical LED.
        approx(plan.fit_content.w, 1.0, 1e-5);
    }

    #[test]
    fn auto_mode_b_scales_down_extreme_but_valid_ratio() {
        let cal = Calibration {
            left: 0.45,
            right: 0.45,
            reference_aspect: 0.25,
            ..Default::default()
        };
        // Effective raster aspect = 10% of 16:9; k=4 => physical LED ≈ 0.711.
        let result = auto_mode_b_resolution(&cal, 1920, 1080);
        match result {
            Ok((w, h)) => {
                assert!(w <= VIRTUAL_MAX_WIDTH && h <= VIRTUAL_MAX_HEIGHT);
                assert_eq!(w % 8, 0);
                assert_eq!(h % 8, 0);
            }
            Err(_) => {
                // Out-of-envelope is an explicit, non-panicking failure.
            }
        }
    }

    #[test]
    fn invalid_virtual_resolutions_are_rejected() {
        assert!(validate_mode_a3_resolution(1920, 1080).is_ok());
        assert!(validate_mode_a3_resolution(2560, 1440).is_ok());
        assert!(validate_mode_a3_resolution(1366, 768).is_err());
        assert!(validate_mode_a3_resolution(1920, 1200).is_err());
        assert!(validate_mode_a3_resolution(320, 180).is_err());
        assert!(validate_custom_virtual_resolution(2528, 1080).is_ok());
        assert!(validate_custom_virtual_resolution(2529, 1080).is_err());
        assert!(validate_custom_virtual_resolution(10, 10).is_err());
        assert!(validate_custom_virtual_resolution(8000, 4000).is_err());
        assert!(validate_custom_virtual_resolution(7680, 4320).is_ok());
    }

    #[test]
    fn homography_maps_unit_square_onto_quad() {
        let quad = [[0.12, 0.08], [0.91, 0.16], [0.82, 0.93], [0.20, 0.82]];
        let h = solve_homography(quad).unwrap();
        let unit = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
        for ((u, v), expected) in unit.into_iter().zip(quad) {
            let got = h.forward.transform(u, v).unwrap();
            assert!((got[0] - expected[0] as f64).abs() < 1e-8, "{got:?}");
            assert!((got[1] - expected[1] as f64).abs() < 1e-8, "{got:?}");
            let back = h.inverse.transform(got[0], got[1]).unwrap();
            assert!((back[0] - u).abs() < 1e-8);
            assert!((back[1] - v).abs() < 1e-8);
        }
    }

    #[test]
    fn homography_handles_affine_quads_and_center_projection() {
        let quad = [[0.2, 0.1], [0.8, 0.1], [0.8, 0.9], [0.2, 0.9]];
        let h = solve_homography(quad).unwrap();
        let center = h.forward.transform(0.5, 0.5).unwrap();
        // Quad coordinates are f32 in the public API, so the recovered
        // homography is only expected to be accurate to roughly f32 epsilon.
        assert!((center[0] - 0.5).abs() < 1e-6);
        assert!(
            (center[1] - 0.5).abs() < 1e-6,
            "center {center:?}, matrix {:?}",
            h.forward
        );
        // A projective quad has a vanishing point; validate a center displacement.
        let projective = [[0.1, 0.1], [0.9, 0.12], [0.75, 0.9], [0.25, 0.85]];
        let h = solve_homography(projective).unwrap();
        let c = h.forward.transform(0.5, 0.5).unwrap();
        assert!(
            c[0] > 0.45 && c[0] < 0.62 && c[1] > 0.4 && c[1] < 0.6,
            "{c:?}"
        );
    }

    #[test]
    fn invalid_quads_are_rejected() {
        let mirrored = [[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        assert!(solve_homography(mirrored).is_err());
        // Bow-tie (self-intersecting).
        let bowtie = [[0.1, 0.1], [0.9, 0.9], [0.9, 0.1], [0.1, 0.9]];
        assert!(matches!(
            solve_homography(bowtie),
            Err(GeometryError::InvalidQuad(_))
        ));
        // Concave.
        let concave = [[0.1, 0.1], [0.9, 0.1], [0.5, 0.4], [0.1, 0.9]];
        assert!(matches!(
            solve_homography(concave),
            Err(GeometryError::InvalidQuad(_))
        ));
        // Collinear.
        let flat = [[0.1, 0.5], [0.4, 0.5], [0.7, 0.5], [0.9, 0.5]];
        assert!(solve_homography(flat).is_err());
        // Out of range / non-finite.
        assert!(solve_homography([[0.0, 0.0], [1.2, 0.0], [1.0, 1.0], [0.0, 1.0]]).is_err());
        assert!(solve_homography([[f32::NAN, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]).is_err());
    }

    #[test]
    fn perspective_plan_uses_inverse_homography() {
        let cal = Calibration {
            perspective_enabled: true,
            quad: [[0.1, 0.1], [0.9, 0.08], [0.8, 0.9], [0.2, 0.92]],
            ..Default::default()
        };
        let plan = cal.render_plan(1920, 1080, 16.0 / 9.0, false).unwrap();
        assert!(plan.perspective);
        let h = solve_homography(cal.quad).unwrap();
        let source = [0.25, 0.75];
        let dest = h
            .forward
            .transform(source[0] as f64, source[1] as f64)
            .unwrap();
        let uv = [dest[0] as f32, dest[1] as f32];
        let q = plan.map_output_to_q(uv).unwrap();
        approx(q[0], source[0], 1e-4);
        approx(q[1], source[1], 1e-4);
        // A point outside the quad maps outside q in [0,1].
        let outside = plan.map_output_to_q([0.01, 0.01]).unwrap();
        assert!(outside[0] < 0.0 || outside[1] < 0.0 || outside[0] > 1.0 || outside[1] > 1.0);
    }

    #[test]
    fn rotation_mapping_formula_samples_source_corners() {
        // Mirrors the HLSL `rotate_source_uv` convention for a clockwise output rotation.
        fn inverse_rotate(q: [f32; 2], rotation: Rotation) -> [f32; 2] {
            match rotation {
                Rotation::Deg0 => q,
                Rotation::Deg90 => [q[1], 1.0 - q[0]],
                Rotation::Deg180 => [1.0 - q[0], 1.0 - q[1]],
                Rotation::Deg270 => [1.0 - q[1], q[0]],
            }
        }
        // 90° clockwise: output top-left comes from source bottom-left.
        let tl = inverse_rotate([0.0, 0.0], Rotation::Deg90);
        assert_eq!(tl, [0.0, 1.0]);
        // Output top-right comes from source top-left.
        let tr = inverse_rotate([1.0, 0.0], Rotation::Deg90);
        assert_eq!(tr, [0.0, 0.0]);
        // 270° clockwise: output top-left comes from source top-right.
        let tl270 = inverse_rotate([0.0, 0.0], Rotation::Deg270);
        assert_eq!(tl270, [1.0, 0.0]);
    }
}
