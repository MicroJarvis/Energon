//! Work in the source triangle's barycentric plane. Each polygon edge
//! lies on one of nine original lines. Intersect two such lines directly
//! so predicates stay exact and their degree never grows across six cuts.
use crate::Fault;
use crate::selection::geometry::{
    Vector, cross, dot,
    integer::{Int, Unit},
    sub,
};
use std::array::from_fn;

type Point = [f32; 3];

fn normal(p: [Point; 3]) -> Vector {
    let unit = Unit::common(p.into_iter().flatten().map(f64::from));
    let [a, b, c] = p.map(|v| v.map(|x| unit.length(x.into())));
    cross(&sub(&b, &a), &sub(&c, &a))
}

fn oriented(source: [Point; 3], triangle: [Point; 3]) -> bool {
    dot(&normal(source), &normal(triangle)) > Int::Small(0)
}

fn basis(i: usize) -> Vector {
    from_fn(|j| Int::Small(i128::from(i == j)))
}

struct Node {
    weights: Vector,
    incoming: usize,
}

pub(super) struct Sample {
    pub position: Point,
    pub(super) weights: Vector,
    pub(super) sum: Int,
}

impl Sample {
    pub fn original(&self) -> Option<usize> {
        self.weights.iter().position(|w| *w == self.sum)
    }

    pub fn contributes(&self, index: usize) -> bool {
        !self.weights[index].zero()
    }

    pub fn support(&self, ids: [u32; 3]) -> [u32; 3] {
        let mut rows = from_fn(|i| {
            if self.weights[i].zero() {
                u32::MAX
            } else {
                ids[i]
            }
        });
        rows.sort_unstable();
        rows
    }

    pub fn barycentric(&self) -> [f64; 3] {
        self.weights.each_ref().map(|n| n.ratio(&self.sum))
    }

    // Find the largest byte k with 2 * numerator >= (2k - 1) * sum.
    // Keep the half-unit comparison exact even for sub-ulp displacements.
    pub fn blend_byte(&self, values: [u8; 3]) -> u8 {
        let twice = dot(
            &self.weights,
            &values.map(|v| Int::Small(2 * i128::from(v))),
        );
        let mut result = 0u8;
        for bit in (0..8).rev() {
            let candidate = result | (1 << bit);
            if twice >= &Int::Small(2 * i128::from(candidate) - 1) * &self.sum {
                result = candidate;
            }
        }
        result
    }

    // Defer conversion until after the exact weighted sum. A tiny
    // difference between large, opposite attributes can survive a cut.
    pub fn blend(&self, values: [f32; 3]) -> Result<f64, Fault> {
        if !values.iter().all(|v| v.is_finite()) {
            return Err(Fault::InvalidField);
        }
        let unit = Unit::common(values.into_iter().map(f64::from));
        let total = dot(&self.weights, &values.map(|v| unit.length(v.into())));
        Ok(if total.zero() {
            0.
        } else {
            unit.value(&total, &self.sum)
        })
    }
}

pub(super) fn clip(
    ids: [u32; 3],
    intervals: &mut super::topology::Intervals,
    points: [Point; 3],
    bounds: [[f64; 3]; 2],
    shift: [f64; 3],
) -> Result<Vec<Sample>, Fault> {
    if normal(points).iter().all(Int::zero) {
        return Ok(vec![]);
    }
    let unit = Unit::common(
        points
            .into_iter()
            .flatten()
            .map(f64::from)
            .chain(bounds.into_iter().flatten())
            .chain(shift),
    );
    let limits =
        bounds.map(|b| from_fn::<_, 3, _>(|i| &unit.length(b[i]) - &unit.length(shift[i])));
    let mut lines: Vec<_> = (0..3).map(basis).collect();
    let mut poly: Vec<_> = (0..3)
        .map(|i| Node {
            weights: basis(i),
            incoming: (i + 1) % 3,
        })
        .collect();
    for (side, limit) in limits.iter().enumerate() {
        for (axis, value) in limit.iter().enumerate() {
            let plane = lines.len();
            lines.push(points.map(|p| {
                let x = unit.length(p[axis].into());
                if side == 0 { &x - value } else { value - &x }
            }));
            let signed = |v: &Node| dot(&v.weights, &lines[plane]);
            let mut prev = signed(poly.last().unwrap());
            let mut next = Vec::with_capacity(poly.len() + 1);
            for mut node in poly {
                let cur = signed(&node);
                if prev.negative() != cur.negative() && !prev.zero() && !cur.zero() {
                    let edge = &lines[node.incoming];
                    let mut w = cross(edge, &lines[plane]);
                    if w.iter().any(Int::negative) {
                        w = w.map(|n| &Int::Small(0) - &n);
                    }
                    debug_assert!(w.iter().all(|x| !x.negative()));
                    next.push(Node {
                        weights: w,
                        incoming: if prev.negative() {
                            plane
                        } else {
                            node.incoming
                        },
                    });
                }
                if !cur.negative() {
                    if prev.negative() && cur.zero() {
                        node.incoming = plane;
                    }
                    next.push(node);
                }
                prev = cur;
            }
            if next.len() < 3 {
                return Ok(vec![]);
            }
            poly = next;
        }
    }

    let mut out = Vec::new();
    for node in poly {
        let sum = &(&node.weights[0] + &node.weights[1]) + &node.weights[2];
        let mut sample = Sample {
            weights: node.weights,
            sum,
            position: [0.; 3],
        };
        for axis in 0..3 {
            let mut x = sample.blend(points.map(|p| p[axis]))? as f32;
            // Round inward when the plane falls between representable
            // positions. Reapplying the same closed box must be a no-op.
            let compare = |x: f32, bound: f64| {
                let u = Unit::common([f64::from(x), shift[axis], bound].into_iter());
                (&u.length(x.into()) + &u.length(shift[axis])).cmp(&u.length(bound))
            };
            if compare(x, bounds[0][axis]).is_lt() {
                x = x.next_up();
            }
            if compare(x, bounds[1][axis]).is_gt() {
                x = x.next_down();
            }
            if compare(x, bounds[0][axis]).is_lt() || compare(x, bounds[1][axis]).is_gt() {
                return Err(Fault::InvalidField);
            }
            sample.position[axis] = if x == 0. { 0. } else { x };
        }
        out.push(sample);
    }
    intervals.record(ids, &out)?;
    prepare_fan(points, &mut out)?;
    Ok(out)
}

// Rounding can identify a box corner with a shared-edge crossing, or a
// crossing with a retained endpoint. Resolve the entire cyclic run before
// choosing a diagonal. Only a unique nested support is safe: the endpoint
// or edge must belong to every coincident sample on this source face.
fn prepare_fan(points: [Point; 3], out: &mut Vec<Sample>) -> Result<(), Fault> {
    let start = (0..out.len())
        .find(|&i| out[i].position != out[(i + 1) % out.len()].position)
        .ok_or(Fault::InvalidField)?;
    out.rotate_left(start + 1);
    for run in out.chunk_by_mut(|a, b| a.position == b.position) {
        if run.len() == 1 {
            continue;
        }
        let support = |s: &Sample| s.weights.each_ref().map(|w| !w.zero());
        let common = std::array::from_fn::<_, 3, _>(|i| run.iter().all(|s| s.contributes(i)));
        let mut candidates = run.iter().enumerate().filter(|(_, s)| support(s) == common);
        let (winner, _) = candidates.next().ok_or(Fault::InvalidField)?;
        if candidates.next().is_some() {
            return Err(Fault::InvalidField);
        }
        run.swap(0, winner);
    }
    out.dedup_by_key(|s| s.position);
    // A positive-area exact polygon must remain a simple, oriented fan.
    // Dropping individual collapsed or flipped triangles could open a crack.
    if out.len() < 3
        || out
            .iter()
            .enumerate()
            .any(|(i, s)| out[..i].iter().any(|t| t.position == s.position))
    {
        return Err(Fault::InvalidField);
    }
    let start = out
        .iter()
        .enumerate()
        .min_by_key(|(_, s)| s.position.map(f32::to_bits))
        .unwrap()
        .0;
    out.rotate_left(start);
    for pair in out[1..].windows(2) {
        if !oriented(
            points,
            [out[0].position, pair[0].position, pair[1].position],
        ) {
            return Err(Fault::InvalidField);
        }
    }
    Ok(())
}
