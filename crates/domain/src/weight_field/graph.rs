//! Multi-source Dijkstra on live triangle edges. Never weld by position.
use super::*;
use crate::expansion::Exact;
use crate::mesh_diagnostics::{HalfEdge, Sets, volume};
use std::{cmp::Reverse, collections::BinaryHeap};

#[derive(Clone)]
struct Path {
    length: Exact,
    previous: u32,
    hops: u32,
}

type Paths = Vec<Option<Path>>;

// Stored binary32 deltas and their squared norm are exact expansions.
// Refine sqrt twice with the exact squared residual. This defines one
// finite dyadic edge length, not an exact representation of a radical.
// For f32 coordinates the squared norm is a multiple of 2^-298 below
// 2^260. Even squaring the first correction fits binary64 with its tail.
fn edge(a: Point, b: Point) -> Result<Exact> {
    let mut square = Exact::new(0.);
    let mut axes = (0..3).filter(|&i| a[i] != b[i]).peekable();
    while let Some(i) = axes.next() {
        let hi = a[i].max(b[i]);
        let lo = a[i].min(b[i]);
        let delta = Exact::new(hi).sub(&Exact::new(lo));
        if axes.peek().is_none() && square.sign().is_eq() {
            return Ok(delta);
        }
        square = square.add(&delta.mul(&delta));
    }
    let lead = square.rounded().sqrt();
    if lead == 0. || !lead.is_finite() {
        return Err(Error::InvalidSurface);
    }
    let mut root = Exact::new(lead);
    for _ in 0..2 {
        let remainder = square.clone().sub(&root.mul(&root));
        if remainder.sign().is_eq() {
            break;
        }
        root = root.add(&Exact::new(remainder.rounded() / (2. * lead)));
    }
    Ok(root)
}

pub(super) struct Graph {
    points: Vec<Point>,
    controls: Paths,
    fixed: Paths,
    radius: f64,
}

#[derive(Default, Clone)]
struct Node {
    neighbours: Vec<u32>,
    locked: bool,
    fixed: bool,
}

fn topology(mesh: &Mesh, points: &[Point]) -> Result<Vec<Node>> {
    let mut nodes = vec![Node::default(); points.len()];
    let mut edges = Vec::with_capacity(mesh.columns().corner_vertices.len());
    for face in mesh.faces().iter()? {
        let tri = mesh.triangle(face)?;
        let marks = mesh.seam_bits(face)?;
        for (i, &from) in tri.iter().enumerate() {
            mesh.vertices().require_active(from)?;
            let to = tri[(i + 1) % 3];
            let corner = face * 3 + i as u32;
            if marks & (1 << i) != 0 {
                nodes[from as usize].locked = true;
                nodes[to as usize].locked = true;
            }
            edges.push(HalfEdge { from, to, corner });
        }
        if volume::face_area_squared(tri.map(|v| points[v as usize].map(|a| a as f32))).is_zero() {
            return Err(Error::InvalidSurface);
        }
    }
    edges.sort_unstable_by_key(HalfEdge::key);
    let mut fans = Sets::new(mesh.columns().corner_vertices.len());
    for group in edges.chunk_by(|a, b| a.key() == b.key()) {
        let [a, b] = group[0].key();
        nodes[a as usize].neighbours.push(b);
        nodes[b as usize].neighbours.push(a);
        // A vertex has a single weight, not one value per incident face.
        // Lock BOTH endpoints even if only one corner attribute differs.
        let mut barrier = group.len() > 2;
        if let [left, right] = group {
            for v in [a, b] {
                let (i, j) = (left.at(v), right.at(v));
                barrier |= mesh.difference(i, j)?.is_some();
                fans.join(i, j);
            }
        }
        if barrier {
            nodes[a as usize].locked = true;
            nodes[b as usize].locked = true;
        }
    }
    let mut seen = vec![false; points.len()];
    for e in edges {
        if fans.root(e.corner) == e.corner {
            let v = e.from as usize;
            nodes[v].locked |= seen[v];
            seen[v] = true;
        }
    }
    Ok(nodes)
}

fn shortest(
    nodes: &[Node],
    points: &[Point],
    sources: &[u32],
    stop_at_fixed: bool,
) -> Result<Paths> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let mut paths = vec![None; nodes.len()];
    let mut queue = BinaryHeap::new();
    for &v in sources {
        paths[v as usize] = Some(Path {
            length: Exact::new(0.),
            previous: v,
            hops: 0,
        });
        queue.push(Reverse((Exact::new(0.), 0u32, v)));
    }
    while let Some(Reverse((length, hops, row))) = queue.pop() {
        let u = row as usize;
        if nodes[u].locked
            || (stop_at_fixed && nodes[u].fixed)
            || paths[u]
                .as_ref()
                .is_none_or(|p| p.length != length || p.hops != hops)
        {
            continue;
        }
        for &next in &nodes[u].neighbours {
            let v = next as usize;
            // Every live edge is positive. No predecessor of a settled
            // node can arrive later, even across sub-ulp steps.
            if nodes[v].locked || paths[v].as_ref().is_some_and(|p| p.length <= length) {
                continue;
            }
            let candidate = Path {
                length: length.clone().add(&edge(points[u], points[v])?),
                previous: row,
                hops: hops + 1,
            };
            if let Some(old) = &paths[v] {
                let cmp = (&candidate.length, candidate.hops).cmp(&(&old.length, old.hops));
                if cmp.is_gt() {
                    continue;
                }
                if cmp.is_eq() {
                    // Same endpoint and same predecessor coordinates imply
                    // the same edge and hence the same exact prefix length.
                    if order(&points[u], &points[old.previous as usize]).is_lt() {
                        paths[v] = Some(candidate);
                    }
                    continue;
                }
            }
            queue.push(Reverse((candidate.length.clone(), candidate.hops, next)));
            paths[v] = Some(candidate);
        }
    }
    Ok(paths)
}

impl Graph {
    pub(super) fn build(mesh: &Mesh, spec: Constraints<'_>) -> Result<Self> {
        let mut points = vec![[0.; 3]; mesh.columns().positions[0].len()];
        for v in mesh.vertices().iter()? {
            points[v as usize] = finite(mesh.position(v)?.map(f64::from))?;
        }
        let mut nodes = topology(mesh, &points)?;
        for &id in spec.controls {
            if nodes[id as usize].locked {
                return Err(Error::Conflict(id));
            }
        }
        for &id in spec.fixed {
            nodes[id as usize].fixed = true;
        }
        let controls = shortest(&nodes, &points, spec.controls, true)?;
        let fixed = shortest(&nodes, &points, spec.fixed, false)?;
        Ok(Self {
            points,
            controls,
            fixed,
            radius: spec.radius_m,
        })
    }

    fn distance<'a>(
        &self,
        paths: &'a [Option<Path>],
        x: &Position,
        v: u32,
    ) -> Result<Option<position::RadialDistance<'a>>> {
        let Some(path) = paths.get(v as usize).and_then(Option::as_ref) else {
            return Ok(None);
        };
        let prev = path.previous as usize;
        // Keep the prefix and the final segment separate even at a vertex:
        // rounding the stored length alone can erase a sub-ulp support gap.
        let prefix = paths[prev].as_ref().ok_or(Error::InvalidSurface)?;
        let mut result = x.distance(self.points[prev], Some(&prefix.length), self.radius)?;
        if x.at(self.points[v as usize]) {
            result.distance.metres = path.length.rounded();
        }
        Ok(Some(result))
    }

    pub(super) fn evaluate(&self, x: &Position, v: u32) -> Result<Sample> {
        let Some(radius) = self.distance(&self.controls, x, v)? else {
            return Sample::checked(None, 0., [0.; 3]);
        };
        let d = radius.distance;
        let radial = radius.kernel(self.radius, None);
        let Some(fixed) = self.distance(&self.fixed, x, v)? else {
            return radius.sample(x, radial, self.radius, None);
        };
        let f = fixed.distance;
        let m = d.metres.max(f.metres);
        if m == 0. {
            return Err(Error::InvalidSurface);
        }
        // Normalize before adding. The sum of finite distances may overflow,
        // but their scaled sum lies in [1,2]. Never form 1-t by subtraction.
        let sum = d.metres / m + f.metres / m;
        let scale = Scaled::new(m) * Scaled::new(sum);
        let t = radius.magnitude() / scale;
        let c = fixed.magnitude() / scale;
        let front = Kernel::new(t, c);
        let value = (radial.value * front.value).rounded();
        if radius.mixed_offset().is_some() || fixed.mixed_offset().is_some() {
            return Sample::checked(
                Some(d),
                value,
                product_gradient(x, &radius, &fixed, self.radius),
            );
        }
        let slope = radial.slope / Scaled::new(self.radius);
        let g = d.gradient.map(|a| Scaled::new(a) * slope);
        let along = radial.value * front.slope / scale;
        // The two terms along ∇d have the same sign. Screen the opposing
        // ∇f term against their sum, never using the screen as a zero test.
        let mut gradient = [0.; 3];
        for i in 0..3 {
            if d.gradient[i] == 0. && f.gradient[i] == 0. {
                continue;
            }
            let a = front.value * g[i];
            let b = along * c * Scaled::new(d.gradient[i]);
            let opposite = along * t * Scaled::new(f.gradient[i]);
            if [a, b, opposite].into_iter().any(Scaled::near_underflow) {
                gradient = product_gradient(x, &radius, &fixed, self.radius);
                break;
            }
            let left = a.wide().add(&b.wide());
            let right = opposite.wide();
            let residual = left.clone().sub(&right);
            if !left.sign().is_eq()
                && left.sign() == right.sign()
                && residual
                    .mul(&residual)
                    .mul(&N::new(16.))
                    .sub(&left.mul(&left))
                    .sign()
                    .is_lt()
            {
                gradient = product_gradient(x, &radius, &fixed, self.radius);
                break;
            }
            gradient[i] = residual.ratio(&N::new(1.));
            if gradient[i].abs() <= f64::MIN_POSITIVE && !residual.sign().is_eq() {
                gradient = product_gradient(x, &radius, &fixed, self.radius);
                break;
            }
        }
        Sample::checked(Some(d), value, gradient)
    }
}

// Put both kernels over a common denominator before differentiating.
// Let a,b be last offsets, A=|a|, B=|b|, s=d+f, q=R-d, H=q(R+4d).
// ∇w = 20 d q³ f³ [ d H A b − f (s(f+5d)+H) B a ] / (R⁵ s⁶ A B).
// A zero last segment has zero direction by convention. Keep its actual
// length in d or f and use one only for its direction denominator.
fn product_gradient(
    x: &Position,
    control: &position::RadialDistance<'_>,
    fixed: &position::RadialDistance<'_>,
    radius: f64,
) -> Point {
    use bounds::Bounds;
    let p = x.coordinates();
    let a = Offset::new(&p, control.centre);
    let b = Offset::new(&p, fixed.centre);
    let prefix = |path: &position::RadialDistance<'_>| {
        Bounds::exact(path.prefix.cloned().map_or_else(|| N::new(0.), N::Normal))
    };
    let r = Bounds::exact(N::new(radius));
    let r2 = r.mul(&r);
    let r5 = r2.mul(&r2).mul(&r);
    let lengths = [a.length(), b.length()];
    let mut steps = 1;
    loop {
        let la = Bounds::root(&a.square, lengths[0], steps);
        let lb = Bounds::root(&b.square, lengths[1], steps);
        let d = la.add(&prefix(control));
        let f = lb.add(&prefix(fixed));
        let divisor = |length, seed| {
            if seed == 0. {
                Bounds::exact(N::new(1.))
            } else {
                length
            }
        };
        let la = divisor(la, lengths[0]);
        let lb = divisor(lb, lengths[1]);
        let s = d.add(&f);
        let q = r.gap(&d);
        let h = q.mul(&r.add(&d.scale(4.)));
        let cube = |v: &Bounds| v.mul(v).mul(v);
        let factor = d.scale(20.).mul(&cube(&q)).mul(&cube(&f));
        let left = factor.mul(&d).mul(&h).mul(&la);
        let right = factor
            .mul(&f)
            .mul(&s.mul(&f.add(&d.scale(5.))).add(&h))
            .mul(&lb);
        let s3 = cube(&s);
        let den = r5.mul(&s3).mul(&s3).mul(&la).mul(&lb);
        let g = from_fn(|i| {
            left.signed(&b.delta[i])
                .add(&right.signed(&N::new(0.).sub(&a.delta[i])))
                .rounded_ratio(&den, steps)
        });
        if let [Some(gx), Some(gy), Some(gz)] = g {
            return [gx, gy, gz];
        }
        steps *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshColumns;
    use energon_core::Column;

    fn assert_rooted(paths: &[Option<Path>], sources: &[u32]) {
        for (v, path) in paths.iter().enumerate() {
            let path = path.as_ref().unwrap();
            assert!(path.length.rounded().is_finite());
            assert!((path.hops as usize) < paths.len());
            let mut row = v as u32;
            for _ in 0..path.hops {
                let p = paths[row as usize].as_ref().unwrap();
                let parent = paths[p.previous as usize].as_ref().unwrap();
                assert!(parent.length < p.length);
                assert_eq!(parent.hops + 1, p.hops);
                row = p.previous;
            }
            assert!(sources.contains(&row));
            let source = paths[row as usize].as_ref().unwrap();
            assert_eq!(source.previous, row);
            assert_eq!((&source.length, source.hops), (&Exact::new(0.), 0));
        }
    }

    #[test]
    fn plateau_with_equal_routes_and_multiple_sources() {
        let g = 2f64.powi(-60);
        let mut points = [1., -1., 0., -g, 0., -g].map(|x| [x, 0., 0.]);

        points[4][1] = -g;
        points[5][1] = -g;
        let mut nodes = vec![Node::default(); 6];
        for (a, b) in [(0, 2), (1, 2), (2, 3), (2, 4), (3, 5), (4, 5)] {
            nodes[a].neighbours.push(b as u32);
            nodes[b].neighbours.push(a as u32);
        }
        for sources in [[0, 1], [1, 0]] {
            for stop in [true, false] {
                let paths = shortest(&nodes, &points, &sources, stop).unwrap();
                assert_rooted(&paths, &sources);
                assert!(
                    paths[2..]
                        .iter()
                        .all(|p| p.as_ref().unwrap().length.rounded() == 1.)
                );
                assert_eq!(paths[2].as_ref().unwrap().previous, 1);
                assert_eq!(paths[5].as_ref().unwrap().previous, 3);
                assert_eq!(paths[5].as_ref().unwrap().hops, 3);
            }
        }
    }

    #[test]
    fn absorbed_edges_keep_both_fronts_rooted_and_gradients_on_branch() {
        for k in [53, 54, 60] {
            let gap = 2f32.powi(-k);
            for (fixed_x, expected) in [(0., 0.17578125), (-1., 0.3091654793800107)] {
                let mut reference = None;
                // Reverse rows, swap faces and rotate each triangle.
                for (ids, corners) in [
                    ([0, 1, 2, 3], [0, 2, 1, 1, 2, 3]),
                    ([3, 2, 1, 0], [2, 3, 1, 2, 1, 0]),
                ] {
                    let positions = [[1., 0., fixed_x, -gap], [0., 0., 1., 0.], [0.; 4]]
                        .map(|axis| Column::from_slice(&ids.map(|i| axis[i as usize])));
                    let mesh = Mesh::new(MeshColumns {
                        positions,
                        corner_vertices: Column::from_slice(&corners.map(|i| ids[i])),
                        ..Default::default()
                    })
                    .unwrap();
                    let spec = Constraints {
                        mode: Mode::Geodesic,
                        radius_m: 2.,
                        controls: &[ids[0]],
                        fixed: &[ids[2]],
                    };
                    let graph = Graph::build(&mesh, spec).unwrap();
                    assert_rooted(&graph.controls, spec.controls);
                    assert_rooted(&graph.fixed, spec.fixed);
                    let v = ids[1];
                    assert_eq!(
                        graph.controls[v as usize].as_ref().unwrap().previous,
                        ids[0]
                    );
                    assert_eq!(
                        graph.controls[ids[3] as usize].as_ref().unwrap().previous,
                        v
                    );
                    assert_eq!(graph.fixed[v as usize].as_ref().unwrap().previous, ids[2]);
                    let samples = ids.map(|i| {
                        graph
                            .evaluate(&Position::Local(graph.points[i as usize]), i)
                            .unwrap()
                    });
                    assert_eq!(samples, *reference.get_or_insert(samples));
                    let s = samples[1];
                    let d = s.distance.unwrap();
                    assert_eq!((d.metres, d.gradient), (1., [-1., 0., 0.]));
                    assert!((s.gradient[0] - expected).abs() < 1e-14);
                    // Hold both direct prefixes fixed. Positive offsets only
                    // move away from row 3, so the short edge never collapses.
                    let h = 2f64.powi(-16);
                    let [b, c] = [h, 2. * h]
                        .map(|x| graph.evaluate(&Position::Local([x, 0., 0.]), v).unwrap());
                    let fd = |a, b, c| (-3. * a + 4. * b - c) / (2. * h);
                    let fd_d = fd(
                        d.metres,
                        b.distance.unwrap().metres,
                        c.distance.unwrap().metres,
                    );
                    let fd_w = fd(s.weight, b.weight, c.weight);
                    assert_eq!(fd_d, d.gradient[0]);
                    assert!((fd_w - s.gradient[0]).abs() < 1e-9);
                    eprintln!(
                        "N1 k={k} fixed_x={fixed_x} dx={} fd_d={fd_d} wx={} fd_w={fd_w}",
                        d.gradient[0], s.gradient[0]
                    );
                }
            }
        }
    }

    #[test]
    fn positive_sub_ulp_chains_keep_every_step_in_both_searches() {
        for k in [53, 54, 60, 100, 149, 1074] {
            let gap = if k == 1074 {
                f64::from_bits(1)
            } else {
                2f64.powi(-k)
            };
            for n in [2, 3, 10] {
                let mut points = vec![[1., 0., 0.]];
                let mut nodes = vec![Node::default(); n + 1];
                for i in 0..n {
                    points.push([-(i as f64) * gap, 0., 0.]);
                    nodes[i].neighbours.push((i + 1) as u32);
                    nodes[i + 1].neighbours.push(i as u32);
                }
                for stop in [false, true] {
                    let paths = shortest(&nodes, &points, &[0], stop).unwrap();
                    assert_rooted(&paths, &[0]);
                    let last = paths[n].as_ref().unwrap();
                    assert_eq!(last.hops, n as u32);
                    assert_eq!(
                        last.length,
                        Exact::new(1.).add(&Exact::new((n - 1) as f64 * gap))
                    );
                    let graph = Graph {
                        points: points.clone(),
                        controls: paths,
                        fixed: vec![],
                        radius: 2.,
                    };
                    let s = graph
                        .evaluate(&Position::Local(points[n]), n as u32)
                        .unwrap();
                    assert_eq!(s.distance.unwrap().gradient, [-1., 0., 0.]);
                    assert!((s.gradient[0] - 0.625).abs() < 2e-15);
                }
            }
        }
    }

    #[test]
    fn competing_prefixes_follow_the_shorter_branch_on_both_fronts() {
        let g = 2f32.powi(-54);
        let positions = [
            [1., -g, -2.5 * g, -3.5 * g, -1., 0.],
            [2f32.powi(-30), 0., 0., 0., 0., 0.],
            [0., 0., 0., 0., 5. * 2f32.powi(-27), 1.],
        ];
        let corners = [0, 1, 2, 2, 1, 4, 2, 4, 3, 3, 4, 5];
        for fixed in [false, true] {
            let mesh = Mesh::new(MeshColumns {
                positions: positions.map(|a| Column::from_slice(&a[..if fixed { 6 } else { 5 }])),
                corner_vertices: Column::from_slice(&corners[..if fixed { 12 } else { 9 }]),
                ..Default::default()
            })
            .unwrap();
            for sources in [[0, 4], [4, 0]] {
                let spec = Constraints {
                    mode: Mode::Geodesic,
                    radius_m: 2.,
                    controls: if fixed { &[5] } else { &sources },
                    fixed: if fixed { &sources } else { &[] },
                };
                let graph = Graph::build(&mesh, spec).unwrap();
                assert_rooted(&graph.controls, spec.controls);
                assert_rooted(&graph.fixed, spec.fixed);
                let front = if fixed { &graph.fixed } else { &graph.controls };
                let cost = |i: usize, j: usize| edge(graph.points[i], graph.points[j]).unwrap();
                let via = cost(0, 1).add(&cost(1, 2));
                let direct = cost(0, 2);
                // The two real prefixes differ by only ~3.61e-35 m.
                assert!(direct < via);
                assert_eq!(direct.rounded(), via.rounded());
                let through = direct.add(&cost(2, 3));
                assert!(through < via.clone().add(&cost(2, 3)));
                assert!(through < cost(4, 3));
                assert_eq!(front[2].as_ref().unwrap().previous, 0);
                let last = front[3].as_ref().unwrap();
                assert_eq!(last.previous, 2);
                assert_eq!(last.length, through);
                let x = graph.points[3];
                let d = graph
                    .distance(front, &Position::Local(x), 3)
                    .unwrap()
                    .unwrap()
                    .distance;
                assert_eq!((d.metres, d.gradient), (1f64.next_up(), [-1., 0., 0.]));
                let s = graph.evaluate(&Position::Local(x), 3).unwrap();
                let expected = if fixed { -0.05859375 } else { 0.625 };
                assert!((s.gradient[0] - expected).abs() < 1e-15);
                eprintln!(
                    "N1 B2 fixed={fixed} front={d:?} sample={s:?} prefix_gap={:e}",
                    via.sub(&cost(0, 2)).rounded()
                );
            }
        }
    }
}
