//! Sensor frame -> projector frame, pitch/roll.
//! Review #1: an accelerometer at rest reads +1 g pointing UP; the gravity direction used by the
//! model (projector y axis = down) is therefore g = -a. The forward axis comes from a mandatory
//! nose-up capture (calibrate-axis), never from the ini's "+X/+Y/-Z" guess.
use crate::geometry::V3;

pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn norm(a: V3) -> f64 {
    dot(a, a).sqrt()
}
pub fn normalize(a: V3) -> Option<V3> {
    let n = norm(a);
    if n > 1e-12 && n.is_finite() {
        Some([a[0] / n, a[1] / n, a[2] / n])
    } else {
        None
    }
}
pub fn angle_between(a: V3, b: V3) -> f64 {
    let (na, nb) = (norm(a), norm(b));
    if na == 0.0 || nb == 0.0 {
        return 180.0;
    }
    // atan2 form is accurate for tiny angles
    norm(cross(a, b)).atan2(dot(a, b)).to_degrees()
}

/// Gravity direction (unit, pointing down) from a raw accelerometer vector.
pub fn gravity_dir(a: V3) -> Option<V3> {
    normalize([-a[0], -a[1], -a[2]])
}

/// Mean direction of unit vectors.
pub fn mean_dir(v: &[V3]) -> Option<V3> {
    let mut s = [0.0; 3];
    for x in v {
        for i in 0..3 {
            s[i] += x[i];
        }
    }
    normalize(s)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: V3,
    pub y: V3,
    pub z: V3,
}

impl Frame {
    /// g0: gravity (sensor frame) with the projector OPTICALLY level (review #4);
    /// g1: gravity with the nose raised MIN_AXIS_TILT..25 deg (calibrate-axis). At least 8 deg so
    /// sensor noise cannot set the forward axis (geometry review finding 3).
    pub fn from_level_and_nose_up(g0: V3, g1: V3) -> Result<Frame, String> {
        let y = normalize(g0).ok_or("g0 is zero")?;
        let g1 = normalize(g1).ok_or("g1 is zero")?;
        let tilt = angle_between(y, g1);
        if tilt < MIN_AXIS_TILT {
            return Err(format!("nose-up tilt {tilt:.2} deg is too small (need {MIN_AXIS_TILT}..25 deg)"));
        }
        if tilt > 25.0 {
            return Err(format!("nose-up tilt {tilt:.2} deg is too large (need {MIN_AXIS_TILT}..25 deg)"));
        }
        let d = dot(g1, y);
        let t = [g1[0] - d * y[0], g1[1] - d * y[1], g1[2] - d * y[2]];
        let tz = normalize(t).ok_or("degenerate nose-up vector")?;
        let z = [-tz[0], -tz[1], -tz[2]];
        let x = cross(y, z);
        Ok(Frame { x, y, z })
    }

    /// Review finding 11: x = y cross z assumes right-handed raw axes. `roll_sign` = -1 (set by
    /// the roll sign test) mirrors x for a left-handed axis convention.
    pub fn with_roll_sign(self, roll_sign: f64) -> Frame {
        if roll_sign < 0.0 {
            Frame { x: [-self.x[0], -self.x[1], -self.x[2]], ..self }
        } else {
            self
        }
    }

    /// (theta, phi) in degrees for a gravity direction in the sensor frame.
    pub fn angles(&self, g: V3) -> (f64, f64) {
        let gp = [dot(g, self.x), dot(g, self.y), dot(g, self.z)];
        let theta = (-gp[2]).atan2(gp[0].hypot(gp[1])).to_degrees();
        let phi = gp[0].atan2(gp[1]).to_degrees();
        (theta, phi)
    }
}

pub const MIN_AXIS_TILT: f64 = 8.0;

/// Roll (deg, + right side down) of an UPRIGHT identity image from the heights of its bottom
/// corners above the floor (any unit) and the bottom width (same unit). Used by
/// calibrate-level to pin the roll zero optically (geometry review finding 5): a level-calibration
/// residual phi0 is exactly a body roll trim of phi0.
pub fn roll_from_bottom_heights(bl_height: f64, br_height: f64, width: f64) -> f64 {
    ((bl_height - br_height) / width).atan().to_degrees()
}

/// Small-angle deviations (deg) of unit vectors about their mean, along two axes perpendicular
/// to the mean (used before a frame exists, e.g. for calibrate-level stability).
pub fn deviations(v: &[V3]) -> Option<(V3, Vec<(f64, f64)>)> {
    let m = mean_dir(v)?;
    let helper = if m[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let e1 = normalize(cross(m, helper))?;
    let e2 = cross(m, e1);
    let out = v.iter().map(|g| (dot(*g, e1).asin().to_degrees(), dot(*g, e2).asin().to_degrees())).collect();
    Some((m, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{mv, transpose, Pose};

    /// Simulated sensor: mounted with an arbitrary rotation M (projector -> sensor frame).
    /// Raw accelerometer at rest = -gravity (reads +1 g up).
    fn raw_reading(m: &[[f64; 3]; 3], pose: &Pose) -> V3 {
        let r = pose.rotation();
        let g_proj = mv(&transpose(&r), [0.0, 1.0, 0.0]);
        let g_sens = mv(m, g_proj);
        [-g_sens[0], -g_sens[1], -g_sens[2]]
    }

    fn mount() -> [[f64; 3]; 3] {
        // sensor rotated arbitrarily (still a proper rotation)
        let a = crate::geometry::r_yaw(30.0);
        let b = crate::geometry::r_pitch(80.0);
        let c = crate::geometry::r_roll(-120.0);
        crate::geometry::mul(&a, &crate::geometry::mul(&b, &c))
    }

    #[test]
    fn recovers_pitch_and_roll_with_correct_signs() {
        let m = mount();
        let g0 = gravity_dir(raw_reading(&m, &Pose::default())).unwrap();
        let g1 = gravity_dir(raw_reading(&m, &Pose::new(10.0, 0.0, 0.0))).unwrap();
        let f = Frame::from_level_and_nose_up(g0, g1).unwrap();
        for &(p, r) in &[(10.0, 0.0), (-6.0, 0.0), (0.0, 3.0), (0.0, -4.0), (12.0, 2.5), (-20.0, -7.0)] {
            // yaw does not affect gravity
            let g = gravity_dir(raw_reading(&m, &Pose::new(p, 17.0, r))).unwrap();
            let (t, ph) = f.angles(g);
            assert!((t - p).abs() < 1e-9 && (ph - r).abs() < 1e-9, "want {p},{r} got {t},{ph}");
        }
    }

    #[test]
    fn using_raw_reading_as_gravity_mirrors_roll() {
        // documents review #1: forgetting the minus sign flips roll
        let m = mount();
        let g0 = normalize(raw_reading(&m, &Pose::default())).unwrap();
        let g1 = normalize(raw_reading(&m, &Pose::new(10.0, 0.0, 0.0))).unwrap();
        // with the wrong sign the "nose up" capture still defines +pitch, but roll comes out mirrored
        let f = Frame::from_level_and_nose_up(g0, g1).unwrap();
        let g = normalize(raw_reading(&m, &Pose::new(0.0, 0.0, 3.0))).unwrap();
        let (_, ph) = f.angles(g);
        assert!((ph + 3.0).abs() < 1e-6, "{ph}");
    }

    #[test]
    fn rejects_bad_axis_capture() {
        let m = mount();
        let g0 = gravity_dir(raw_reading(&m, &Pose::default())).unwrap();
        let g1 = gravity_dir(raw_reading(&m, &Pose::new(2.0, 0.0, 0.0))).unwrap();
        assert!(Frame::from_level_and_nose_up(g0, g1).is_err());
        // 6 deg is below the 8 deg minimum now
        let g1 = gravity_dir(raw_reading(&m, &Pose::new(6.0, 0.0, 0.0))).unwrap();
        assert!(Frame::from_level_and_nose_up(g0, g1).is_err());
    }

    #[test]
    fn roll_sign_mirrors_only_roll() {
        let m = mount();
        let g0 = gravity_dir(raw_reading(&m, &Pose::default())).unwrap();
        let g1 = gravity_dir(raw_reading(&m, &Pose::new(10.0, 0.0, 0.0))).unwrap();
        let f = Frame::from_level_and_nose_up(g0, g1).unwrap().with_roll_sign(-1.0);
        let (t, ph) = f.angles(gravity_dir(raw_reading(&m, &Pose::new(5.0, 0.0, 3.0))).unwrap());
        assert!((t - 5.0).abs() < 1e-9 && (ph + 3.0).abs() < 1e-9, "{t} {ph}");
    }

    #[test]
    fn mirrored_sensor_axes_fixed_by_roll_sign() {
        // a left-handed raw axis convention (one axis negated) mirrors roll, pitch stays right
        let mut m = mount();
        for j in 0..3 {
            m[1][j] = -m[1][j];
        }
        let g0 = gravity_dir(raw_reading(&m, &Pose::default())).unwrap();
        let g1 = gravity_dir(raw_reading(&m, &Pose::new(10.0, 0.0, 0.0))).unwrap();
        let f = Frame::from_level_and_nose_up(g0, g1).unwrap();
        let g = gravity_dir(raw_reading(&m, &Pose::new(4.0, 0.0, 2.0))).unwrap();
        let (t, ph) = f.angles(g);
        assert!((t - 4.0).abs() < 1e-9 && (ph + 2.0).abs() < 1e-9, "{t} {ph}");
        let (t, ph) = f.with_roll_sign(-1.0).angles(g);
        assert!((t - 4.0).abs() < 1e-9 && (ph - 2.0).abs() < 1e-9, "{t} {ph}");
    }

    #[test]
    fn deviation_axes() {
        let v = [[0.0, 0.0, 1.0], [0.01, 0.0, 1.0], [-0.01, 0.0, 1.0]];
        let v: Vec<V3> = v.iter().map(|x| normalize(*x).unwrap()).collect();
        let (m, d) = deviations(&v).unwrap();
        assert!((m[2] - 1.0).abs() < 1e-9);
        let mx = d.iter().map(|x| x.0.abs().max(x.1.abs())).fold(0.0, f64::max);
        assert!((mx - 0.01f64.atan().to_degrees()).abs() < 1e-3);
    }
}
