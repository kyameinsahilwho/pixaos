//! Write ordering for per-corner Point-layer updates (review #3): the corners are written one at a
//! time, so every intermediate quad must stay convex. We first move each corner to the more
//! inward of its old/new position (shrink), then to its target (grow), trying corner orders until
//! all intermediates are convex.
use crate::geometry::Quad;
use crate::quad::is_convex_cyclic;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// String slot that changes in this step.
    pub slot: usize,
    /// Full quad after the step.
    pub quad: Quad,
}

fn convex_in(q: &Quad, cyc: [usize; 4]) -> bool {
    is_convex_cyclic(&[q[cyc[0]], q[cyc[1]], q[cyc[2]], q[cyc[3]]])
}

fn permutations(items: &[usize]) -> Vec<Vec<usize>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let x = rest.remove(i);
        for mut p in permutations(&rest) {
            p.insert(0, x);
            out.push(p);
        }
    }
    out
}

fn phase(from: &Quad, to: &Quad, cyc: [usize; 4], check: bool) -> Option<Vec<Step>> {
    let changed: Vec<usize> = (0..4).filter(|&i| from[i] != to[i]).collect();
    for order in permutations(&changed) {
        let mut q = *from;
        let mut steps = Vec::new();
        let mut ok = true;
        for &s in &order {
            q[s] = to[s];
            if check && !convex_in(&q, cyc) {
                ok = false;
                break;
            }
            steps.push(Step { slot: s, quad: q });
        }
        if ok {
            return Some(steps);
        }
    }
    None
}

/// Plan the single-corner steps from `from` to `to` (both in vendor space, string order;
/// `cyc` is the cyclic slot order, e.g. [0,1,3,2]). Pass rounded quads: equality is exact.
pub fn plan(from: &Quad, to: &Quad, cyc: [usize; 4]) -> Result<Vec<Step>, String> {
    if !convex_in(to, cyc) {
        return Err("target quad is not convex".into());
    }
    if !convex_in(from, cyc) {
        // current state is already broken: go straight to the target.
        return Ok(phase(from, to, cyc, false).unwrap_or_default());
    }
    let cx = to.iter().map(|p| p.0).sum::<f64>() / 4.0;
    let cy = to.iter().map(|p| p.1).sum::<f64>() / 4.0;
    let mut mid = *from;
    for i in 0..4 {
        let (f, t) = (from[i], to[i]);
        mid[i] = (
            if (f.0 - cx).abs() <= (t.0 - cx).abs() { f.0 } else { t.0 },
            if (f.1 - cy).abs() <= (t.1 - cy).abs() { f.1 } else { t.1 },
        );
    }
    if convex_in(&mid, cyc) {
        if let (Some(mut a), Some(b)) = (phase(from, &mid, cyc, true), phase(&mid, to, cyc, true)) {
            a.extend(b);
            return Ok(a);
        }
    }
    phase(from, to, cyc, true).ok_or_else(|| "no corner order keeps every intermediate quad convex".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    const CYC: [usize; 4] = [0, 1, 3, 2];
    const ID: Quad = [(0.0, 720.0), (1280.0, 720.0), (0.0, 0.0), (1280.0, 0.0)];

    fn check(from: Quad, to: Quad) -> Vec<Step> {
        let steps = plan(&from, &to, CYC).unwrap();
        for s in &steps {
            assert!(convex_in(&s.quad, CYC), "intermediate {:?}", s.quad);
        }
        assert_eq!(steps.last().map(|s| s.quad).unwrap_or(from), to);
        steps
    }

    #[test]
    fn identity_to_trapezoid_and_back() {
        let t = [(47.0, 693.0), (1232.0, 693.0), (55.0, 31.0), (1225.0, 31.0)];
        let s = check(ID, t);
        assert_eq!(s.len(), 4);
        check(t, ID);
    }

    #[test]
    fn shrink_happens_before_grow() {
        // opposite keystones: top narrow -> bottom narrow
        let a = [(100.0, 700.0), (1180.0, 700.0), (0.0, 20.0), (1280.0, 20.0)];
        let b = [(0.0, 700.0), (1280.0, 700.0), (100.0, 20.0), (1180.0, 20.0)];
        let s = check(a, b);
        // the first two steps only move corners inward (towards the centre)
        assert_eq!(s.len(), 4);
        assert!(s[0].slot == 2 || s[0].slot == 3);
        assert!(s[1].slot == 2 || s[1].slot == 3);
    }

    #[test]
    fn extreme_change_stays_convex() {
        let a = [(300.0, 720.0), (1280.0, 400.0), (0.0, 0.0), (1280.0, 330.0)];
        let b = [(0.0, 400.0), (980.0, 720.0), (0.0, 330.0), (1280.0, 0.0)];
        check(a, b);
    }

    #[test]
    fn no_change_no_steps() {
        assert!(plan(&ID, &ID, CYC).unwrap().is_empty());
    }

    #[test]
    fn rejects_non_convex_target() {
        let bad = [(0.0, 720.0), (1280.0, 720.0), (1280.0, 0.0), (0.0, 0.0)];
        assert!(plan(&ID, &bad, CYC).is_err());
    }
}
