//! Test-only physical simulator, deliberately independent of `geometry::Model` / `Pose::rotation`
//! (review finding 7): the projector body is built from physical steps with Rodrigues rotations
//! and the wall image is found by intersecting rays with the plane Z = D.
use crate::geometry::{Optics, Pt, Quad, V3};

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Right-handed rotation of `v` about the unit axis `k` by `deg`.
pub fn rodrigues(v: V3, k: V3, deg: f64) -> V3 {
    let (s, c) = deg.to_radians().sin_cos();
    add(add(scale(v, c), scale(cross(k, v), s)), scale(k, dot(k, v) * (1.0 - c)))
}

/// Projector body axes in world coordinates (world: X right, Y down, Z towards the wall).
#[derive(Clone, Copy, Debug)]
pub struct Body {
    pub x: V3,
    pub y: V3,
    pub z: V3,
}

impl Body {
    pub fn level() -> Body {
        Body { x: [1.0, 0.0, 0.0], y: [0.0, 1.0, 0.0], z: [0.0, 0.0, 1.0] }
    }
    /// Rotate the whole body about a world axis.
    pub fn turn(&self, axis: V3, deg: f64) -> Body {
        Body { x: rodrigues(self.x, axis, deg), y: rodrigues(self.y, axis, deg), z: rodrigues(self.z, axis, deg) }
    }
    /// Physical steps: turn right (yaw) about the vertical, raise the nose about the body's
    /// lateral axis, lower the right side about the optical axis.
    pub fn chassis(pitch: f64, yaw: f64, roll: f64) -> Body {
        let b = Body::level().turn([0.0, 1.0, 0.0], yaw);
        let b = b.turn(b.x, pitch);
        b.turn(b.z, roll)
    }
    /// Optics = chassis followed by the fixed chassis->optics offset (nose then roll about the
    /// body's own axes).
    pub fn with_trims(&self, trim_pitch: f64, trim_roll: f64) -> Body {
        let b = self.turn(self.x, trim_pitch);
        b.turn(b.z, trim_roll)
    }
    /// Gravity (world +Y) expressed in body coordinates.
    pub fn gravity_in_body(&self) -> V3 {
        [self.x[1], self.y[1], self.z[1]]
    }
}

/// Wall point (wall at Z = d) hit by panel pixel `p` (v down).
pub fn trace(o: &Optics, b: &Body, p: Pt, d: f64) -> Option<Pt> {
    let (dx, dy) = ((p.0 - o.cx) / o.fx, (p.1 - o.cy) / o.fy);
    let dir = add(add(scale(b.x, dx), scale(b.y, dy)), b.z);
    if dir[2] <= 1e-9 {
        return None;
    }
    let t = d / dir[2];
    Some((t * dir[0], t * dir[1]))
}

pub fn trace_quad(o: &Optics, b: &Body, q: &Quad, d: f64) -> Option<Quad> {
    Some([trace(o, b, q[0], d)?, trace(o, b, q[1], d)?, trace(o, b, q[2], d)?, trace(o, b, q[3], d)?])
}

/// Rectangle quality of a wall quad (TL,TR,BL,BR, Y down):
/// (max |corner angle - 90| deg, max edge tilt from the X/Y axes in deg, aspect width/height).
pub fn rect_quality(w: &Quad) -> (f64, f64, f64) {
    let cyc = [w[0], w[1], w[3], w[2]];
    let mut ang: f64 = 0.0;
    for i in 0..4 {
        let (p0, p1, p2) = (cyc[(i + 3) % 4], cyc[i], cyc[(i + 1) % 4]);
        let (a, b) = ((p0.0 - p1.0, p0.1 - p1.1), (p2.0 - p1.0, p2.1 - p1.1));
        let cos = (a.0 * b.0 + a.1 * b.1) / (a.0.hypot(a.1) * b.0.hypot(b.1));
        ang = ang.max((cos.acos().to_degrees() - 90.0).abs());
    }
    let tilt_h = |a: Pt, b: Pt| ((b.1 - a.1).atan2(b.0 - a.0)).to_degrees().abs();
    let tilt_v = |a: Pt, b: Pt| ((b.0 - a.0).atan2(b.1 - a.1)).to_degrees().abs();
    let tilt = tilt_h(w[0], w[1]).max(tilt_h(w[2], w[3])).max(tilt_v(w[0], w[2])).max(tilt_v(w[1], w[3]));
    let d = |a: Pt, b: Pt| (a.0 - b.0).hypot(a.1 - b.1);
    let aspect = (d(w[0], w[1]) + d(w[2], w[3])) / (d(w[0], w[2]) + d(w[1], w[3]));
    (ang, tilt, aspect)
}
