//! Quad validation, corner mapping (8-way, review #2) and vendor string formats.
use crate::geometry::{Pt, Quad, H, W};

fn cross(o: Pt, a: Pt, b: Pt) -> f64 {
    (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
}

/// Convex and simple, vertices given in cyclic order.
pub fn is_convex_cyclic(p: &[Pt; 4]) -> bool {
    let mut sign = 0.0f64;
    for i in 0..4 {
        let c = cross(p[i], p[(i + 1) % 4], p[(i + 2) % 4]);
        if !c.is_finite() || c.abs() < 1e-9 {
            return false;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

/// Convexity of a TL,TR,BL,BR quad (string order).
pub fn is_convex(q: &Quad) -> bool {
    is_convex_cyclic(&[q[0], q[1], q[3], q[2]])
}

pub fn area(q: &Quad) -> f64 {
    let p = [q[0], q[1], q[3], q[2]];
    let mut a = 0.0;
    for i in 0..4 {
        let (x1, y1) = p[i];
        let (x2, y2) = p[(i + 1) % 4];
        a += x1 * y2 - x2 * y1;
    }
    a.abs() / 2.0
}

/// Round to whole pixels and clamp to the panel. Works for either y convention.
pub fn round_clamp(q: &Quad) -> Quad {
    let mut r = *q;
    for p in r.iter_mut() {
        p.0 = p.0.round().clamp(0.0, W);
        p.1 = p.1.round().clamp(0.0, H);
    }
    r
}

/// Largest distance a corner lies outside the panel (0 if inside).
pub fn outside_by(q: &Quad) -> f64 {
    q.iter()
        .map(|p| (-p.0).max(p.0 - W).max(-p.1).max(p.1 - H).max(0.0))
        .fold(0.0, f64::max)
}

/// Safety rules of design §6 for a GL (y-up) quad in TL,TR,BL,BR order.
pub fn validate_gl(q: &Quad) -> Result<(), String> {
    if q.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
        return Err("NaN corner".into());
    }
    if outside_by(q) > 0.0 {
        return Err("corner outside the panel".into());
    }
    if !is_convex(q) {
        return Err("quad is not convex".into());
    }
    let (tl, tr, bl, br) = (q[0], q[1], q[2], q[3]);
    if !(tl.1 > bl.1 && tr.1 > br.1 && tl.0 < tr.0 && bl.0 < br.0) {
        return Err("corner orientation is wrong (TL must be above BL and left of TR)".into());
    }
    if area(q) < 0.40 * W * H {
        return Err("quad area below 40% of the panel".into());
    }
    let d = |a: Pt, b: Pt| (a.0 - b.0).hypot(a.1 - b.1);
    if d(tl, tr) < 0.25 * W || d(bl, br) < 0.25 * W || d(tl, bl) < 0.25 * H || d(tr, br) < 0.25 * H {
        return Err("an edge is shorter than 25% of the panel".into());
    }
    Ok(())
}

/// Wall corner names (also used for vendor slot names in string order).
pub const NAMES: [&str; 4] = ["TL", "TR", "BL", "BR"];

pub fn corner_index(s: &str) -> Option<usize> {
    let u = s.trim().to_ascii_uppercase();
    let u = match u.as_str() {
        "LT" => "TL",
        "RT" => "TR",
        "LB" => "BL",
        "RB" => "BR",
        x => x,
    }
    .to_string();
    NAMES.iter().position(|n| *n == u)
}

/// Logical (wall-upright) GL quad -> vendor coordinate space and string order.
/// 8 possibilities: x-flip, y-flip, and whether the string is column-major (TL,BL,TR,BR).
/// Corner index bits: bit0 = right, bit1 = bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Mapping {
    pub flip_x: bool,
    pub flip_y: bool,
    pub swap: bool,
}

impl Mapping {
    pub const IDENTITY: Mapping = Mapping { flip_x: false, flip_y: false, swap: false };

    fn mask(&self) -> usize {
        (self.flip_x as usize) | ((self.flip_y as usize) << 1)
    }
    /// position index (row-major) of a string slot
    fn pos_of_slot(&self, slot: usize) -> usize {
        if self.swap {
            [0, 2, 1, 3][slot]
        } else {
            slot
        }
    }
    /// Which wall corner a vendor string slot ends up at.
    pub fn wall_of_slot(&self, slot: usize) -> usize {
        self.pos_of_slot(slot) ^ self.mask()
    }

    pub fn to_vendor(&self, logical_gl: &Quad) -> Quad {
        let mut out = [(0.0, 0.0); 4];
        for slot in 0..4 {
            let c = self.wall_of_slot(slot);
            let (x, y) = logical_gl[c];
            out[slot] = (if self.flip_x { W - x } else { x }, if self.flip_y { H - y } else { y });
        }
        out
    }

    pub fn from_vendor(&self, vendor: &Quad) -> Quad {
        let mut out = [(0.0, 0.0); 4];
        for slot in 0..4 {
            let c = self.wall_of_slot(slot);
            let (x, y) = vendor[slot];
            out[c] = (if self.flip_x { W - x } else { x }, if self.flip_y { H - y } else { y });
        }
        out
    }

    /// From the corner-identification test: moving string slot TL moved wall corner `w0`,
    /// moving string slot TR moved wall corner `w1`.
    pub fn from_observations(w0: usize, w1: usize) -> Result<Mapping, String> {
        let mut found = Vec::new();
        for m in Mapping::all() {
            if m.wall_of_slot(0) == w0 && m.wall_of_slot(1) == w1 {
                found.push(m);
            }
        }
        match found.len() {
            1 => Ok(found[0]),
            _ => Err(format!(
                "inconsistent observations: slot TL -> {}, slot TR -> {} (they must be adjacent corners)",
                NAMES[w0 & 3],
                NAMES[w1 & 3]
            )),
        }
    }

    pub fn all() -> Vec<Mapping> {
        let mut v = Vec::new();
        for i in 0..8 {
            v.push(Mapping { flip_x: i & 1 != 0, flip_y: i & 2 != 0, swap: i & 4 != 0 });
        }
        v
    }

    pub fn encode(&self) -> String {
        format!("fx={},fy={},swap={}", self.flip_x as u8, self.flip_y as u8, self.swap as u8)
    }

    pub fn decode(s: &str) -> Option<Mapping> {
        let mut m = Mapping::default();
        let mut seen = 0;
        for part in s.split(|c| c == ',' || c == ' ').filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=')?;
            let b = match v.trim() {
                "1" | "true" => true,
                "0" | "false" => false,
                _ => return None,
            };
            match k.trim() {
                "fx" => m.flip_x = b,
                "fy" => m.flip_y = b,
                "swap" => m.swap = b,
                _ => return None,
            }
            seen += 1;
        }
        if seen == 3 {
            Some(m)
        } else {
            None
        }
    }

    /// Cyclic order of string slots (for convexity checks in vendor space).
    pub fn cyclic_slots(&self) -> [usize; 4] {
        if self.swap {
            [0, 2, 3, 1]
        } else {
            [0, 1, 3, 2]
        }
    }
}

/// "x,y|x,y|x,y|x,y" with integers (persist.sys.keystone.positions).
pub fn fmt_positions_int(q: &Quad) -> String {
    q.iter().map(|p| format!("{},{}", p.0.round() as i64, p.1.round() as i64)).collect::<Vec<_>>().join("|")
}

/// Float copy for persist.hisi.keystone.positions (0.1 px like the vendor).
pub fn fmt_positions_float(q: &Quad) -> String {
    q.iter().map(|p| format!("{:.1},{:.1}", p.0, p.1)).collect::<Vec<_>>().join("|")
}

/// Point-layer value "x,y" (persist.sys.keystone.lt/rt/lb/rb).
pub fn fmt_point(p: Pt) -> String {
    format!("{},{}", p.0.round() as i64, p.1.round() as i64)
}

/// Inward move of one string slot by `px` towards the quad centre (identify-corner test).
pub fn move_inward(q: &Quad, slot: usize, px: f64) -> Quad {
    let cx = q.iter().map(|p| p.0).sum::<f64>() / 4.0;
    let cy = q.iter().map(|p| p.1).sum::<f64>() / 4.0;
    let mut r = *q;
    let p = r[slot];
    r[slot] = ((p.0 + px * (cx - p.0).signum()).clamp(0.0, W), (p.1 + px * (cy - p.1).signum()).clamp(0.0, H));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: Quad = [(0.0, 720.0), (1280.0, 720.0), (0.0, 0.0), (1280.0, 0.0)];

    #[test]
    fn convexity() {
        assert!(is_convex(&ID));
        let bow = [(0.0, 720.0), (1280.0, 720.0), (1280.0, 0.0), (0.0, 0.0)]; // BL/BR swapped: self-intersecting
        assert!(!is_convex(&bow));
        let concave = [(0.0, 720.0), (1280.0, 720.0), (700.0, 650.0), (1280.0, 0.0)];
        assert!(!is_convex(&concave));
        let degenerate = [(0.0, 0.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)];
        assert!(!is_convex(&degenerate));
    }

    #[test]
    fn validation_rules() {
        assert!(validate_gl(&ID).is_ok());
        let live = [(47.0, 693.0), (1232.0, 693.0), (55.0, 31.0), (1225.0, 31.0)];
        assert!(validate_gl(&live).is_ok());
        let flipped = [(0.0, 0.0), (1280.0, 0.0), (0.0, 720.0), (1280.0, 720.0)]; // y-down given as GL
        assert!(validate_gl(&flipped).is_err());
        let small = [(500.0, 400.0), (780.0, 400.0), (500.0, 300.0), (780.0, 300.0)];
        assert!(validate_gl(&small).is_err());
        let out = [(-1.0, 720.0), (1280.0, 720.0), (0.0, 0.0), (1280.0, 0.0)];
        assert!(validate_gl(&out).is_err());
        let nan = [(f64::NAN, 720.0), (1280.0, 720.0), (0.0, 0.0), (1280.0, 0.0)];
        assert!(validate_gl(&nan).is_err());
    }

    #[test]
    fn mapping_roundtrip_and_identity_invariance() {
        let q = [(40.0, 700.0), (1250.0, 690.0), (10.0, 20.0), (1270.0, 5.0)];
        for m in Mapping::all() {
            let v = m.to_vendor(&q);
            let back = m.from_vendor(&v);
            for i in 0..4 {
                assert!((back[i].0 - q[i].0).abs() < 1e-9 && (back[i].1 - q[i].1).abs() < 1e-9);
            }
            // full panel is the same full panel under every flip (string order may differ)
            let vi = m.to_vendor(&ID);
            let mut a: Vec<(i64, i64)> = vi.iter().map(|p| (p.0 as i64, p.1 as i64)).collect();
            a.sort();
            let mut b: Vec<(i64, i64)> = ID.iter().map(|p| (p.0 as i64, p.1 as i64)).collect();
            b.sort();
            assert_eq!(a, b);
            // vendor-space quad stays convex in its own slot order
            let cyc = m.cyclic_slots();
            assert!(is_convex_cyclic(&[v[cyc[0]], v[cyc[1]], v[cyc[2]], v[cyc[3]]]));
            assert_eq!(Mapping::decode(&m.encode()), Some(m));
        }
        assert_eq!(Mapping::IDENTITY.to_vendor(&q), q);
    }

    #[test]
    fn flip_both_is_rotation_180() {
        let m = Mapping { flip_x: true, flip_y: true, swap: false };
        let q = [(40.0, 700.0), (1250.0, 690.0), (10.0, 20.0), (1270.0, 5.0)];
        let v = m.to_vendor(&q);
        // vendor TL slot shows the logical BR corner, rotated
        assert_eq!(v[0], (W - 1270.0, H - 5.0));
        assert_eq!(m.wall_of_slot(0), 3);
    }

    #[test]
    fn observations_identify_all_eight() {
        for m in Mapping::all() {
            let got = Mapping::from_observations(m.wall_of_slot(0), m.wall_of_slot(1)).unwrap();
            assert_eq!(got, m);
        }
        assert!(Mapping::from_observations(0, 3).is_err()); // diagonal: impossible
        assert!(Mapping::from_observations(1, 1).is_err());
    }

    #[test]
    fn formats() {
        let q = [(47.4, 692.6), (1232.0, 693.0), (55.26, 31.3), (1224.7, 31.3)];
        assert_eq!(fmt_positions_int(&q), "47,693|1232,693|55,31|1225,31");
        assert_eq!(fmt_positions_float(&q), "47.4,692.6|1232.0,693.0|55.3,31.3|1224.7,31.3");
        assert_eq!(fmt_point(q[0]), "47,693");
        assert_eq!(corner_index("rb"), Some(3));
        assert_eq!(corner_index("tl"), Some(0));
        assert_eq!(corner_index("xx"), None);
    }

    #[test]
    fn inward_move() {
        let m = move_inward(&ID, 0, 40.0);
        assert_eq!(m[0], (40.0, 680.0));
        let m = move_inward(&ID, 3, 40.0);
        assert_eq!(m[3], (1240.0, 40.0));
        assert!(is_convex(&m));
    }
}
