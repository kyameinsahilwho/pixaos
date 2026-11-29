//! Pinhole projector model, largest inscribed 16:9 wall rectangle, destination quad.
//!
//! Frames (design §2.1):
//! - panel: u right, v DOWN, origin top-left, 1280x720 ("logical", i.e. as seen upright on the wall)
//! - projector: x right, y down, z along the optical axis
//! - wall: X right, Y down (gravity), Z along the wall normal; wall plane is Z = 1
//!
//! R = Ryaw(psi) * Rpitch(theta) * Rroll(phi) * Rtrim   (review G7: trims are a fixed body rotation)
//! Panel -> wall homography Hpw = R * K^-1, wall -> panel Hwp = K * R^T.
//! All maths in f64 (review G1).

pub const W: f64 = 1280.0;
pub const H: f64 = 720.0;
pub const ASPECT: f64 = 16.0 / 9.0;
/// Relative height given up in the tie-break stage of `inscribed_rect`.
pub const TIE_SLACK: f64 = 1e-3;

pub type M3 = [[f64; 3]; 3];
pub type V3 = [f64; 3];
pub type Pt = (f64, f64);
/// Corner order everywhere: TL, TR, BL, BR (same as the vendor positions string).
pub type Quad = [Pt; 4];

/// Full panel in v-down panel coordinates, TL TR BL BR.
pub const PANEL: Quad = [(0.0, 0.0), (W, 0.0), (0.0, H), (W, H)];

pub fn mul(a: &M3, b: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    r
}

pub fn mv(a: &M3, v: V3) -> V3 {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

pub fn transpose(a: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = a[j][i];
        }
    }
    r
}

pub fn det3(m: &M3) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

pub fn inv3(m: &M3) -> Option<M3> {
    let d = det3(m);
    if !d.is_finite() || d.abs() < 1e-300 {
        return None;
    }
    let (a, b, c) = (m[0][0], m[0][1], m[0][2]);
    let (e, f, g) = (m[1][0], m[1][1], m[1][2]);
    let (h, i, j) = (m[2][0], m[2][1], m[2][2]);
    Some([
        [(f * j - g * i) / d, (c * i - b * j) / d, (b * g - c * f) / d],
        [(g * h - e * j) / d, (a * j - c * h) / d, (c * e - a * g) / d],
        [(e * i - f * h) / d, (b * h - a * i) / d, (a * f - b * e) / d],
    ])
}

fn rad(d: f64) -> f64 {
    d * std::f64::consts::PI / 180.0
}

/// +theta = nose up.
pub fn r_pitch(deg: f64) -> M3 {
    let (s, c) = rad(deg).sin_cos();
    [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
}
/// +psi = nose right.
pub fn r_yaw(deg: f64) -> M3 {
    let (s, c) = rad(deg).sin_cos();
    [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
}
/// +phi = right side down.
pub fn r_roll(deg: f64) -> M3 {
    let (s, c) = rad(deg).sin_cos();
    [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FovKind {
    Diag,
    Horiz,
}

impl FovKind {
    pub fn parse(s: &str) -> Option<FovKind> {
        match s {
            "diag" | "d" | "diagonal" => Some(FovKind::Diag),
            "horiz" | "h" | "horizontal" => Some(FovKind::Horiz),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            FovKind::Diag => "diag",
            FovKind::Horiz => "horiz",
        }
    }
    fn half_extent(&self) -> f64 {
        match self {
            FovKind::Diag => (W / 2.0).hypot(H / 2.0),
            FovKind::Horiz => W / 2.0,
        }
    }
}

/// Focal length in panel pixels from a full field-of-view angle.
pub fn focal_from_fov(fov_deg: f64, kind: FovKind) -> f64 {
    kind.half_extent() / rad(fov_deg / 2.0).tan()
}
pub fn fov_from_focal(f: f64, kind: FovKind) -> f64 {
    2.0 * (kind.half_extent() / f).atan().to_degrees()
}

/// Intrinsics. fx may differ from fy (review G8); cy is the vertical lens offset
/// in v-down panel pixels (360 = centred, 720 = 100% offset, optical axis at the bottom edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Optics {
    pub fx: f64,
    pub fy: f64,
    pub cx: f64,
    pub cy: f64,
}

impl Optics {
    pub fn new(fov_deg: f64, kind: FovKind, cy: f64, fy_ratio: f64) -> Optics {
        let f = focal_from_fov(fov_deg, kind);
        Optics { fx: f, fy: f * fy_ratio, cx: W / 2.0, cy }
    }
    pub fn with_focal(f: f64, cy: f64) -> Optics {
        Optics { fx: f, fy: f, cx: W / 2.0, cy }
    }
    pub fn k(&self) -> M3 {
        [[self.fx, 0.0, self.cx], [0.0, self.fy, self.cy], [0.0, 0.0, 1.0]]
    }
}

/// Angles in degrees.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    pub pitch: f64,
    pub yaw: f64,
    pub roll: f64,
    pub trim_pitch: f64,
    pub trim_roll: f64,
}

impl Pose {
    pub fn new(pitch: f64, yaw: f64, roll: f64) -> Pose {
        Pose { pitch, yaw, roll, trim_pitch: 0.0, trim_roll: 0.0 }
    }
    pub fn rotation(&self) -> M3 {
        let world = mul(&r_yaw(self.yaw), &mul(&r_pitch(self.pitch), &r_roll(self.roll)));
        let trim = mul(&r_pitch(self.trim_pitch), &r_roll(self.trim_roll));
        mul(&world, &trim)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GeoError {
    BehindProjector,
    NoSolution,
    Singular,
    Invalid(String),
}

impl std::fmt::Display for GeoError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            GeoError::BehindProjector => write!(f, "a panel corner ray misses the wall (angle too large)"),
            GeoError::NoSolution => write!(f, "no inscribed rectangle found"),
            GeoError::Singular => write!(f, "singular camera matrix"),
            GeoError::Invalid(s) => write!(f, "invalid quad: {s}"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Model {
    pub hpw: M3,
    pub hwp: M3,
}

impl Model {
    pub fn new(o: &Optics, p: &Pose) -> Result<Model, GeoError> {
        let k = o.k();
        let kinv = inv3(&k).ok_or(GeoError::Singular)?;
        let r = p.rotation();
        Ok(Model { hpw: mul(&r, &kinv), hwp: mul(&k, &transpose(&r)) })
    }
    /// Panel pixel (v down) -> wall point (Y down). None if the ray misses the wall.
    pub fn to_wall(&self, p: Pt) -> Option<Pt> {
        let v = mv(&self.hpw, [p.0, p.1, 1.0]);
        if v[2] <= 1e-9 || !v[2].is_finite() {
            return None;
        }
        Some((v[0] / v[2], v[1] / v[2]))
    }
    /// Wall point -> panel pixel (v down).
    pub fn to_panel(&self, p: Pt) -> Option<Pt> {
        let v = mv(&self.hwp, [p.0, p.1, 1.0]);
        if v[2] <= 1e-12 || !v[2].is_finite() {
            return None;
        }
        Some((v[0] / v[2], v[1] / v[2]))
    }
    pub fn quad_to_wall(&self, q: &Quad) -> Option<Quad> {
        Some([self.to_wall(q[0])?, self.to_wall(q[1])?, self.to_wall(q[2])?, self.to_wall(q[3])?])
    }
}

/// TL,TR,BL,BR -> cyclic TL,TR,BR,BL.
pub fn cyclic(q: &Quad) -> [Pt; 4] {
    [q[0], q[1], q[3], q[2]]
}

/// Axis-aligned rectangle on the wall: centre (x0,y0), height h, width aspect*h.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WallRect {
    pub x0: f64,
    pub y0: f64,
    pub h: f64,
    pub aspect: f64,
}

impl WallRect {
    /// TL, TR, BL, BR with wall Y down.
    pub fn corners(&self) -> Quad {
        let (hw, hh) = (self.aspect * self.h / 2.0, self.h / 2.0);
        [
            (self.x0 - hw, self.y0 - hh),
            (self.x0 + hw, self.y0 - hh),
            (self.x0 - hw, self.y0 + hh),
            (self.x0 + hw, self.y0 + hh),
        ]
    }
    pub fn scaled(&self, s: f64) -> WallRect {
        WallRect { h: self.h * s, ..*self }
    }
}

/// Inward half-planes n.p <= b of a convex polygon (cyclic order), unit normals.
fn halfplanes(poly: &[Pt; 4]) -> [(f64, f64, f64); 4] {
    let cx = poly.iter().map(|p| p.0).sum::<f64>() / 4.0;
    let cy = poly.iter().map(|p| p.1).sum::<f64>() / 4.0;
    let mut out = [(0.0, 0.0, 0.0); 4];
    for i in 0..4 {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % 4];
        let (mut nx, mut ny) = (y2 - y1, -(x2 - x1));
        let len = nx.hypot(ny);
        if len > 0.0 {
            nx /= len;
            ny /= len;
        }
        let mut b = nx * x1 + ny * y1;
        if nx * cx + ny * cy > b {
            nx = -nx;
            ny = -ny;
            b = -b;
        }
        out[i] = (nx, ny, b);
    }
    out
}

fn solve3(r: [[f64; 4]; 3]) -> Option<V3> {
    let m: M3 = [[r[0][0], r[0][1], r[0][2]], [r[1][0], r[1][1], r[1][2]], [r[2][0], r[2][1], r[2][2]]];
    let d = det3(&m);
    if d.abs() < 1e-12 {
        return None;
    }
    let inv = inv3(&m)?;
    let x = mv(&inv, [r[0][3], r[1][3], r[2][3]]);
    if x.iter().all(|v| v.is_finite()) {
        Some(x)
    } else {
        None
    }
}

/// Largest axis-aligned rectangle of the given aspect inside the convex polygon (exact LP by
/// vertex enumeration, design §2.3) followed by the review-G1 tie-break: with h fixed to
/// (1-1e-3)*h*, the centre is the feasible point closest to the polygon centroid.
///
/// The 1e-3 slack is deliberate: the optimum is nearly tied over a wide range of poses (roll),
/// and a 1e-6 slack only resolved exact ties, so sensor noise or a 0.05 deg yaw step moved the
/// picture ~35 px sideways. 1e-3 keeps the centre within ~2 px and costs 0.1% of the size.
pub fn inscribed_rect(poly: &[Pt; 4], aspect: f64) -> Option<WallRect> {
    inscribed_rect_slack(poly, aspect, TIE_SLACK)
}

fn inscribed_rect_slack(poly: &[Pt; 4], aspect: f64, slack: f64) -> Option<WallRect> {
    let hp = halfplanes(poly);
    let scale = poly.iter().map(|p| p.0.abs().max(p.1.abs())).fold(1e-6, f64::max);
    let tol = 1e-9 * scale;
    let mut cons: Vec<[f64; 4]> = Vec::with_capacity(16);
    for &(nx, ny, b) in &hp {
        for &(sx, sy) in &[(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            cons.push([nx, ny, nx * sx * aspect / 2.0 + ny * sy / 2.0, b]);
        }
    }
    let feasible = |x: &V3| cons.iter().all(|c| c[0] * x[0] + c[1] * x[1] + c[2] * x[2] <= c[3] + tol);
    let mut best_h = f64::NEG_INFINITY;
    let n = cons.len();
    for i in 0..n {
        for j in (i + 1)..n {
            for k in (j + 1)..n {
                if let Some(x) = solve3([cons[i], cons[j], cons[k]]) {
                    if x[2] > 0.0 && x[2] > best_h && feasible(&x) {
                        best_h = x[2];
                    }
                }
            }
        }
    }
    if !best_h.is_finite() || best_h <= 0.0 {
        return None;
    }
    // Stage 2: deterministic centre (see doc comment for the slack).
    let hf = best_h * (1.0 - slack);
    let lines: Vec<(f64, f64, f64)> = cons.iter().map(|c| (c[0], c[1], c[3] - c[2] * hf)).collect();
    let ok2 = |p: Pt| lines.iter().all(|&(a, b, c)| a * p.0 + b * p.1 <= c + tol);
    let target = (
        poly.iter().map(|p| p.0).sum::<f64>() / 4.0,
        poly.iter().map(|p| p.1).sum::<f64>() / 4.0,
    );
    let mut best: Option<(f64, Pt)> = None;
    let mut consider = |p: Pt| {
        if p.0.is_finite() && p.1.is_finite() && ok2(p) {
            let d = (p.0 - target.0).hypot(p.1 - target.1);
            if best.map_or(true, |(bd, _)| d < bd - 1e-15) {
                best = Some((d, p));
            }
        }
    };
    consider(target);
    for &(a, b, c) in &lines {
        let nn = a * a + b * b;
        if nn > 0.0 {
            let t = (a * target.0 + b * target.1 - c) / nn;
            consider((target.0 - t * a, target.1 - t * b));
        }
    }
    for i in 0..lines.len() {
        for j in (i + 1)..lines.len() {
            let (a1, b1, c1) = lines[i];
            let (a2, b2, c2) = lines[j];
            let d = a1 * b2 - a2 * b1;
            if d.abs() > 1e-12 {
                consider(((c1 * b2 - c2 * b1) / d, (a1 * c2 - a2 * c1) / d));
            }
        }
    }
    let (_, c) = best?;
    Some(WallRect { x0: c.0, y0: c.1, h: hf, aspect })
}

#[derive(Clone, Copy, Debug)]
pub struct Solution {
    /// Destination quad, logical panel pixels, v down.
    pub panel: Quad,
    /// Same, GL convention (y up, origin bottom-left).
    pub gl: Quad,
    pub rect: WallRect,
    /// Wall image of the full panel.
    pub wall_panel: Quad,
    pub model: Model,
}

/// Compute the pre-warp quad so that the wall image is the largest inscribed 16:9 rectangle
/// (times `scale`, review G6 default 0.98, shrunk about its centre).
pub fn solve(o: &Optics, p: &Pose, aspect: f64, scale: f64) -> Result<Solution, GeoError> {
    solve_slack(o, p, aspect, scale, TIE_SLACK)
}

fn solve_slack(o: &Optics, p: &Pose, aspect: f64, scale: f64, slack: f64) -> Result<Solution, GeoError> {
    let model = Model::new(o, p)?;
    let wall_panel = model.quad_to_wall(&PANEL).ok_or(GeoError::BehindProjector)?;
    let poly = cyclic(&wall_panel);
    if !crate::quad::is_convex_cyclic(&poly) {
        return Err(GeoError::Invalid("wall image of the panel is not convex".into()));
    }
    // `scale` is relative to the true maximum h*; the tie-break rectangle (h* (1 - TIE_SLACK)) is
    // the largest one allowed at the chosen centre, so scale only matters below 1 - TIE_SLACK.
    let r = inscribed_rect_slack(&poly, aspect, slack).ok_or(GeoError::NoSolution)?;
    let rect = WallRect { h: (r.h / (1.0 - slack) * scale).min(r.h), ..r };
    let wc = rect.corners();
    let mut panel = [(0.0, 0.0); 4];
    for i in 0..4 {
        panel[i] = model.to_panel(wc[i]).ok_or(GeoError::BehindProjector)?;
    }
    Ok(Solution { panel, gl: to_gl(&panel), rect, wall_panel, model })
}

/// v-down panel -> GL (y up). Self-inverse.
pub fn to_gl(q: &Quad) -> Quad {
    let mut r = *q;
    for p in r.iter_mut() {
        p.1 = H - p.1;
    }
    r
}

fn dist(a: Pt, b: Pt) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Forward check (design §2.4, review G3: a unit/rounding check, not physical proof).
#[derive(Clone, Copy, Debug)]
pub struct Forward {
    pub aspect: f64,
    pub top_bottom: f64,
    pub left_right: f64,
    /// |dY| of the top/bottom edge relative to the height (0 = horizontal).
    pub skew: f64,
    /// diagonal TL-BR / diagonal TR-BL (equal diagonals + equal opposite sides = rectangle).
    pub diag: f64,
    /// |dX| of the left/right edge relative to the width (0 = vertical sides, no shear).
    pub shear: f64,
}

impl Forward {
    pub fn passes(&self, aspect: f64, tol: f64) -> bool {
        (self.aspect / aspect - 1.0).abs() <= tol
            && (self.top_bottom - 1.0).abs() <= tol
            && (self.left_right - 1.0).abs() <= tol
            && self.skew <= tol
            && (self.diag - 1.0).abs() <= tol
            && self.shear <= tol
    }
}

pub fn wall_metrics(w: &Quad) -> Forward {
    let top = dist(w[0], w[1]);
    let bottom = dist(w[2], w[3]);
    let left = dist(w[0], w[2]);
    let right = dist(w[1], w[3]);
    Forward {
        aspect: (top + bottom) / (left + right),
        top_bottom: top / bottom,
        left_right: left / right,
        skew: ((w[1].1 - w[0].1).abs().max((w[3].1 - w[2].1).abs())) / ((left + right) / 2.0),
        diag: dist(w[0], w[3]) / dist(w[1], w[2]),
        shear: ((w[0].0 - w[2].0).abs().max((w[1].0 - w[3].0).abs())) / ((top + bottom) / 2.0),
    }
}

/// Re-project a (v-down, logical) panel quad through the model.
pub fn forward_check(model: &Model, panel: &Quad) -> Option<Forward> {
    Some(wall_metrics(&model.quad_to_wall(panel)?))
}

/// Largest relative deviation of a forward check from a perfect `aspect` rectangle.
pub fn forward_error(f: &Forward, aspect: f64) -> f64 {
    (f.aspect / aspect - 1.0)
        .abs()
        .max((f.top_bottom - 1.0).abs())
        .max((f.left_right - 1.0).abs())
        .max(f.skew)
        .max((f.diag - 1.0).abs())
        .max(f.shear)
}

/// Whole-pixel version of a (v-down) panel quad: of the 2^8 floor/ceil choices inside the panel,
/// the one whose wall image is closest to a perfect rectangle (plain rounding can cost 0.3% in
/// steep poses). Deterministic: ties keep the first mask.
pub fn round_best(model: &Model, panel: &Quad, aspect: f64) -> Quad {
    let mut best = (f64::INFINITY, crate::quad::round_clamp(panel));
    for mask in 0u32..256 {
        let mut q = *panel;
        for (i, p) in q.iter_mut().enumerate() {
            let fx = if mask >> (2 * i) & 1 == 1 { p.0.ceil() } else { p.0.floor() };
            let fy = if mask >> (2 * i + 1) & 1 == 1 { p.1.ceil() } else { p.1.floor() };
            *p = (fx.clamp(0.0, W), fy.clamp(0.0, H));
        }
        if let Some(f) = forward_check(model, &q) {
            let e = forward_error(&f, aspect);
            if e < best.0 {
                best = (e, q);
            }
        }
    }
    best.1
}

/// Tape measurements of the projected image (any unit). Heights of the bottom corners from the
/// floor are optional; without them roll is held fixed.
#[derive(Clone, Copy, Debug)]
pub struct Measure {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
    pub bl_height: Option<f64>,
    pub br_height: Option<f64>,
}

fn residuals(o: &Optics, pose: &Pose, panel: &Quad, m: &Measure) -> Option<Vec<f64>> {
    let model = Model::new(o, pose).ok()?;
    let w = model.quad_to_wall(panel)?;
    let mut r = vec![
        dist(w[0], w[1]) / dist(w[2], w[3]) - m.top / m.bottom,
        dist(w[0], w[2]) / dist(w[1], w[3]) - m.left / m.right,
    ];
    if let (Some(bl), Some(br)) = (m.bl_height, m.br_height) {
        // wall Y is down, heights are up.
        let pred = (w[3].1 - w[2].1) / (w[3].0 - w[2].0);
        r.push(pred - (bl - br) / m.bottom);
    }
    Some(r)
}

/// Review G7: solve trim_pitch, yaw and trim_roll JOINTLY (Gauss-Newton, numeric Jacobian) so the
/// model reproduces the measured edge ratios of the quad that was actually applied.
/// Returns the corrected pose (sensor pitch/roll unchanged; trims and yaw updated).
pub fn fit_trims(o: &Optics, used: &Pose, panel_applied: &Quad, m: &Measure) -> Result<Pose, String> {
    let with_roll = m.bl_height.is_some() && m.br_height.is_some();
    let nvar = if with_roll { 3 } else { 2 };
    let set = |base: &Pose, x: &[f64]| -> Pose {
        let mut p = *base;
        p.trim_pitch = x[0];
        p.yaw = x[1];
        if x.len() > 2 {
            p.trim_roll = x[2];
        }
        p
    };
    let mut x: Vec<f64> = vec![used.trim_pitch, used.yaw, used.trim_roll];
    x.truncate(nvar);
    for _ in 0..30 {
        let p = set(used, &x);
        let r = residuals(o, &p, panel_applied, m).ok_or("model failed")?;
        let err: f64 = r.iter().map(|v| v * v).sum();
        if err < 1e-16 {
            break;
        }
        let eps = 1e-4;
        let mut jac = vec![vec![0.0; nvar]; r.len()];
        for k in 0..nvar {
            let mut xp = x.clone();
            xp[k] += eps;
            let rp = residuals(o, &set(used, &xp), panel_applied, m).ok_or("model failed")?;
            for i in 0..r.len() {
                jac[i][k] = (rp[i] - r[i]) / eps;
            }
        }
        // normal equations (square system: 2x2 or 3x3)
        let mut a = [[0.0f64; 3]; 3];
        let mut g = [0.0f64; 3];
        for k in 0..nvar {
            for l in 0..nvar {
                a[k][l] = (0..r.len()).map(|i| jac[i][k] * jac[i][l]).sum();
            }
            g[k] = (0..r.len()).map(|i| jac[i][k] * r[i]).sum();
            a[k][k] *= 1.0 + 1e-9;
        }
        if nvar == 2 {
            a[2][2] = 1.0;
        }
        let ai = inv3(&a).ok_or("singular jacobian")?;
        let dx = mv(&ai, g);
        let mut step = 1.0;
        let mut improved = false;
        for _ in 0..10 {
            let xn: Vec<f64> = (0..nvar).map(|k| x[k] - step * dx[k]).collect();
            if let Some(rn) = residuals(o, &set(used, &xn), panel_applied, m) {
                if rn.iter().map(|v| v * v).sum::<f64>() < err {
                    x = xn;
                    improved = true;
                    break;
                }
            }
            step /= 2.0;
        }
        if !improved {
            break;
        }
    }
    let p = set(used, &x);
    if p.trim_pitch.abs() > 10.0 || p.yaw.abs() > 30.0 || p.trim_roll.abs() > 10.0 {
        return Err(format!(
            "fit diverged (trim_pitch {:.2}, yaw {:.2}, trim_roll {:.2}); re-measure",
            p.trim_pitch, p.yaw, p.trim_roll
        ));
    }
    Ok(p)
}

/// Solve the n x n system a * x = b (Gaussian elimination, partial pivoting).
pub fn solve_linear(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for c in 0..n {
        let p = (c..n).max_by(|&i, &j| a[i][c].abs().partial_cmp(&a[j][c].abs()).unwrap_or(std::cmp::Ordering::Equal))?;
        if a[p][c].abs() < 1e-300 || !a[p][c].is_finite() {
            return None;
        }
        a.swap(c, p);
        b.swap(c, p);
        for r in 0..n {
            if r != c {
                let f = a[r][c] / a[c][c];
                if f != 0.0 {
                    for k in c..n {
                        a[r][k] -= f * a[c][k];
                    }
                    b[r] -= f * b[c];
                }
            }
        }
    }
    let x: Vec<f64> = (0..n).map(|i| b[i] / a[i][i]).collect();
    if x.iter().all(|v| v.is_finite()) {
        Some(x)
    } else {
        None
    }
}

/// Homography (h33 = 1) mapping the 4 points `src` onto `dst`.
pub fn homography_from_points(src: &Quad, dst: &Quad) -> Option<M3> {
    let mut a = Vec::with_capacity(8);
    let mut b = Vec::with_capacity(8);
    for i in 0..4 {
        let ((x, y), (u, v)) = (src[i], dst[i]);
        a.push(vec![x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y]);
        b.push(u);
        a.push(vec![0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y]);
        b.push(v);
    }
    let h = solve_linear(a, b)?;
    Some([[h[0], h[1], h[2]], [h[3], h[4], h[5]], [h[6], h[7], 1.0]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f_test() -> f64 {
        1.456 * W
    }

    fn close(a: Pt, b: Pt, tol: f64) -> bool {
        (a.0 - b.0).abs() <= tol && (a.1 - b.1).abs() <= tol
    }

    /// GL corners of the stage-1 maximum (tie slack ~0, as in ksmodel / the design vectors).
    fn full_gl(o: &Optics, p: &Pose) -> Quad {
        solve_slack(o, p, ASPECT, 1.0, 1e-12).unwrap().gl
    }

    #[test]
    fn identity_when_level_is_full_panel() {
        let o = Optics::with_focal(f_test(), 360.0);
        let s = solve(&o, &Pose::default(), ASPECT, 1.0).unwrap();
        // GL corners: TL=(0,720) TR=(1280,720) BL=(0,0) BR=(1280,0)
        let gl = full_gl(&o, &Pose::default());
        for i in 0..4 {
            assert!(close(gl[i], to_gl(&PANEL)[i], 1e-3), "{gl:?}");
        }
        // scale 1.0 is capped at the tie-break rectangle: at most 0.1% smaller, still centred
        for i in 0..4 {
            assert!(close(s.panel[i], PANEL[i], 0.7), "{:?}", s.panel);
        }
        // lens offset does not matter when level
        let o2 = Optics::with_focal(f_test(), 720.0);
        let g2 = full_gl(&o2, &Pose::default());
        assert!(close(g2[0], (0.0, 720.0), 1e-3) && close(g2[3], (W, 0.0), 1e-3));
    }

    #[test]
    fn default_scale_is_relative_to_the_true_maximum() {
        let o = Optics::with_focal(f_test(), 360.0);
        let s = solve(&o, &Pose::default(), ASPECT, 0.98).unwrap();
        assert!(close(s.gl[0], (12.8, 712.8), 1e-6) && close(s.gl[3], (1267.2, 7.2), 1e-6), "{:?}", s.gl);
    }

    #[test]
    fn design_test_vectors() {
        // design §2.6 (f = 1863.7, GL output, TL|TR|BL|BR), all four incl. the roll case (review 7d)
        let cases: [(f64, f64, f64, f64, [Pt; 4]); 4] = [
            (10.0, 0.0, 0.0, 720.0, [(40.2, 720.0), (1239.8, 720.0), (0.0, 59.2), (1280.0, 59.2)]),
            (10.0, 0.0, 0.0, 360.0, [(40.2, 720.0), (1239.8, 720.0), (0.0, 35.1), (1280.0, 35.1)]),
            (15.0, 0.0, 2.0, 720.0, [(36.1, 679.4), (1199.7, 720.0), (0.0, 51.9), (1280.0, 96.6)]),
            (-8.0, 5.0, 0.0, 720.0, [(30.6, 720.0), (1280.0, 694.1), (62.0, 0.0), (1248.8, 14.1)]),
        ];
        for (p, y, r, cy, exp) in cases.iter() {
            let o = Optics::with_focal(f_test(), *cy);
            let gl = full_gl(&o, &Pose::new(*p, *y, *r));
            for i in 0..4 {
                assert!(close(gl[i], exp[i], 0.11), "case {p},{y},{r},{cy}: {gl:?}");
            }
        }
    }

    #[test]
    fn pitch_up_makes_top_narrower_in_panel() {
        // nose up: wall image is wider at the top, so the pre-warp narrows the top.
        let o = Optics::with_focal(f_test(), 720.0);
        let s = solve(&o, &Pose::new(10.0, 0.0, 0.0), ASPECT, 1.0).unwrap();
        let top = s.panel[1].0 - s.panel[0].0;
        let bottom = s.panel[3].0 - s.panel[2].0;
        assert!(top < bottom - 50.0, "top {top} bottom {bottom}");
        // nose down: the opposite
        let s = solve(&o, &Pose::new(-10.0, 0.0, 0.0), ASPECT, 1.0).unwrap();
        let top = s.panel[1].0 - s.panel[0].0;
        let bottom = s.panel[3].0 - s.panel[2].0;
        assert!(top > bottom + 50.0, "top {top} bottom {bottom}");
        // symmetric left/right when only pitched
        assert!((s.panel[0].0 - (W - s.panel[1].0)).abs() < 1e-6);
    }

    #[test]
    fn vendor_pitch_minus2_regression() {
        // live device: vendor pitch -2 (40-43 deg diag, centred) gave 47,693|1232,693|55,31|1225,31
        // top width 1185 vs bottom 1170 -> ratio ~1.0128 (top wider for nose down).
        let o = Optics::new(40.0, FovKind::Diag, 360.0, 1.0);
        let s = solve(&o, &Pose::new(-2.0, 0.0, 0.0), ASPECT, 1.0).unwrap();
        let r = (s.gl[1].0 - s.gl[0].0) / (s.gl[3].0 - s.gl[2].0);
        assert!((r - 1185.0 / 1170.0).abs() < 0.004, "ratio {r}");
    }

    #[test]
    fn yaw_right_shrinks_right_edge() {
        // nose right: the right side of the wall image is farther and taller, so the pre-warp
        // makes the right edge shorter in the panel.
        let o = Optics::with_focal(f_test(), 360.0);
        let s = solve(&o, &Pose::new(0.0, 8.0, 0.0), ASPECT, 1.0).unwrap();
        let left = s.panel[2].1 - s.panel[0].1;
        let right = s.panel[3].1 - s.panel[1].1;
        assert!(right < left - 20.0, "left {left} right {right}");
    }

    #[test]
    fn roll_counter_rotates() {
        // right side down: wall image rotated clockwise (Y down) -> pre-warp rotates the other way:
        // in v-down panel the right corners move UP (smaller v) relative to the left ones.
        let o = Optics::with_focal(f_test(), 360.0);
        let s = solve(&o, &Pose::new(0.0, 0.0, 3.0), ASPECT, 1.0).unwrap();
        assert!(s.panel[1].1 < s.panel[0].1 - 10.0, "{:?}", s.panel);
        assert!(s.panel[3].1 < s.panel[2].1 - 10.0, "{:?}", s.panel);
        // the wall result is a level rectangle
        let fw = forward_check(&s.model, &s.panel).unwrap();
        assert!(fw.passes(ASPECT, 1e-6), "{fw:?}");
    }

    #[test]
    fn result_is_rectangle_on_wall_for_many_poses() {
        for &cy in &[360.0, 540.0, 720.0, 800.0] {
            for &p in &[-20.0, -8.0, 0.0, 5.0, 15.0, 25.0] {
                for &y in &[-15.0, 0.0, 10.0] {
                    for &r in &[-4.0, 0.0, 2.5] {
                        let o = Optics::new(43.0, FovKind::Diag, cy, 1.0);
                        let pose = Pose { pitch: p, yaw: y, roll: r, trim_pitch: 0.4, trim_roll: -0.3 };
                        let s = solve(&o, &pose, ASPECT, 0.98).unwrap();
                        let fw = forward_check(&s.model, &s.panel).unwrap();
                        assert!(fw.passes(ASPECT, 1e-6), "pose {pose:?} cy {cy}: {fw:?}");
                        // inside the panel and convex
                        for c in &s.panel {
                            assert!(c.0 >= -1e-6 && c.0 <= W + 1e-6 && c.1 >= -1e-6 && c.1 <= H + 1e-6);
                        }
                        assert!(crate::quad::is_convex(&s.gl));
                        // whole-pixel corners still pass the 0.3% forward check
                        let rounded = round_best(&s.model, &s.panel, ASPECT);
                        let fr = forward_check(&s.model, &rounded).unwrap();
                        assert!(fr.passes(ASPECT, 0.003), "rounded pose {pose:?} cy {cy} {fr:?} panel {:?}", s.panel);
                    }
                }
            }
        }
    }

    #[test]
    fn inscribed_rect_is_maximal_and_inside() {
        let o = Optics::with_focal(f_test(), 720.0);
        let s = solve(&o, &Pose::new(15.0, 0.0, 2.0), ASPECT, 1.0).unwrap();
        let poly = cyclic(&s.wall_panel);
        let hp = halfplanes(&poly);
        for c in s.rect.corners() {
            for &(nx, ny, b) in &hp {
                assert!(nx * c.0 + ny * c.1 <= b + 1e-9);
            }
        }
        // 0.5% larger rectangle at the same centre must leave the quad
        let big = s.rect.scaled(1.005).corners();
        let outside = big.iter().any(|c| hp.iter().any(|&(nx, ny, b)| nx * c.0 + ny * c.1 > b + 1e-12));
        assert!(outside);
    }

    #[test]
    fn tie_break_is_deterministic_and_centred() {
        // roll creates a family of optimal centres; the chosen one must be stable under tiny
        // perturbations (no jumping between applies).
        let o = Optics::with_focal(f_test(), 360.0);
        let a = solve(&o, &Pose::new(0.0, 0.0, 3.0), ASPECT, 1.0).unwrap();
        let b = solve(&o, &Pose::new(0.0, 0.0, 3.0001), ASPECT, 1.0).unwrap();
        for i in 0..4 {
            assert!(close(a.panel[i], b.panel[i], 0.05), "{:?} vs {:?}", a.panel, b.panel);
        }
    }

    #[test]
    fn tie_break_centre_does_not_jump() {
        // review finding 1: at roll 3 deg the optimum is nearly tied over a wide range of centres;
        // noise-sized pitch/yaw changes must not move the picture sideways.
        let o = Optics::with_focal(f_test(), 360.0);
        let cx = |p: f64, y: f64| {
            let s = solve(&o, &Pose::new(p, y, 3.0), ASPECT, 1.0).unwrap();
            s.panel.iter().map(|q| q.0).sum::<f64>() / 4.0
        };
        let base = cx(0.0, 0.0);
        for &dp in &[0.0, 0.1, -0.3] {
            for &dy in &[0.0, 0.05, -0.05] {
                let c = cx(dp, dy);
                assert!((c - base).abs() < 3.0, "pitch {dp} yaw {dy}: centre x {c:.1} vs {base:.1}");
            }
        }
    }

    #[test]
    fn forward_check_rejects_shear() {
        // review finding 6: a parallelogram with equal opposite sides passed the old check.
        let (w, h) = (1280.0, 720.0);
        let sh = h * 4f64.to_radians().tan();
        let para: Quad = [(sh, 0.0), (w + sh, 0.0), (0.0, h), (w, h)];
        let f = wall_metrics(&para);
        assert!(f.shear > 0.03 && !f.passes(f.aspect, 0.003), "{f:?}");
        let rect: Quad = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)];
        assert!(wall_metrics(&rect).passes(ASPECT, 1e-9));
    }

    #[test]
    fn independent_ray_trace_sees_a_rectangle() {
        // review finding 7a: physical body built with Rodrigues rotations, rays hit Z = 2.5.
        use crate::testsupport::{rect_quality, trace_quad, Body};
        for &cy in &[360.0, 720.0] {
            for &(p, y, r, tp, tr) in &[
                (10.0, 0.0, 0.0, 0.0, 0.0),
                (15.0, 0.0, 2.0, 0.0, 0.0),
                (-8.0, 5.0, 0.0, 0.0, 0.0),
                (20.0, -12.0, -3.5, 0.7, -0.4),
                (-15.0, 9.0, 4.0, -0.5, 0.6),
            ] {
                let o = Optics::new(43.0, FovKind::Diag, cy, 1.0);
                let pose = Pose { pitch: p, yaw: y, roll: r, trim_pitch: tp, trim_roll: tr };
                let s = solve(&o, &pose, ASPECT, 0.98).unwrap();
                let body = Body::chassis(p, y, r).with_trims(tp, tr);
                let w = trace_quad(&o, &body, &s.panel, 2.5).unwrap();
                let (ang, tilt, aspect) = rect_quality(&w);
                assert!(ang < 0.01 && tilt < 0.01, "pose {pose:?} cy {cy}: angle err {ang} tilt {tilt}");
                assert!((aspect / ASPECT - 1.0).abs() < 1e-6, "aspect {aspect}");
            }
        }
    }

    #[test]
    fn content_is_scaled_not_distorted() {
        // review finding 7b: compositor warp (full panel -> destination quad) composed with the
        // physical projection must be a pure scale + translation with sx = sy.
        use crate::testsupport::{trace_quad, Body};
        let o = Optics::new(43.0, FovKind::Diag, 720.0, 1.0);
        for &(p, y, r) in &[(12.0, 0.0, 0.0), (-6.0, 7.0, 2.0), (18.0, -10.0, -3.0)] {
            let s = solve(&o, &Pose::new(p, y, r), ASPECT, 0.98).unwrap();
            let warp = homography_from_points(&PANEL, &s.panel).unwrap();
            let wall = trace_quad(&o, &Body::chassis(p, y, r), &PANEL, 2.5).unwrap();
            let proj = homography_from_points(&PANEL, &wall).unwrap();
            let h = mul(&proj, &warp);
            let n = |v: f64| v / h[2][2];
            let (h11, h12, h21, h22, h31, h32) = (n(h[0][0]), n(h[0][1]), n(h[1][0]), n(h[1][1]), n(h[2][0]), n(h[2][1]));
            assert!((h31 * W).abs() < 1e-9 && (h32 * H).abs() < 1e-9, "perspective left: {h:?}");
            assert!((h12 / h11).abs() < 1e-9 && (h21 / h22).abs() < 1e-9, "shear/rotation left: {h:?}");
            assert!((h22 / h11 - 1.0).abs() < 1e-9, "sx != sy: {h:?}");
        }
    }

    #[test]
    fn fov_conversions() {
        let f = focal_from_fov(43.0, FovKind::Diag);
        assert!((f - 1863.9).abs() < 1.0, "{f}");
        assert!((fov_from_focal(f, FovKind::Diag) - 43.0).abs() < 1e-9);
        let fh = focal_from_fov(40.0, FovKind::Horiz);
        assert!((fov_from_focal(fh, FovKind::Horiz) - 40.0).abs() < 1e-9);
    }

    #[test]
    fn fit_recovers_trims_and_yaw() {
        let o = Optics::with_focal(f_test(), 720.0);
        let truth = Pose { pitch: 8.0, yaw: 4.0, roll: 1.0, trim_pitch: 0.7, trim_roll: -0.5 };
        let used = Pose { pitch: 8.0, yaw: 0.0, roll: 1.0, trim_pitch: 0.0, trim_roll: 0.0 };
        let applied = solve(&o, &used, ASPECT, 0.98).unwrap().panel;
        let wm = Model::new(&o, &truth).unwrap().quad_to_wall(&applied).unwrap();
        // tape: heights up = -Y (any offset)
        let m = Measure {
            top: dist(wm[0], wm[1]),
            bottom: dist(wm[2], wm[3]),
            left: dist(wm[0], wm[2]),
            right: dist(wm[1], wm[3]),
            bl_height: Some(10.0 - wm[2].1),
            br_height: Some(10.0 - wm[3].1),
        };
        let fit = fit_trims(&o, &used, &applied, &m).unwrap();
        assert!((fit.trim_pitch - 0.7).abs() < 0.02, "{fit:?}");
        assert!((fit.yaw - 4.0).abs() < 0.05, "{fit:?}");
        assert!((fit.trim_roll + 0.5).abs() < 0.05, "{fit:?}");
        // after re-solving with the fitted pose, the TRUE wall image is a rectangle
        let s2 = solve(&o, &fit, ASPECT, 0.98).unwrap();
        let fw = forward_check(&Model::new(&o, &truth).unwrap(), &s2.panel).unwrap();
        assert!(fw.passes(ASPECT, 0.002), "{fw:?}");
    }
}
