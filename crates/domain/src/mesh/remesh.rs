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
    mesh::reference::FrozenReference,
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

/// Stable operation classes used by the metric remesher and reserved for
/// parallel edge coloring in the next remeshing stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum OperationKind {
    Split = 0,
    Relocation = 1,
    Collapse = 2,
    Flip = 3,
}

/// Canonical candidate ordering. The tuple is deliberately independent of
/// hash-map order and floating-point proposal scores.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CandidateKey {
    pub priority: u8,
    pub operation_kind: OperationKind,
    pub min_edge_id: u32,
    pub max_edge_id: u32,
}

impl CandidateKey {
    pub const fn new(priority: u8, operation_kind: OperationKind, edge: [u32; 2]) -> Self {
        Self {
            priority,
            operation_kind,
            min_edge_id: if edge[0] <= edge[1] { edge[0] } else { edge[1] },
            max_edge_id: if edge[0] <= edge[1] { edge[1] } else { edge[0] },
        }
    }
}

/// A small deterministic interface for the upcoming edge-coloring pass.
/// Coloring is intentionally not performed here, but all candidates already
/// have the canonical key needed to partition them without changing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeColoringInterface {
    pub version: u16,
}

impl Default for EdgeColoringInterface {
    fn default() -> Self {
        Self { version: 1 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperationCandidate {
    pub key: CandidateKey,
    pub edge: [u32; 2],
}

pub fn canonical_candidates(
    candidates: impl IntoIterator<Item = OperationCandidate>,
) -> Vec<OperationCandidate> {
    let mut candidates: Vec<_> = candidates.into_iter().collect();
    candidates.sort_unstable_by_key(|candidate| candidate.key);
    candidates
}

/// Inputs required by the guarded metric entry point. The three certificates
/// are checked against one another and against the input mesh before editing.
#[derive(Clone, Debug)]
pub struct MetricRemeshOptions {
    pub reference: FrozenReference,
    pub feature_graph: FeatureGraph,
    pub feature_deviation_factor: f64,
    pub coloring: EdgeColoringInterface,
}

impl MetricRemeshOptions {
    pub fn new(reference: FrozenReference, feature_graph: FeatureGraph) -> Self {
        Self {
            reference,
            feature_graph,
            feature_deviation_factor: 0.25,
            coloring: EdgeColoringInterface::default(),
        }
    }

    fn validate(&self) -> Result<(), Fault> {
        if !self.feature_deviation_factor.is_finite()
            || !(0.0..=0.25).contains(&self.feature_deviation_factor)
        {
            return Err(Fault::InvalidField);
        }
        if self.coloring.version == 0 {
            return Err(Fault::InvalidField);
        }
        self.reference.validate().map_err(|error| match error {
            crate::mesh::reference::ReferenceError::Storage(error) => Fault::Storage(error),
            _ => Fault::InvalidField,
        })?;
        self.feature_graph
            .validate()
            .map_err(|_| Fault::InvalidField)
    }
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
    frozen_reference: Option<FrozenReference>,
    metric: Option<metric::CurvatureMetricField>,
    feature_graph: Option<FeatureGraph>,
    deviation_factor: Option<f64>,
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
    remesh_internal(mesh, faces, target_m, None, None, None, None)
}

/// Remesh with the curvature SPD field as the sizing driver. The field,
/// FeatureGraph and FrozenReference must all describe the same input root.
/// Existing `mesh.remesh` callers continue to use the scalar entry point.
pub fn remesh_with_metric(
    mesh: &Mesh,
    faces: &[u32],
    metric: &metric::CurvatureMetricField,
    options: &MetricRemeshOptions,
) -> Result<(Option<Mesh>, Report), Fault> {
    options.validate()?;
    metric.validate().map_err(|error| match error {
        metric::MetricError::Storage(error) => Fault::Storage(error),
        _ => Fault::InvalidField,
    })?;
    if metric.reference_hash != options.reference.hash()
        || metric.feature_graph_hash != options.feature_graph.graph_hash()
    {
        return Err(Fault::InvalidField);
    }
    let target = metric.statistics.mean_h;
    if !target.is_finite() || target <= 0.0 {
        return Err(Fault::InvalidField);
    }
    remesh_internal(
        mesh,
        faces,
        target,
        Some(metric.clone()),
        Some(options.feature_graph.clone()),
        Some(options.reference.clone()),
        Some(options.feature_deviation_factor),
    )
}

/// Alias kept short for callers that already refer to the field as a metric.
pub fn remesh_with_field(
    mesh: &Mesh,
    faces: &[u32],
    field: &metric::CurvatureMetricField,
    options: &MetricRemeshOptions,
) -> Result<(Option<Mesh>, Report), Fault> {
    remesh_with_metric(mesh, faces, field, options)
}

fn remesh_internal(
    mesh: &Mesh,
    faces: &[u32],
    target_m: f64,
    metric: Option<metric::CurvatureMetricField>,
    feature_graph: Option<FeatureGraph>,
    frozen_reference: Option<FrozenReference>,
    deviation_factor: Option<f64>,
) -> Result<(Option<Mesh>, Report), Fault> {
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
    if let Some(reference) = frozen_reference.as_ref() {
        let geometry = FrozenReference::geometry_hash(mesh).map_err(|error| match error {
            crate::mesh::reference::ReferenceError::Storage(error) => Fault::Storage(error),
            _ => Fault::InvalidField,
        })?;
        let topology = FrozenReference::topology_hash(mesh).map_err(|error| match error {
            crate::mesh::reference::ReferenceError::Storage(error) => Fault::Storage(error),
            _ => Fault::InvalidField,
        })?;
        let attributes = FrozenReference::attribute_hash(mesh).map_err(|error| match error {
            crate::mesh::reference::ReferenceError::Storage(error) => Fault::Storage(error),
            _ => Fault::InvalidField,
        })?;
        if geometry != reference.geometry_hash
            || topology != reference.topology_hash
            || attributes != reference.attribute_hash
        {
            return Err(Fault::InvalidField);
        }
    }
    let mut selected = vec![false; nf];
    for &id in faces {
        let flag = selected.get_mut(id as usize).ok_or(Fault::InvalidField)?;
        if *flag || !mesh.faces.is_active(id)? {
            return Err(Fault::InvalidField);
        }
        *flag = true;
    }
    let mut patch = Patch::load(
        mesh,
        selected,
        target_m,
        metric,
        feature_graph,
        frozen_reference,
        deviation_factor,
    )?;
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
    let frozen_reference = patch.frozen_reference.clone();
    let metric = patch.metric.clone();
    let deviation_factor = patch.deviation_factor;
    let result = patch.finish(mesh)?;
    validate(&result, true)?;
    validate_metric_output(
        &result,
        frozen_reference.as_ref(),
        metric.as_ref(),
        deviation_factor,
    )?;
    Ok((Some(result), report))
}

fn validate_metric_output(
    mesh: &Mesh,
    reference: Option<&FrozenReference>,
    metric: Option<&metric::CurvatureMetricField>,
    deviation_factor: Option<f64>,
) -> Result<(), Fault> {
    let (Some(reference), Some(metric)) = (reference, metric) else {
        return Ok(());
    };
    let expected = reference.hash();
    let deviation = reference
        .surface_deviation(mesh, expected)
        .map_err(|error| match error {
            crate::mesh::reference::ReferenceError::Storage(error) => Fault::Storage(error),
            _ => Fault::InvalidField,
        })?;
    let factor = deviation_factor.unwrap_or(0.25);
    let limit = factor * metric.statistics.mean_h;
    if !limit.is_finite() || limit < 0.0 || deviation.maximum_m > limit {
        return Err(Fault::InvalidField);
    }
    let faces: Vec<u32> = mesh.faces().iter().map_err(Fault::Storage)?.collect();
    if !faces.is_empty() {
        let feature = reference
            .feature_deviation(mesh, &faces, expected)
            .map_err(|error| match error {
                crate::mesh::reference::ReferenceError::Storage(error) => Fault::Storage(error),
                _ => Fault::InvalidField,
            })?;
        if feature.maximum_m > limit {
            return Err(Fault::InvalidField);
        }
    }
    Ok(())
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
    fn local_target(&self, vertex: usize) -> f64 {
        self.metric
            .as_ref()
            .and_then(|field| field.vertex(vertex as u32))
            .map(|sample| sample.target_h)
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(self.target)
    }
    fn metric_ratio(&self, [a, b]: Edge) -> f64 {
        let Some(field) = &self.metric else {
            return self.length([a, b]) / self.target;
        };
        field
            .edge_length(a as u32, b as u32)
            .ok()
            .filter(|value| value.is_finite())
            .unwrap_or_else(|| {
                let target = 0.5 * (self.local_target(a) + self.local_target(b));
                self.length([a, b]) / target.max(f64::MIN_POSITIVE)
            })
    }
    fn edge_is_short(&self, edge: Edge) -> bool {
        if self.metric.is_some() {
            self.metric_ratio(edge) < 4. / 5.
        } else {
            self.length(edge) < self.low()
        }
    }
    fn edge_is_long(&self, edge: Edge) -> bool {
        if self.metric.is_some() {
            self.metric_ratio(edge) > 4. / 3.
        } else {
            self.length(edge) > self.high()
        }
    }
    fn in_range_edge(&self, edge: Edge) -> bool {
        if self.metric.is_some() {
            let ratio = self.metric_ratio(edge);
            (4. / 5. ..=4. / 3.).contains(&ratio)
        } else {
            self.in_range(self.length(edge))
        }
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
        let graph = if let Some(graph) = &self.feature_graph {
            graph.clone()
        } else {
            let options = FeatureGraphBuildOptions::default().without_thin_walls();
            FeatureGraph::from_mesh_face_mask(mesh, &selected, &[], options).map_err(|error| {
                match error {
                    FeatureGraphError::Storage(error) => Fault::Storage(error),
                    _ => Fault::InvalidField,
                }
            })?
        };
        for node in &graph.nodes {
            if node.constraint_bits.is_empty() || node.source_rows.is_empty() {
                continue;
            }
            if node.source_rows.len() == 1 {
                let vertex = node.source_rows[0] as usize;
                if vertex >= self.vertices.len() {
                    return Err(Fault::InvalidField);
                }
                self.vertices[vertex].fixed = true;
                continue;
            }
            if node.source_rows.len() != 2 {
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
            let ok = self.in_range_edge(e);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::features::FeatureGraph;
    use crate::mesh::reference::FrozenReferenceOptions;
    use energon_core::Column;

    fn plane() -> Result<Mesh, String> {
        Mesh::new(crate::MeshColumns {
            positions: [
                Column::from_slice(&[0.0, 2.0, 2.0, 0.0]),
                Column::from_slice(&[0.0, 0.0, 2.0, 2.0]),
                Column::filled(4, 0.0),
            ],
            corner_vertices: Column::from_slice(&[0, 1, 2, 0, 2, 3]),
            ..Default::default()
        })
        .map_err(|error| format!("{error:?}"))
    }

    #[test]
    fn metric_entry_uses_spd_edge_length_and_reference_guard() -> Result<(), String> {
        let mesh = plane()?;
        let graph =
            FeatureGraph::from_mesh(&mesh, None, &[]).map_err(|error| format!("{error:?}"))?;
        let reference = FrozenReference::from_mesh(
            &mesh,
            FrozenReferenceOptions {
                feature_graph_hash: graph.graph_hash(),
                ..Default::default()
            },
        )
        .map_err(|error| format!("{error:?}"))?;
        let field = metric::CurvatureMetricField::build(
            &mesh,
            &reference,
            &graph,
            metric::MetricConfig {
                h_base: 1.0,
                h_min: 0.1,
                h_max: 2.0,
                ..Default::default()
            },
        )
        .map_err(|error| format!("{error:?}"))?;
        let options = MetricRemeshOptions::new(reference, graph);
        let (next, report) = remesh_with_metric(&mesh, &[0, 1], &field, &options)
            .map_err(|error| format!("{error:?}"))?;
        if report.splits == 0 {
            return Err(format!("metric split missing: {report:?}"));
        }
        if next.is_none() {
            return Err("metric edit returned no mesh".into());
        }
        Ok(())
    }

    #[test]
    fn candidate_order_is_the_reserved_edge_coloring_contract() {
        let candidates = canonical_candidates([
            OperationCandidate {
                key: CandidateKey::new(1, OperationKind::Flip, [8, 2]),
                edge: [8, 2],
            },
            OperationCandidate {
                key: CandidateKey::new(0, OperationKind::Collapse, [5, 7]),
                edge: [5, 7],
            },
            OperationCandidate {
                key: CandidateKey::new(1, OperationKind::Split, [2, 8]),
                edge: [2, 8],
            },
        ]);
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.key)
                .collect::<Vec<_>>(),
            vec![
                CandidateKey::new(0, OperationKind::Collapse, [5, 7]),
                CandidateKey::new(1, OperationKind::Split, [2, 8]),
                CandidateKey::new(1, OperationKind::Flip, [8, 2]),
            ]
        );
    }
}
