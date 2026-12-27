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

pub(super) fn oriented(source: [Point; 3], triangle: [Point; 3]) -> bool {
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
    weights: Vector,
    sum: Int,
}

impl Sample {
    pub fn original(&self) -> Option<usize> {
        self.weights.iter().position(|w| *w == self.sum)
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
        // An inward-rounded crossing can land exactly on a retained
        // endpoint. Reuse its ID, including on other incident triangles.
        if let Some(i) = (0..3).find(|&i| !sample.weights[i].zero() && sample.position == points[i])
        {
            sample.weights = basis(i);
            sample.sum = Int::Small(1);
        }
        out.push(sample);
    }
    // Anchor the fan independently of cyclic corner order and winding.
    let start = out
        .iter()
        .enumerate()
        .min_by_key(|(_, s)| s.position.map(f32::to_bits))
        .unwrap()
        .0;
    out.rotate_left(start);
    Ok(out)
}
