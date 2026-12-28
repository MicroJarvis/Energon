//! Finite face-centroid observations, never bounds on the continuous surface.
//! Mesh positions already use canonical right-handed +Y metres. Work relative
//! to each target origin so large common world translations cancel first.
use super::super::{Sets, Sum, volume};
use super::{Bounds, EDGES, Face, Node, build};
use crate::{ContractError, Mesh};
use std::{array::from_fn, cmp::Ordering};

type V = [f64; 3];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Witness {
    pub source_face: u32,
    pub target_face: u32,
    pub source_m: V,
    pub target_m: V,
    pub distance_m: f64,
}

#[derive(Debug, Default, PartialEq)]
pub struct Wall {
    pub live: usize,
    pub degenerate: usize,
    pub open: usize,
    pub unoriented: usize,
    pub ambiguous: usize,
    pub misses: usize,
    pub hits: usize,
    /// Negative unit face normal of the minimum observation.
    pub direction: Option<V>,
    pub minimum: Option<Witness>,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Direction {
    AToB,
    BToA,
}

#[derive(Debug, PartialEq)]
pub struct Statistics {
    pub maximum: Witness,
    pub direction: Direction,
    pub rms_m: f64,
    pub p95_m: f64,
}

#[derive(Debug, PartialEq)]
pub struct Coverage {
    pub live: usize,
    pub degenerate: usize,
    pub samples: usize,
    pub statistics: Option<Statistics>,
}

#[derive(Debug, PartialEq)]
pub struct Distance {
    pub a_to_b: Coverage,
    pub b_to_a: Coverage,
    pub symmetric: Coverage,
}

fn add(a: V, b: V) -> V {
    from_fn(|i| a[i] + b[i])
}
fn sub(a: V, b: V) -> V {
    from_fn(|i| a[i] - b[i])
}
fn scale(a: V, s: f64) -> V {
    a.map(|x| x * s)
}
fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross([x, y, z]: V, [u, v, w]: V) -> V {
    [y * w - z * v, z * u - x * w, x * v - y * u]
}
fn length(a: V) -> f64 {
    let squared = dot(a, a);
    if squared.is_normal() || a == [0.; 3] {
        squared.sqrt()
    } else {
        a[0].hypot(a[1]).hypot(a[2])
    }
}
fn unit(a: V) -> V {
    scale(a, 1. / length(a))
}
fn clean(p: V) -> V {
    p.map(|x| if x == 0. { 0. } else { x })
}

impl Face {
    fn xyz(&self) -> [V; 3] {
        self.points.map(|p| p.map(f64::from))
    }
    fn center(&self) -> V {
        let [a, b, c] = self.xyz();
        from_fn(|i| (a[i] + b[i] + c[i]) / 3.)
    }
    fn normal(&self) -> V {
        let [a, b, c] = self.xyz();
        cross(sub(b, a), sub(c, a))
    }
    pub(super) fn order(&self, other: &Self) -> Ordering {
        // Finite coordinates, zero signs normalized before building the tree.
        self.points
            .partial_cmp(&other.points)
            .unwrap_or(Ordering::Equal)
            .then(self.ids.cmp(&other.ids))
            .then(self.row.cmp(&other.row))
    }
}

struct Surface {
    origin: V,
    live: usize,
    faces: Vec<Face>,
    nodes: Vec<Node>,
}

impl Surface {
    fn read(mesh: &Mesh) -> Result<Self, ContractError> {
        let diagonal = volume::bounding_diagonal_fourth(mesh)?;
        // area_m2 converts a squared cross product to half its square root.
        // Here the input is D^4. Use the exact F1 test for small areas:
        // subtraction/product/sum errors of the f64 cross are < 32 eps D².
        let safe = diagonal.area_m2() * 8e-12;
        let live = mesh.faces().count()?;
        let mut faces = Vec::with_capacity(live);
        for row in mesh.faces().iter()? {
            let mut ids = mesh.triangle(row)?;
            let mut p = crate::try_three(ids, |v| mesh.position(v))?;
            for x in p.as_flattened_mut() {
                if *x == 0. {
                    *x = 0.;
                }
            }
            let first = (0..3)
                .min_by(|&a, &b| p[a].partial_cmp(&p[b]).unwrap_or(Ordering::Equal))
                .unwrap_or(0);
            p.rotate_left(first);
            ids.rotate_left(first);
            let Some(face) = Face::new(row, ids, p) else {
                continue;
            };
            if length(face.normal()) <= safe
                && volume::face_area_squared(p).below_threshold(diagonal)
            {
                continue;
            }
            faces.push(face);
        }
        Ok(Self {
            origin: mesh.source_transform().origin_shift(),
            live,
            faces,
            nodes: Vec::new(),
        })
    }

    fn index(&mut self) {
        if !self.faces.is_empty() {
            self.nodes.reserve(self.faces.len());
            build(&mut self.nodes, &mut self.faces, 0);
        }
    }

    // Visit the nearer subtree first, retaining equal lower bounds for ties.
    fn visit<'a>(&'a self, i: usize, query: &Query, best: &mut Option<Hit<'a>>) {
        let node = &self.nodes[i];
        if i + 1 == node.skip {
            for target in &self.faces[node.start..node.end] {
                if let Some(hit) = query.hit(target)
                    && best.as_ref().is_none_or(|old| hit.compare(old).is_lt())
                {
                    *best = Some(hit);
                }
            }
            return;
        }
        let left = i + 1;
        let right = self.nodes[left].skip;
        let child = |j: usize| (query.lower(self.nodes[j].bounds), j);
        let mut children = [child(left), child(right)];
        if children[1].0 < children[0].0 {
            children.swap(0, 1);
        }
        for (lower, j) in children {
            if lower.is_finite()
                && best
                    .as_ref()
                    .is_none_or(|b| lower <= b.distance * (1. + 64. * f64::EPSILON))
            {
                self.visit(j, query, best);
            }
        }
    }
}

/// Separate proof for the legacy identity case. Read both complete live
/// surfaces (including masks and connectivity), even on obvious differences.
pub fn identical_surface(a: &Mesh, b: &Mesh) -> Result<Option<bool>, ContractError> {
    let a = Surface::read(a)?;
    let b = Surface::read(b)?;
    if [&a, &b]
        .iter()
        .any(|s| s.live == 0 || s.live != s.faces.len())
    {
        return Ok(None);
    }
    Ok(Some(
        a.origin == b.origin
            && a.live == b.live
            && a.faces
                .iter()
                .zip(&b.faces)
                .all(|(x, y)| x.row == y.row && x.ids == y.ids && x.points == y.points),
    ))
}

struct Hit<'a> {
    face: &'a Face,
    point: V,
    distance: f64,
}
impl Hit<'_> {
    fn compare(&self, other: &Self) -> Ordering {
        self.distance
            .total_cmp(&other.distance)
            .then_with(|| self.face.order(other.face))
    }
    fn witness(&self, source: &Face, from: V, to: V) -> Result<Witness, ContractError> {
        let source_m = clean(add(from, source.center()));
        let target_m = clean(add(to, self.point));
        if !self.distance.is_finite() || !source_m.into_iter().chain(target_m).all(f64::is_finite) {
            return Err(ContractError::NonFiniteValue {
                field: "sample",
                index: Some(source.row as usize),
            });
        }
        Ok(Witness {
            source_face: source.row,
            target_face: self.face.row,
            source_m,
            target_m,
            distance_m: self.distance,
        })
    }
}

struct Query {
    p: V,
    ray: Option<(u32, V)>,
}

impl Query {
    fn lower(&self, bounds: Bounds) -> f64 {
        let lo = bounds.lo.map(f64::from);
        let hi = bounds.hi.map(f64::from);
        let Some((_, d)) = self.ray else {
            return length(from_fn(|i| self.p[i] - self.p[i].clamp(lo[i], hi[i])));
        };
        let (mut enter, mut leave) = (0_f64, f64::INFINITY);
        for i in 0..3 {
            if d[i] == 0. {
                if self.p[i] < lo[i] || self.p[i] > hi[i] {
                    return f64::INFINITY;
                }
            } else {
                let a = (lo[i] - self.p[i]) / d[i];
                let b = (hi[i] - self.p[i]) / d[i];
                enter = enter.max(a.min(b));
                leave = leave.min(a.max(b));
            }
        }
        if leave * (1. + 64. * f64::EPSILON) < enter {
            f64::INFINITY
        } else {
            enter
        }
    }

    fn hit<'a>(&self, face: &'a Face) -> Option<Hit<'a>> {
        let [a, b, c] = face.xyz();
        let normal = face.normal();
        let signed = dot(sub(self.p, a), normal);
        // Orthogonal projection is inside iff all oriented edge tests pass.
        let inside = |p: V| {
            [(a, b), (b, c), (c, a)]
                .into_iter()
                .all(|(x, y)| dot(cross(sub(y, x), sub(p, x)), normal) >= 0.)
        };
        if let Some((row, d)) = self.ray {
            if row == face.row {
                return None;
            }
            let denom = dot(d, normal);
            if denom == 0. {
                return None;
            }
            let t = -signed / denom;
            if t < 0. || !t.is_finite() {
                return None;
            }
            let point = add(self.p, scale(d, t));
            return inside(point).then_some(Hit {
                face,
                point,
                distance: t.abs(),
            });
        }
        let projection = sub(self.p, scale(normal, signed / dot(normal, normal)));
        let mut point = projection;
        if !inside(projection) {
            let mut best = f64::INFINITY;
            for (x, y) in [(a, b), (b, c), (c, a)] {
                let edge = sub(y, x);
                let t = (dot(sub(self.p, x), edge) / dot(edge, edge)).clamp(0., 1.);
                let q = add(x, scale(edge, t));
                let delta = sub(q, self.p);
                let squared = dot(delta, delta);
                if squared < best {
                    best = squared;
                    point = q;
                }
            }
        }
        Some(Hit {
            face,
            point,
            distance: length(sub(point, self.p)),
        })
    }
}

// Classify each connected component independently. A disconnected fan at
// a vertex, overfull edge or inconsistent winding disqualifies the component.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Shell {
    #[default]
    Closed,
    Open,
    Unoriented,
}

fn shells(surface: &Surface, vertices: usize) -> Vec<Shell> {
    use super::super::HalfEdge;
    let mut edges = Vec::with_capacity(3 * surface.faces.len());
    for (i, face) in surface.faces.iter().enumerate() {
        for (a, b) in EDGES {
            edges.push(HalfEdge {
                from: face.ids[a],
                to: face.ids[b],
                corner: (3 * i + a) as u32,
            });
        }
    }
    edges.sort_unstable_by_key(HalfEdge::key);
    let mut components = Sets::new(surface.faces.len());
    let mut fans = Sets::new(edges.len());
    let mut state = vec![Shell::Closed; surface.faces.len()];
    for group in edges.chunk_by(|a, b| a.key() == b.key()) {
        let first = &group[0];
        let face = first.corner / 3;
        let kind = match group {
            [_] => Shell::Open,
            [a, b] if a.from != b.from => Shell::Closed,
            _ => Shell::Unoriented,
        };
        state[face as usize] = state[face as usize].max(kind);
        for other in &group[1..] {
            components.join(face, other.corner / 3);
            for v in first.key() {
                fans.join(first.at(v), other.at(v));
            }
        }
    }
    let mut seen = vec![None; vertices];
    for e in edges {
        if fans.root(e.corner) == e.corner
            && let Some(prev) = seen[e.from as usize].replace(e.corner / 3)
        {
            state[prev as usize] = Shell::Unoriented;
            state[(e.corner / 3) as usize] = Shell::Unoriented;
        }
    }
    for i in 0..state.len() {
        let root = components.root(i as u32) as usize;
        state[root] = state[root].max(state[i]);
    }
    (0..state.len())
        .map(|i| state[components.root(i as u32) as usize])
        .collect()
}

/// One negative-normal first-exit ray per eligible face, assuming the
/// winding points out of the material (including inward cavity walls).
pub fn wall(mesh: &Mesh) -> Result<Wall, ContractError> {
    let mut s = Surface::read(mesh)?;
    s.index();
    let kinds = shells(&s, mesh.columns().positions[0].len());
    let mut invalid = Vec::new();
    let mut r = Wall {
        live: s.live,
        degenerate: s.live - s.faces.len(),
        ..Wall::default()
    };
    for (face, kind) in s.faces.iter().zip(&kinds) {
        if *kind != Shell::Closed {
            invalid.push(face.row);
        }
    }
    invalid.sort_unstable();
    let mut minimum: Option<(&Face, Hit, V)> = None;
    for (face, kind) in s.faces.iter().zip(kinds) {
        match kind {
            Shell::Open => {
                r.open += 1;
                continue;
            }
            Shell::Unoriented => {
                r.unoriented += 1;
                continue;
            }
            Shell::Closed => {}
        }
        let d = clean(scale(unit(face.normal()), -1.));
        let query = Query {
            p: face.center(),
            ray: Some((face.row, d)),
        };
        let mut best = None;
        s.visit(0, &query, &mut best);
        let Some(hit) = best else {
            r.misses += 1;
            continue;
        };
        if hit.distance == 0.
            || invalid.binary_search(&hit.face.row).is_ok()
            || dot(unit(hit.face.normal()), d) <= 64. * f64::EPSILON
        {
            r.ambiguous += 1;
            continue;
        }
        r.hits += 1;
        if minimum.as_ref().is_none_or(|(old, h, _)| {
            hit.distance
                .total_cmp(&h.distance)
                .then_with(|| face.order(old))
                .then_with(|| hit.face.order(h.face))
                .is_lt()
        }) {
            minimum = Some((face, hit, d));
        }
    }
    if let Some((source, hit, d)) = minimum {
        r.direction = Some(d);
        r.minimum = Some(hit.witness(source, s.origin, s.origin)?);
    }
    Ok(r)
}

fn summarize(
    live: usize,
    degenerate: usize,
    values: &mut [f64],
    maximum: Option<(Direction, Witness)>,
) -> Coverage {
    let statistics = maximum.map(|(direction, maximum)| {
        values.sort_unstable_by(f64::total_cmp);
        let mut sum = Sum::default();
        // Scale before squaring to keep very small distances representable.
        let max = maximum.distance_m;
        if max > 0. {
            for &v in values.iter() {
                sum.add((v / max).powi(2));
            }
        }
        Statistics {
            maximum,
            direction,
            rms_m: max * (sum.value / values.len() as f64).sqrt(),
            p95_m: values[values.len() - 1 - values.len() / 20],
        }
    });
    Coverage {
        live,
        degenerate,
        samples: values.len(),
        statistics,
    }
}

fn directed(
    from: &Surface,
    to: &Surface,
    direction: Direction,
    values: &mut Vec<f64>,
) -> Result<Coverage, ContractError> {
    let start = values.len();
    let offset = sub(from.origin, to.origin);
    let mut maximum: Option<(&Face, Hit)> = None;
    if !to.nodes.is_empty() {
        for source in &from.faces {
            let query = Query {
                p: add(source.center(), offset),
                ray: None,
            };
            // Keep even the largest products with binary32 face normals
            // finite. A frame separation outside this range is indeterminate.
            if !query.p.into_iter().all(|x| x.abs() <= 1e150) {
                return Err(ContractError::NonFiniteValue {
                    field: "frame_delta",
                    index: None,
                });
            }
            let mut best = None;
            to.visit(0, &query, &mut best);
            if let Some(hit) = best {
                values.push(hit.distance);
                if maximum.as_ref().is_none_or(|(old, h)| {
                    h.distance
                        .total_cmp(&hit.distance)
                        .then_with(|| source.order(old))
                        .then_with(|| hit.face.order(h.face))
                        .is_lt()
                }) {
                    maximum = Some((source, hit));
                }
            }
        }
    }
    let witness = maximum
        .map(|(source, hit)| hit.witness(source, from.origin, to.origin))
        .transpose()?;
    Ok(summarize(
        from.live,
        from.live - from.faces.len(),
        &mut values[start..],
        witness.map(|w| (direction, w)),
    ))
}

/// Equal weight per valid source face. Symmetric statistics pool both
/// directions, with A to B winning an exact tie. P95 uses nearest rank.
pub fn distance(a: &Mesh, b: &Mesh) -> Result<Distance, ContractError> {
    let mut a = Surface::read(a)?;
    let mut b = Surface::read(b)?;
    a.index();
    b.index();
    let mut values = Vec::with_capacity(a.live + b.live);
    let ab = directed(&a, &b, Direction::AToB, &mut values)?;
    let ba = directed(&b, &a, Direction::BToA, &mut values)?;
    let maximum = match (&ab.statistics, &ba.statistics) {
        (Some(x), Some(y)) => {
            let winner = if x.maximum.distance_m >= y.maximum.distance_m {
                x
            } else {
                y
            };
            Some((winner.direction, winner.maximum))
        }
        _ => None,
    };
    let symmetric = summarize(
        ab.live + ba.live,
        ab.degenerate + ba.degenerate,
        &mut values,
        maximum,
    );
    Ok(Distance {
        a_to_b: ab,
        b_to_a: ba,
        symmetric,
    })
}

pub mod deviation;
