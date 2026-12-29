//! Multi-source Dijkstra on live triangle edges. Never weld by position.
use super::*;
use crate::mesh_diagnostics::{HalfEdge, Sets, volume};
use std::{cmp::Reverse, collections::BinaryHeap};

#[derive(Clone, Copy)]
struct Path {
    length: f64,
    previous: u32,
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
            previous: 0
        };
        nodes.len()
    ];
    // For finite non-negative lengths IEEE binary64 bits have numeric order.
    let mut queue = BinaryHeap::new();
    for &v in sources {
        paths[v as usize] = Path {
            length: 0.,
            previous: v,
        };
        queue.push(Reverse((0u64, v)));
    }
    while let Some(Reverse((bits, row))) = queue.pop() {
        let u = row as usize;
        let length = f64::from_bits(bits);
        if paths[u].length != length || nodes[u].locked || (stop_at_fixed && nodes[u].fixed) {
            continue;
        }
        for &next in &nodes[u].neighbours {
            let v = next as usize;
            if nodes[v].locked {
                continue;
            }
            let candidate = length + radial(points[u], points[v])?.metres;
            let old = paths[v];
            if candidate < old.length {
                paths[v] = Path {
                    length: candidate,
                    previous: row,
                };
                queue.push(Reverse((candidate.to_bits(), next)));
            } else if candidate == old.length {
                // Resolve cut loci geometrically, independently of queue order.
                let prev = old.previous as usize;
                if order(&points[u], &points[prev])
                    .then(length.total_cmp(&paths[prev].length))
                    .is_lt()
                {
                    paths[v].previous = row;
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
