//! Local isotropic remeshing on a frozen surface. A proposed operation has
//! to prove preservation of its entire patch before changing the draft.
mod attributes;
mod geometry;
pub mod metric;
mod operations;
mod reference;

use super::{Mesh, MeshSource};
use crate::{
    Fault,
    mesh::features::{ConstraintBits, FeatureGraph, FeatureGraphBuildOptions, FeatureGraphError},
    mesh_diagnostics::{self, intersection},
    selection::{Domain, FrozenSelection},
};

use geometry::*;
use std::collections::{HashMap, HashSet};

const ROUNDS: usize = 12;
const MAX_FACES: usize = 600_000;
const MAX_VERTICES: usize = 600_000;
const MAX_FAN: usize = 128;
const FEATURE: u8 = 4;
type Edge = [usize; 2];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub rounds: usize,
    /// False when the round limit ended the iteration.
    pub stationary: bool,
    pub splits: usize,
    pub collapses: usize,
    pub flips: usize,
    pub moves: usize,
    /// Selected two-sided non-feature edges, including rejected candidates.
    pub editable: usize,
    pub in_range: usize,
    pub blocked_features: usize,
    pub selected_faces: usize,
}
impl Report {
    pub fn changed(&self) -> usize {
        self.splits + self.collapses + self.flips + self.moves
    }
}

#[derive(Clone, Copy, Debug)]
struct Face {
    ids: [usize; 3],
    // Index into the face-varying attribute arena.
    corners: [usize; 3],
    parent: usize,
    selected: bool,
    live: bool,
}

impl Face {
    fn rotate(mut self, index: usize) -> Self {
        self.ids.rotate_left(index);
        self.corners.rotate_left(index);
        self
    }
    fn at(self, v: usize) -> Option<Self> {
        Some(self.rotate(self.ids.iter().position(|&i| i == v)?))
    }
    fn canonical(self) -> Self {
        let [a, b, c] = self.ids;
        self.rotate(if b < a && b < c {
            1
        } else if c < a {
            2
        } else {
            0
        })
    }
}

#[derive(Default, Clone)]
struct Vertex {
    point: Point,
    normal: Option<[f32; 3]>,
    rgb: Option<[u8; 3]>,
    fan: Vec<usize>,
    fixed: bool,
    live: bool,
}

#[derive(Clone, PartialEq, Default)]
struct Corner {
    uv: Vec<[f32; 2]>,
    normal: Option<[f32; 3]>,
    refs: (Option<u32>, Option<u32>),
}

struct Patch {
    vertices: Vec<Vertex>,
    faces: Vec<Face>,
    corners: Vec<Corner>,
    source: MeshSource,
    // Directed original locks (user, repair) plus undirected feature bit.
    marks: HashMap<Edge, u8>,
    surface: intersection::Tree,
    cover: Option<intersection::Cover>,
    normals: Vec<Point>,
    reference: Option<reference::Reference>,
    target: f64,
    min_area: f64,
    report: Report,
    merged: Vec<u32>,
    invalid_faces: HashSet<u32>,
}

/// Consume the exact selection bound to this mesh. Vertex selection induces
/// only triangles whose three vertices are members. Never widen an empty set.
pub fn remesh_selection(
    mesh: &Mesh,
    selection: &FrozenSelection,
    target_m: f64,
) -> Result<(Option<Mesh>, Report), Fault> {
    if !selection.matches_mesh(mesh) {
        return Err(Fault::StaleRev);
    }
    let faces = match selection.binding().domain {
        Domain::Face => selection.members().iter().collect(),
        Domain::Vertex => {
            mesh.verify_pages()?;
            let ids: HashSet<_> = selection.members().iter().collect();
            let mut faces = Vec::new();
            for f in mesh.faces.iter()? {
                if mesh.triangle(f)?.iter().all(|v| ids.contains(v)) {
                    faces.push(f);
                }
            }
            faces
        }
        _ => return Err(Fault::InvalidField),
    };
    remesh(mesh, &faces, target_m)
}

/// Physical live face IDs must be distinct. An inaccessible source page,
/// invalid input, unsafe surface or exhausted budget aborts the entire edit.
pub fn remesh(mesh: &Mesh, faces: &[u32], target_m: f64) -> Result<(Option<Mesh>, Report), Fault> {
    if !target_m.is_finite() || target_m <= 0. {
        return Err(Fault::InvalidField);
    }
    if faces.is_empty() {
        return Err(Fault::EmptySelection);
    }
    let nv = mesh.columns.positions[0].len();
    let nf = mesh.columns.corner_vertices.len() / 3;
    if nv > MAX_VERTICES || nf > MAX_FACES || mesh.columns.uv_sets.len() > 8 {
        return Err(Fault::ResourceLimit);
    }
    // Include importer caches and masks even on no-ops. Copying a reference
    // into a fresh mesh is not evidence that its cold payload is readable.
    mesh.verify_pages()?;
    let mut selected = vec![false; nf];
    for &id in faces {
        let flag = selected.get_mut(id as usize).ok_or(Fault::InvalidField)?;
        if *flag || !mesh.faces.is_active(id)? {
            return Err(Fault::InvalidField);
        }
        *flag = true;
    }
    let mut patch = Patch::load(mesh, selected, target_m)?;
    patch.features(mesh)?;
    if patch.cover.is_some() {
        patch.reference = Some(reference::Reference::freeze(&patch));
    }
    for _ in 0..ROUNDS {
        let before = patch.report.changed();
        patch.round()?;
        patch.report.rounds += 1;
        if patch.report.changed() == before {
            patch.report.stationary = true;
            break;
        }
    }
    patch.measure();
    let report = patch.report;
    if report.changed() == 0 {
        return Ok((None, report));
    }
    let result = patch.finish(mesh)?;
    validate(&result, true)?;
    Ok((Some(result), report))
}

fn validate(mesh: &Mesh, full: bool) -> Result<(), Fault> {
    use mesh_diagnostics::Metric;
    let d = if full {
        mesh_diagnostics::diagnose(mesh)
    } else {
        mesh_diagnostics::diagnose_topology(mesh)
    }
    .map_err(|e| match e {
        crate::ContractError::Storage(e) => Fault::Storage(e),
        _ => Fault::InvalidField,
    })?;
    if d.non_manifold_edges != 0
        || !d.non_manifold_vertices.is_empty()
        || d.inconsistent_winding_edges != 0
        || !d.degenerate_faces.is_empty()
        || !d.duplicate_faces.is_empty()
        || (full && d.self_intersections != Metric::Measured(0))
    {
        return Err(Fault::InvalidField);
    }
    Ok(())
}

impl Patch {
    fn point(&self, id: usize) -> Point {
        self.vertices[id].point
    }
    fn points(&self, f: Face) -> [Point; 3] {
        f.ids.map(|v| self.point(v))
    }
    fn length(&self, [a, b]: Edge) -> f64 {
        norm(sub(self.point(a), self.point(b)))
    }
    fn low(&self) -> f64 {
        self.target * 4. / 5.
    }
    fn high(&self) -> f64 {
        self.target * 4. / 3.
    }
    fn in_range(&self, len: f64) -> bool {
        len >= self.low() && len <= self.high()
    }
    fn marked(&self, [a, b]: Edge) -> bool {
        self.marks.contains_key(&[a, b]) || self.marks.contains_key(&[b, a])
    }
    fn side(&self, a: usize, b: usize) -> Option<(usize, Face)> {
        self.vertices[a].fan.iter().find_map(|&i| {
            let f = self.faces[i].at(a)?;
            (f.ids[1] == b).then_some((i, f))
        })
    }
    fn pair(&self, [a, b]: Edge) -> Option<[(usize, Face); 2]> {
        let sides = [self.side(a, b)?, self.side(b, a)?];
        sides.iter().all(|(_, f)| f.selected).then_some(sides)
    }
    fn features(&mut self, mesh: &Mesh) -> Result<(), Fault> {
        let selected: Vec<bool> = self.faces.iter().map(|face| face.selected).collect();
        let options = FeatureGraphBuildOptions::default().without_thin_walls();
        let graph =
            FeatureGraph::from_mesh_face_mask(mesh, &selected, &[], options).map_err(|error| {
                match error {
                    FeatureGraphError::Storage(error) => Fault::Storage(error),
                    _ => Fault::InvalidField,
                }
            })?;
        for node in &graph.nodes {
            if node.source_rows.len() != 2 || node.constraint_bits.is_empty() {
                continue;
            }
            let [a, b] = [node.source_rows[0] as usize, node.source_rows[1] as usize];
            if a >= self.vertices.len() || b >= self.vertices.len() {
                return Err(Fault::InvalidField);
            }
            let mut flags = 0;
            if node.constraint_bits.intersects(ConstraintBits::USER_MARK) {
                flags |= 1;
            }
            if node
                .constraint_bits
                .intersects(ConstraintBits::REPAIR_BARRIER)
            {
                flags |= 2;
            }
            if node.constraint_bits.intersects(
                ConstraintBits::BOUNDARY
                    .union(ConstraintBits::SHARP)
                    .union(ConstraintBits::UV_SEAM)
                    .union(ConstraintBits::MATERIAL_SEAM)
                    .union(ConstraintBits::PATCH_LIMIT),
            ) {
                flags |= FEATURE;
            }
            if flags != 0 {
                self.vertices[a].fixed = true;
                self.vertices[b].fixed = true;
                *self.marks.entry([a, b]).or_default() |= flags;
            }
        }
        for (_, &f) in self.faces.iter().enumerate().filter(|(_, f)| f.live) {
            for k in 0..3 {
                let [a, b, _] = f.rotate(k).ids;
                if self.cover.is_none()
                    && f.selected
                    && let Some((_, g)) = self.side(b, a)
                    && !self.planar(f, self.point(g.ids[2]))
                {
                    self.cover = Some(self.surface.cover(self.faces.len()));
                }
                if !f.selected {
                    self.vertices[a].fixed = true;
                }
            }
        }
        Ok(())
    }
    fn edges(&self) -> Vec<Edge> {
        let mut edges = Vec::new();
        for f in self.faces.iter().filter(|f| f.live && f.selected) {
            for k in 0..3 {
                let [a, b, _] = f.rotate(k).ids;
                if a < b && self.side(b, a).is_some_and(|(_, f)| f.selected) {
                    edges.push([a, b]);
                }
            }
        }
        edges.sort_unstable();
        edges
    }
    fn measure(&mut self) {
        self.report.selected_faces = self.faces.iter().filter(|f| f.selected && f.live).count();
        for e in self.edges() {
            let ok = self.in_range(self.length(e));
            if self.marked(e) {
                self.report.blocked_features += usize::from(!ok);
            } else {
                self.report.editable += 1;
                self.report.in_range += usize::from(ok);
            }
        }
    }
    // Non-planar edits can introduce another crease. Classify all sides
    // of their replacement faces before another candidate can use them.
    fn protect_creases(&mut self, faces: impl IntoIterator<Item = Face>) {
        if self.cover.is_none() {
            return;
        }
        for f in faces.into_iter().filter(|f| f.live) {
            for k in 0..3 {
                let [a, b, _] = f.rotate(k).ids;
                if let Some((_, other)) = self.side(b, a) {
                    let normals = [f, other].map(|face| unit(area(self.points(face.canonical()))));
                    if !matches!(normals,[Some(x),Some(y)] if dot(x,y)>=35_f64.to_radians().cos()) {
                        self.vertices[a].fixed = true;
                        self.vertices[b].fixed = true;
                        *self.marks.entry([a, b]).or_default() |= FEATURE;
                    }
                }
            }
        }
    }

    fn refit(&mut self, index: usize, f: Face) {
        if self.cover.is_some() {
            let points = self.points(f);
            if let Some(cover) = &mut self.cover {
                self.surface
                    .expand(cover, index, f.parent, points.map(stored));
            }
        }
    }
    fn replace(&mut self, index: usize, f: Face) {
        if index < self.faces.len() {
            for id in self.faces[index].ids {
                self.vertices[id].fan.retain(|&i| i != index);
            }
            self.faces[index] = f;
        } else {
            self.faces.push(f);
        }
        if f.live {
            self.refit(index, f);
            for v in f.ids {
                self.vertices[v].fan.push(index);
            }
        }
    }
}
