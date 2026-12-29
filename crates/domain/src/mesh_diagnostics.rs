//! Read-only mesh diagnostics in canonical metres. Locations are zero-based
//! physical rows. Deletion leaves gaps, and UV/normal seams never split edges.
//! Topology uses vertex IDs, without welding or silently repairing the mesh.

pub(crate) mod intersection;
pub(crate) mod volume;

use crate::{ContractError, Mesh};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Empty,
    Degenerate,
    Duplicate,
    NonManifold,
    Open,
    InconsistentWinding,
    BranchedBoundary,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Metric<T> {
    Measured(T),
    Undefined(Reason),
    Indeterminate(Reason),
    Unchecked,
}

#[derive(Debug, PartialEq)]
pub struct MeshDiagnostics {
    pub faces: usize,
    pub boundary_edges: usize,
    /// Connected boundary cycles. Undefined if any boundary vertex has degree other than two.
    pub boundary_loops: Metric<usize>,
    pub non_manifold_edges: usize,
    /// Endpoints of overfull edges and vertices with disconnected incident fans.
    pub non_manifold_vertices: Vec<u32>,
    pub inconsistent_winding_edges: usize,
    pub degenerate_faces: Vec<u32>,
    /// [first live face, subsequent face], ordered by subsequent row, ignoring winding.
    pub duplicate_faces: Vec<[u32; 2]>,
    /// Sum over the input faces, including duplicate occurrences.
    pub area_m2: f64,
    /// Algebraic integral only. Reversing all faces reverses its sign.
    pub signed_volume_m3: Metric<f64>,
    /// A signed integral alone cannot establish solid volume.
    pub volume_m3: Metric<f64>,
    pub self_intersections: Metric<usize>,
    /// Lexicographic [lower, higher] physical rows. If indeterminate, these
    /// are confirmed hits among the non-degenerate faces only.
    pub self_intersection_pairs: Vec<[u32; 2]>,
    pub wall_min_m: Metric<f64>,
}

#[derive(Default)]
struct Sum {
    value: f64,
    correction: f64,
}

impl Sum {
    fn add(&mut self, value: f64) {
        let term = value - self.correction;
        let next = self.value + term;
        self.correction = (next - self.value) - term;
        self.value = next;
    }
}

/// Scan live rows, classify topology and test closed AABB overlaps.
/// The BVH and topology require O(V + F) scratch plus the reported pairs.
/// Overlapping bounds can require O(F²) tests. Zero area and area < 1e-12 * diag² are
/// degenerate (docs/04 §1.1). The diagonal uses all live vertices.
pub fn diagnose(mesh: &Mesh) -> Result<MeshDiagnostics, ContractError> {
    scan(mesh, true)
}

// Repair evaluates many trial welds and only consumes topology and area.
// Avoid enumerating potentially quadratic duplicate pairs before deduplication.
pub(crate) fn diagnose_topology(mesh: &Mesh) -> Result<MeshDiagnostics, ContractError> {
    scan(mesh, false)
}

fn scan(mesh: &Mesh, intersections: bool) -> Result<MeshDiagnostics, ContractError> {
    let diagonal_fourth = volume::bounding_diagonal_fourth(mesh)?;
    let faces = mesh.faces().count()?;
    let mut candidates = Vec::with_capacity(if intersections { faces } else { 0 });
    let mut first = HashMap::with_capacity(faces);
    let mut edges = Vec::with_capacity(3 * faces);
    let mut degenerate_faces = Vec::new();
    let mut duplicate_faces = Vec::new();
    let mut area = Sum::default();
    for face in mesh.faces().iter()? {
        let triangle = mesh.triangle(face)?;
        let points = crate::try_three(triangle, |v| mesh.position(v))?;
        let area_squared = volume::face_area_squared(points);
        let size = area_squared.area_m2();
        area.add(size);
        if area_squared.is_zero() || area_squared.below_threshold(diagonal_fourth) {
            degenerate_faces.push(face);
        } else if intersections {
            if let Some(candidate) = intersection::Face::new(face, triangle, points) {
                candidates.push(candidate);
            } else {
                degenerate_faces.push(face);
            }
        }

        let mut key = triangle;
        key.sort_unstable();
        let original = *first.entry(key).or_insert(face);
        if original != face {
            duplicate_faces.push([original, face]);
        }
        // A repeated index would count one face twice on its own edge.
        // Other faces retain their full combinatorial incidence, even if flat.
        if key[0] != key[1] && key[1] != key[2] {
            let base = edges.len() as u32;
            for i in 0..3 {
                edges.push(HalfEdge {
                    from: triangle[i],
                    to: triangle[(i + 1) % 3],
                    corner: base + i as u32,
                });
            }
        }
    }
    drop(first);
    let topology = topology(edges, mesh.columns().positions[0].len());
    let reason = if faces == 0 {
        Some(Reason::Empty)
    } else if !degenerate_faces.is_empty() {
        Some(Reason::Degenerate)
    } else if !duplicate_faces.is_empty() {
        Some(Reason::Duplicate)
    } else if !topology.non_manifold_vertices.is_empty() {
        Some(Reason::NonManifold)
    } else if topology.boundary_edges != 0 {
        Some(Reason::Open)
    } else if topology.inconsistent_winding_edges != 0 {
        Some(Reason::InconsistentWinding)
    } else {
        None
    };
    let self_intersection_pairs = intersection::pairs(candidates);
    let self_intersections = if !intersections {
        Metric::Unchecked
    } else if faces == 0 {
        Metric::Indeterminate(Reason::Empty)
    } else if !degenerate_faces.is_empty() {
        Metric::Indeterminate(Reason::Degenerate)
    } else {
        Metric::Measured(self_intersection_pairs.len())
    };
    Ok(MeshDiagnostics {
        faces,
        boundary_edges: topology.boundary_edges,
        boundary_loops: topology.boundary_loops,
        non_manifold_edges: topology.non_manifold_edges,
        non_manifold_vertices: topology.non_manifold_vertices,
        inconsistent_winding_edges: topology.inconsistent_winding_edges,
        degenerate_faces,
        duplicate_faces,
        area_m2: area.value,
        signed_volume_m3: match reason {
            Some(reason) => Metric::Undefined(reason),
            None => Metric::Measured(volume::signed(mesh)?),
        },
        volume_m3: reason.map_or(Metric::Unchecked, Metric::Undefined),
        self_intersections,
        self_intersection_pairs,
        wall_min_m: Metric::Unchecked,
    })
}

pub(crate) struct HalfEdge {
    pub(crate) from: u32,
    pub(crate) to: u32,
    // Dense scratch ID. Each triangle owns three consecutive corners.
    pub(crate) corner: u32,
}

impl HalfEdge {
    pub(crate) fn key(&self) -> [u32; 2] {
        [self.from.min(self.to), self.from.max(self.to)]
    }

    pub(crate) fn at(&self, vertex: u32) -> u32 {
        if self.from == vertex {
            self.corner
        } else if self.corner % 3 == 2 {
            self.corner - 2
        } else {
            self.corner + 1
        }
    }
}

pub(crate) struct Sets(Vec<u32>);

impl Sets {
    pub(crate) fn new(len: usize) -> Self {
        Self((0..len as u32).collect())
    }

    pub(crate) fn root(&mut self, mut i: u32) -> u32 {
        while self.0[i as usize] != i {
            let parent = self.0[i as usize];
            self.0[i as usize] = self.0[parent as usize];
            i = self.0[i as usize];
        }
        i
    }

    pub(crate) fn join(&mut self, a: u32, b: u32) {
        let a = self.root(a);
        let b = self.root(b);
        self.0[a.max(b) as usize] = a.min(b);
    }
}

struct Topology {
    boundary_edges: usize,
    boundary_loops: Metric<usize>,
    non_manifold_edges: usize,
    non_manifold_vertices: Vec<u32>,
    inconsistent_winding_edges: usize,
}

fn topology(mut edges: Vec<HalfEdge>, vertices: usize) -> Topology {
    edges.sort_unstable_by_key(HalfEdge::key);
    let mut fans = Sets::new(edges.len());
    let mut boundary = Sets::new(vertices);
    let mut degree = vec![0_u32; vertices];
    let mut bad = vec![false; vertices];
    let mut boundary_edges = 0;
    let mut non_manifold_edges = 0;
    let mut inconsistent_winding_edges = 0;
    for group in edges.chunk_by(|a, b| a.key() == b.key()) {
        let first = &group[0];
        let [a, b] = first.key();
        match group {
            [_] => {
                boundary_edges += 1;
                degree[a as usize] += 1;
                degree[b as usize] += 1;
                boundary.join(a, b);
            }
            [left, right] => {
                inconsistent_winding_edges += usize::from(left.from == right.from);
            }
            _ => {
                non_manifold_edges += 1;
                bad[a as usize] = true;
                bad[b as usize] = true;
            }
        }
        // Connect corners only across shared edges at the same endpoint.
        // Two shells touching at a single vertex thus retain separate fans.
        for other in &group[1..] {
            for v in [a, b] {
                fans.join(first.at(v), other.at(v));
            }
        }
    }
    let mut seen = vec![false; vertices];
    for edge in edges {
        if fans.root(edge.corner) == edge.corner {
            let v = edge.from as usize;
            bad[v] |= seen[v];
            seen[v] = true;
        }
    }
    let mut loops = 0;
    let mut branched = false;
    let mut non_manifold_vertices = Vec::new();
    for (v, d) in degree.into_iter().enumerate() {
        if bad[v] {
            non_manifold_vertices.push(v as u32);
        }
        if d != 0 {
            branched |= d != 2;
            loops += usize::from(boundary.root(v as u32) == v as u32);
        }
    }
    Topology {
        boundary_edges,
        boundary_loops: if branched {
            Metric::Undefined(Reason::BranchedBoundary)
        } else {
            Metric::Measured(loops)
        },
        non_manifold_edges,
        non_manifold_vertices,
        inconsistent_winding_edges,
    }
}

pub use intersection::sampling;
