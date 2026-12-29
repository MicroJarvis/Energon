//! Multi-source Dijkstra on live triangle edges. Never weld by position.
use super::*;
use crate::mesh_diagnostics::{HalfEdge, Sets, volume};
use std::{cmp::Reverse, collections::BinaryHeap};

#[derive(Clone, Copy)]
struct Path {
    length: f64,
    previous: u32,
    hops: u32,
}

impl Path {
    // A positive final edge can round away, making even a direct edge
    // look one ulp longer than a detour. Give that step at least one ulp
    // for ordering only. Never feed the adjustment back into the sum.
    // The predecessor is already settled. Its rank length is at most
    // next_up(prefix), so even on a plateau (rank length, hops) increases.
    fn rank(self, paths: &[Self]) -> (u64, u32) {
        let cost = if self.hops != 0 && self.length == paths[self.previous as usize].length {
            self.length.next_up()
        } else {
            self.length
        };
        // For nonnegative lengths, bit order equals numeric order.
        (cost.to_bits(), self.hops)
    }
}

pub(super) struct Graph {
    points: Vec<Point>,
    controls: Vec<Path>,
    fixed: Vec<Path>,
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
) -> Result<Vec<Path>> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let mut paths = vec![
        Path {
            length: f64::INFINITY,
            previous: 0,
            hops: u32::MAX,
        };
        nodes.len()
    ];
    let mut queue = BinaryHeap::new();
    for &v in sources {
        paths[v as usize] = Path {
            length: 0.,
            previous: v,
            hops: 0,
        };
        queue.push(Reverse((paths[v as usize].rank(&paths), v)));
    }
    while let Some(Reverse((rank, row))) = queue.pop() {
        let u = row as usize;
        let path = paths[u];
        if path.rank(&paths) != rank || nodes[u].locked || (stop_at_fixed && nodes[u].fixed) {
            continue;
        }
        for &next in &nodes[u].neighbours {
            let v = next as usize;
            if nodes[v].locked {
                continue;
            }
            let candidate = Path {
                length: path.length + radial(points[u], points[v])?.metres,
                previous: row,
                // A simple path has at most vertex_count - 1 edges (u32 rows).
                hops: path.hops + 1,
            };
            let old = paths[v];
            let key = candidate.rank(&paths);
            let old_key = old.rank(&paths);
            if key < old_key {
                paths[v] = candidate;
                queue.push(Reverse((key, next)));
            } else if key == old_key {
                // Resolve cut loci geometrically, independently of queue order.
                let prev = old.previous as usize;
                if order(&points[u], &points[prev])
                    .then(path.length.total_cmp(&paths[prev].length))
                    .is_lt()
                {
                    paths[v] = candidate;
                }
            }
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

    fn distance(&self, paths: &[Path], x: Point, v: u32) -> Result<Option<Distance>> {
        let Some(path) = paths.get(v as usize).filter(|p| p.length.is_finite()) else {
            return Ok(None);
        };
        let prev = path.previous as usize;
        let mut d = radial(x, self.points[prev])?;
        d.metres += paths[prev].length;
        if !d.metres.is_finite() {
            return Err(Error::NonFinite);
        }
        Ok(Some(d))
    }

    pub(super) fn evaluate(&self, x: Point, v: u32) -> Result<Sample> {
        let Some(d) = self.distance(&self.controls, x, v)? else {
            return Sample::checked(None, 0., [0.; 3]);
        };
        let (w, dw) = kernel(d.metres / self.radius);
        let g = d.gradient.map(|a| a * (dw / self.radius));
        let Some(f) = self.distance(&self.fixed, x, v)? else {
            return Sample::checked(Some(d), w, g);
        };
        // A second front tends to zero at explicit fixed anchors, even
        // inside the support. Differentiate the normalized ratio as well.
        let sum = d.metres + f.metres;
        if sum == 0. || !sum.is_finite() {
            return Err(Error::InvalidSurface);
        }
        let t = d.metres / sum;
        let (k, dk) = kernel(t);
        let gradient = from_fn(|i| {
            let dt = ((1. - t) * d.gradient[i] - t * f.gradient[i]) / sum;
            k * g[i] + w * dk * dt
        });
        Sample::checked(Some(d), w * k, gradient)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshColumns;
    use energon_core::Column;

    fn assert_rooted(paths: &[Path], sources: &[u32]) {
        for (v, path) in paths.iter().enumerate() {
            assert!(path.length.is_finite());
            assert!((path.hops as usize) < paths.len());
            let mut row = v as u32;
            for _ in 0..path.hops {
                let p = paths[row as usize];
                let parent = paths[p.previous as usize];
                assert!(parent.rank(paths) < p.rank(paths));
                assert_eq!(parent.hops + 1, p.hops);
                row = p.previous;
            }
            assert!(sources.contains(&row));
            assert_eq!(paths[row as usize].previous, row);
            assert_eq!(paths[row as usize].rank(paths), (0, 0));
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
                assert!(paths[2..].iter().all(|p| p.length == 1.));
                assert_eq!(paths[2].previous, 1);
                assert_eq!(paths[5].previous, 3);
                assert_eq!(paths[5].hops, 3);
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
                    assert_eq!(graph.controls[v as usize].previous, ids[0]);
                    assert_eq!(graph.controls[ids[3] as usize].previous, v);
                    assert_eq!(graph.fixed[v as usize].previous, ids[2]);
                    let samples = ids.map(|i| graph.evaluate(graph.points[i as usize], i).unwrap());
                    assert_eq!(samples, *reference.get_or_insert(samples));
                    let s = samples[1];
                    let d = s.distance.unwrap();
                    assert_eq!((d.metres, d.gradient), (1., [-1., 0., 0.]));
                    assert!((s.gradient[0] - expected).abs() < 1e-14);
                    // Hold both direct prefixes fixed. Positive offsets only
                    // move away from row 3, so the short edge never collapses.
                    let h = 2f64.powi(-16);
                    let [b, c] = [h, 2. * h].map(|x| graph.evaluate([x, 0., 0.], v).unwrap());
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
}
