//! Config + attitude -> validated vendor quad. Pure (host-tested); the device code only writes it.
use crate::geometry::{self, FovKind, Forward, Optics, Pose, Quad, ASPECT, PANEL};

use crate::kv::Kv;
use crate::quad::{self, Mapping};

pub fn optics_from(cfg: &Kv) -> Optics {
    let kind = FovKind::parse(cfg.get("fov_kind").trim()).unwrap_or(FovKind::Diag);
    let fy = cfg.f("fy_ratio");
    Optics::new(cfg.f("fov_deg"), kind, cfg.f("cy"), if fy > 0.0 { fy } else { 1.0 })
}

pub fn mapping_from(cfg: &Kv) -> Mapping {
    Mapping::decode(&cfg.get("mapping")).unwrap_or_default()
}

/// Sensor pitch/roll + stored yaw + body trims.
pub fn pose_from(cfg: &Kv, theta: f64, phi: f64) -> Pose {
    Pose { pitch: theta, yaw: cfg.f("yaw_user"), roll: phi, trim_pitch: cfg.f("trim_pitch"), trim_roll: cfg.f("trim_roll") }
}

#[derive(Clone, Debug)]
pub struct Computed {
    pub pose: Pose,
    /// logical GL quad, rounded (what goes on the wall)
    pub logical_gl: Quad,
    /// vendor-space quad, integers, string order (persist.sys.keystone.positions + Point layer)
    pub vendor: Quad,
    /// video copy (persist.hisi.keystone.positions): the SAME integer quad, so graphics, video
    /// and the forward-checked quad are identical under any rounding (review finding 10)
    pub vendor_float: Quad,
    pub forward: Forward,
}

/// Review G5: out-of-range angles are refused (the previous quad stays), never silently clamped.
pub fn check_limits(cfg: &Kv, pose: &Pose) -> Result<(), String> {
    let lim = |k: &str, d: f64| {
        let v = cfg.f(k);
        if v > 0.0 {
            v
        } else {
            d
        }
    };
    let (mp, mr, my) = (lim("max_pitch", 35.0), lim("max_roll", 15.0), lim("max_yaw", 30.0));
    let p = pose.pitch + pose.trim_pitch;
    let r = pose.roll + pose.trim_roll;
    if p.abs() > mp || r.abs() > mr || pose.yaw.abs() > my {
        return Err(format!(
            "out of range, not applied (pitch {:.2}/{mp}, roll {:.2}/{mr}, yaw {:.2}/{my} deg)",
            p, r, pose.yaw
        ));
    }
    Ok(())
}

pub fn compute(cfg: &Kv, theta: f64, phi: f64) -> Result<Computed, String> {
    let pose = pose_from(cfg, theta, phi);
    compute_pose(cfg, &pose)
}

pub fn compute_pose(cfg: &Kv, pose: &Pose) -> Result<Computed, String> {
    check_limits(cfg, pose)?;
    let o = optics_from(cfg);
    let scale = {
        let s = cfg.f("scale");
        if s > 0.5 && s <= 1.0 {
            s
        } else {
            0.98
        }
    };
    let sol = geometry::solve(&o, pose, ASPECT, scale).map_err(|e| e.to_string())?;
    if quad::outside_by(&sol.panel) > 1.0 {
        return Err("solution leaves the panel (internal error)".into());
    }
    let logical_gl = geometry::to_gl(&geometry::round_best(&sol.model, &sol.panel, ASPECT));
    quad::validate_gl(&logical_gl)?;
    let forward = geometry::forward_check(&sol.model, &geometry::to_gl(&logical_gl)).ok_or("forward check failed")?;
    if !forward.passes(ASPECT, 0.003) {
        return Err(format!(
            "forward check failed: aspect {:.4} top/bottom {:.4} left/right {:.4} skew {:.4} diag {:.4} shear {:.4}",
            forward.aspect, forward.top_bottom, forward.left_right, forward.skew, forward.diag, forward.shear
        ));
    }
    let m = mapping_from(cfg);
    let vendor = m.to_vendor(&logical_gl);
    Ok(Computed { pose: *pose, logical_gl, vendor, vendor_float: vendor, forward })
}

/// Exact full panel (vendor "no keystone"), GL order TL,TR,BL,BR. Mapping-invariant as a set,
/// but slot order still follows the mapping.
pub fn identity(cfg: &Kv) -> Quad {
    mapping_from(cfg).to_vendor(&geometry::to_gl(&PANEL))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Kv {
        let mut k = Kv::default();
        k.set("fov_deg", "43");
        k.set("cy", "720");
        k
    }

    #[test]
    fn level_gives_scaled_centred_rectangle() {
        let c = compute(&cfg(), 0.0, 0.0).unwrap();
        // 0.98 scale about the centre: 12.8 px / 7.2 px margins, whole pixels within 1 px
        let exact = [(12.8, 712.8), (1267.2, 712.8), (12.8, 7.2), (1267.2, 7.2)];
        for i in 0..4 {
            assert!((c.logical_gl[i].0 - exact[i].0).abs() < 1.0 && (c.logical_gl[i].1 - exact[i].1).abs() < 1.0, "{:?}", c.logical_gl);
            assert_eq!(c.logical_gl[i].0.fract(), 0.0);
        }
        assert_eq!(c.vendor, c.logical_gl);
        assert_eq!(c.vendor_float, c.vendor);
        assert!(geometry::forward_error(&c.forward, ASPECT) < 0.001, "{:?}", c.forward);
    }

    /// Review finding 7c: simulated sensor mount (a = -g), Frame from level + nose-up captures,
    /// pipeline with a flipped mapping, back through from_vendor, then the TRUE physical pose
    /// (Rodrigues ray trace incl. chassis->optics trims, cy 720): the wall image must be a
    /// gravity-aligned 16:9 rectangle.
    #[test]
    fn end_to_end_sensor_to_wall_rectangle() {
        use crate::attitude::{gravity_dir, Frame};
        use crate::geometry::{mul, mv, r_pitch, r_roll, r_yaw, M3, V3};
        use crate::testsupport::{rect_quality, trace_quad, Body};
        let mount: M3 = mul(&r_yaw(30.0), &mul(&r_pitch(80.0), &r_roll(-120.0)));
        let accel = |b: &Body| -> V3 {
            let g = mv(&mount, b.gravity_in_body());
            [-g[0], -g[1], -g[2]]
        };
        let g0 = gravity_dir(accel(&Body::chassis(0.0, 0.0, 0.0))).unwrap();
        let g1 = gravity_dir(accel(&Body::chassis(10.0, 0.0, 0.0))).unwrap();
        let frame = Frame::from_level_and_nose_up(g0, g1).unwrap();
        let (tp, tr) = (0.6, -0.4);
        let mut k = Kv::default();
        k.set("fov_deg", "43");
        k.set("cy", "720");
        k.set("trim_pitch", &tp.to_string());
        k.set("trim_roll", &tr.to_string());
        k.set("mapping", "fx=1,fy=1,swap=0");
        let o = optics_from(&k);
        for &(p, y, r) in &[(0.0, 0.0, 0.0), (12.0, 0.0, 0.0), (-7.0, 6.0, 2.0), (22.0, -9.0, -3.0), (5.0, 15.0, 4.5)] {
            k.set("yaw_user", &y.to_string());
            let chassis = Body::chassis(p, y, r);
            let (theta, phi) = frame.angles(gravity_dir(accel(&chassis)).unwrap());
            let c = compute(&k, theta, phi).unwrap();
            let logical = mapping_from(&k).from_vendor(&c.vendor);
            let panel = geometry::to_gl(&logical);
            let wall = trace_quad(&o, &chassis.with_trims(tp, tr), &panel, 2.5).unwrap();
            let (ang, tilt, aspect) = rect_quality(&wall);
            assert!(ang < 0.15 && tilt < 0.1, "pose {p},{y},{r}: angle {ang} tilt {tilt}");
            assert!((aspect / ASPECT - 1.0).abs() < 0.003, "pose {p},{y},{r}: aspect {aspect}");
        }
    }

    /// Level calibration taken with a residual roll phi0, compensated by trim_roll = phi0 from the
    /// bottom-corner heights (calibrate-level --bl/--br): later poses still give a level rectangle.
    #[test]
    fn level_calibration_roll_residual_is_compensated_by_trim() {
        use crate::attitude::{gravity_dir, Frame};
        use crate::testsupport::{rect_quality, trace_quad, Body};
        let accel = |b: &Body| {
            let g = b.gravity_in_body();
            [-g[0], -g[1], -g[2]]
        };
        let phi0 = 0.8;
        let at_cal = Body::chassis(0.0, 0.0, phi0);
        let g0 = gravity_dir(accel(&at_cal)).unwrap();
        // nose raised with a front shim, the residual roll still present
        let g1 = gravity_dir(accel(&at_cal.turn(at_cal.x, 10.0))).unwrap();
        let frame = Frame::from_level_and_nose_up(g0, g1).unwrap();
        // what calibrate-level derives from the identity image: bottom-edge slope -> phi0
        let wall = trace_quad(&optics_from(&cfg()), &at_cal, &PANEL, 2.5).unwrap();
        let (bl_h, br_h, width) = (-wall[2].1, -wall[3].1, wall[3].0 - wall[2].0);
        let trim = crate::attitude::roll_from_bottom_heights(bl_h, br_h, width);
        assert!((trim - phi0).abs() < 1e-9, "{trim}");
        let mut k = cfg();
        k.set("trim_roll", &trim.to_string());
        let o = optics_from(&k);
        for &(p, r) in &[(0.0, 0.0), (15.0, 0.0), (-8.0, 3.0), (20.0, -2.0)] {
            let chassis = Body::chassis(p, 0.0, r);
            let (theta, phi) = frame.angles(gravity_dir(accel(&chassis)).unwrap());
            let c = compute(&k, theta, phi).unwrap();
            let w = trace_quad(&o, &chassis, &geometry::to_gl(&c.logical_gl), 2.5).unwrap();
            let (ang, tilt, aspect) = rect_quality(&w);
            assert!(ang < 0.15 && tilt < 0.1 && (aspect / ASPECT - 1.0).abs() < 0.003, "pose {p},{r}: {ang} {tilt} {aspect}");
        }
    }

    #[test]
    fn limits_refuse() {
        assert!(compute(&cfg(), 40.0, 0.0).unwrap_err().contains("out of range"));
        assert!(compute(&cfg(), 0.0, 16.0).is_err());
        let mut k = cfg();
        k.set("yaw_user", "31");
        assert!(compute(&k, 0.0, 0.0).is_err());
    }

    #[test]
    fn mapping_applied_after_rounding() {
        let mut k = cfg();
        k.set("mapping", "fx=1,fy=1,swap=0");
        let c = compute(&k, 10.0, 0.0).unwrap();
        // vendor TL slot shows the logical BR corner rotated by 180 deg
        let l = c.logical_gl;
        assert_eq!(c.vendor[0], (1280.0 - l[3].0, 720.0 - l[3].1));
        assert!(quad::is_convex(&c.vendor));
    }

    #[test]
    fn identity_quad() {
        assert_eq!(identity(&cfg()), [(0.0, 720.0), (1280.0, 720.0), (0.0, 0.0), (1280.0, 0.0)]);
    }
}
