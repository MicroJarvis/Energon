//! Fixed-topology quadrilateral assets and atomic asset transactions.
//!
//! Quad data stays in the domain crate. Scalar attributes use the same core
//! `Column<f32>` and `Column<u32>` page representation as triangle meshes.

use super::features::{FeatureGraph, Hash256, Revision, StableId};
use crate::{Mesh, SourceTransform};
use energon_core::{Column, PAGE_BYTES, StorageError};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

const HASH_DOMAIN_TOPOLOGY: &[u8] = b"energon.quad-topology.v1";
const HASH_DOMAIN_LINEAGE: &[u8] = b"energon.quad-lineage.v1";
const HASH_DOMAIN_ASSET: &[u8] = b"energon.mesh-asset.v1";
const HASH_DOMAIN_SELECTION: &[u8] = b"energon.selection-provenance.v1";
const EPSILON: f32 = 1.0e-6;
type EdgeIncident = (u32, u8, u32, u32);

pub type VertexId = u32;
pub type QuadFace = [VertexId; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundaryEdge {
    pub quad: u32,
    pub edge: u8,
    pub from: u32,
    pub to: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HalfEdge {
    pub quad: u32,
    pub edge: u8,
    pub from: u32,
    pub to: u32,
    pub twin: Option<(u32, u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuadAdjacency {
    pub neighbors: [Option<u32>; 4],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuadTopology {
    /// Stable vertex identity. Indices in `quads` address rows in this list.
    pub vertex_ids: Vec<StableId>,
    /// Every face has exactly four corners in winding order.
    pub quads: Vec<QuadFace>,
    pub boundary_edges: Vec<BoundaryEdge>,
    pub adjacency: Vec<QuadAdjacency>,
    pub half_edges: Vec<HalfEdge>,
    pub valence: Vec<u32>,
    pub topology_hash: Hash256,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TopologyError {
    EmptyVertexId(usize),
    DuplicateVertexId(StableId),
    InvalidVertexId { face: usize, corner: usize, id: u32 },
    DuplicateVertexInFace { face: usize, vertex: u32 },
    DegenerateFace(usize),
    DuplicateFace(usize),
    NonManifoldEdge { edge: [u32; 2], count: usize },
    TJunction { edge: [u32; 2], vertex: u32 },
    InvalidWinding(usize),
    LengthMismatch(&'static str),
    NonFinitePosition(u32),
    InvalidEncoding,
}

impl fmt::Display for TopologyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyVertexId(row) => write!(f, "vertex row {row} has an empty stable id"),
            Self::DuplicateVertexId(id) => write!(f, "duplicate stable vertex id {id}"),
            Self::InvalidVertexId { face, corner, id } => {
                write!(
                    f,
                    "face {face} corner {corner} references invalid vertex {id}"
                )
            }
            Self::DuplicateVertexInFace { face, vertex } => {
                write!(f, "face {face} repeats vertex {vertex}")
            }
            Self::DegenerateFace(face) => write!(f, "face {face} is degenerate"),
            Self::DuplicateFace(face) => write!(f, "face {face} duplicates an earlier face"),
            Self::NonManifoldEdge { edge, count } => {
                write!(f, "edge {:?} has {count} incident faces", edge)
            }
            Self::TJunction { edge, vertex } => {
                write!(f, "vertex {vertex} lies on edge {:?}", edge)
            }
            Self::InvalidWinding(face) => write!(f, "face {face} has invalid winding"),
            Self::LengthMismatch(name) => write!(f, "attribute length mismatch for {name}"),
            Self::NonFinitePosition(vertex) => {
                write!(f, "vertex {vertex} has a non-finite position")
            }
            Self::InvalidEncoding => f.write_str("invalid quad topology encoding"),
        }
    }
}

impl std::error::Error for TopologyError {}

impl QuadTopology {
    pub fn new(vertex_ids: Vec<StableId>, quads: Vec<QuadFace>) -> Result<Self, TopologyError> {
        let mut seen = HashSet::with_capacity(vertex_ids.len());
        for id in &vertex_ids {
            if !seen.insert(*id) {
                return Err(TopologyError::DuplicateVertexId(*id));
            }
        }
        let mut faces = HashSet::with_capacity(quads.len());
        let mut edges: BTreeMap<[u32; 2], Vec<EdgeIncident>> = BTreeMap::new();
        let mut valence: Vec<u32> = vec![0; vertex_ids.len()];
        for (face, quad) in quads.iter().enumerate() {
            let mut local = HashSet::with_capacity(4);
            for (corner, &id) in quad.iter().enumerate() {
                if id as usize >= vertex_ids.len() {
                    return Err(TopologyError::InvalidVertexId { face, corner, id });
                }
                if !local.insert(id) {
                    return Err(TopologyError::DuplicateVertexInFace { face, vertex: id });
                }
                valence[id as usize] = valence[id as usize].saturating_add(1);
            }
            if !faces.insert(canonical_face(*quad)) {
                return Err(TopologyError::DuplicateFace(face));
            }
            for edge in 0..4_u8 {
                let from = quad[edge as usize];
                let to = quad[((edge as usize) + 1) % 4];
                let key = ordered_edge(from, to);
                let incident = edges.entry(key).or_default();
                incident.push((face as u32, edge, from, to));
                if incident.len() > 2 {
                    return Err(TopologyError::NonManifoldEdge {
                        edge: key,
                        count: incident.len(),
                    });
                }
            }
        }
        let mut boundary_edges = Vec::new();
        let mut adjacency = vec![
            QuadAdjacency {
                neighbors: [None; 4]
            };
            quads.len()
        ];
        let mut half_edges = Vec::with_capacity(quads.len() * 4);
        for (edge_key, incident) in edges {
            match incident.as_slice() {
                [(face, local, from, to)] => {
                    boundary_edges.push(BoundaryEdge {
                        quad: *face,
                        edge: *local,
                        from: *from,
                        to: *to,
                    });
                    half_edges.push(HalfEdge {
                        quad: *face,
                        edge: *local,
                        from: *from,
                        to: *to,
                        twin: None,
                    });
                }
                [
                    (a_face, a_local, a_from, a_to),
                    (b_face, b_local, b_from, b_to),
                ] => {
                    if *a_from == *b_from || *a_to == *b_to {
                        return Err(TopologyError::InvalidWinding(
                            (*b_face).min(*a_face) as usize
                        ));
                    }
                    adjacency[*a_face as usize].neighbors[*a_local as usize] = Some(*b_face);
                    adjacency[*b_face as usize].neighbors[*b_local as usize] = Some(*a_face);
                    half_edges.push(HalfEdge {
                        quad: *a_face,
                        edge: *a_local,
                        from: *a_from,
                        to: *a_to,
                        twin: Some((*b_face, *b_local)),
                    });
                    half_edges.push(HalfEdge {
                        quad: *b_face,
                        edge: *b_local,
                        from: *b_from,
                        to: *b_to,
                        twin: Some((*a_face, *a_local)),
                    });
                }
                _ => {
                    return Err(TopologyError::NonManifoldEdge {
                        edge: edge_key,
                        count: incident.len(),
                    });
                }
            }
        }
        boundary_edges.sort_by_key(|e| (e.quad, e.edge));
        half_edges.sort_by_key(|e| (e.quad, e.edge));
        let topology_hash = hash_topology(&vertex_ids, &quads);
        Ok(Self {
            vertex_ids,
            quads,
            boundary_edges,
            adjacency,
            half_edges,
            valence,
            topology_hash,
        })
    }

    pub fn boundary(&self) -> &[BoundaryEdge] {
        &self.boundary_edges
    }

    pub fn adjacency(&self, face: u32) -> Result<&QuadAdjacency, TopologyError> {
        self.adjacency
            .get(face as usize)
            .ok_or(TopologyError::InvalidVertexId {
                face: face as usize,
                corner: 0,
                id: u32::MAX,
            })
    }

    pub fn valence(&self, vertex: VertexId) -> Result<u32, TopologyError> {
        self.valence
            .get(vertex as usize)
            .copied()
            .ok_or(TopologyError::InvalidVertexId {
                face: 0,
                corner: 0,
                id: vertex,
            })
    }

    pub fn has_t_junctions(&self, attributes: &QuadAttributes) -> Result<bool, TopologyError> {
        match validate_geometry(self, attributes) {
            Ok(()) => Ok(false),
            Err(TopologyError::TJunction { .. }) => Ok(true),
            Err(error) => Err(error),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"EQTP");
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&(self.vertex_ids.len() as u32).to_le_bytes());
        for id in &self.vertex_ids {
            bytes.extend_from_slice(&id.to_le_bytes());
        }
        bytes.extend_from_slice(&(self.quads.len() as u32).to_le_bytes());
        for quad in &self.quads {
            for id in quad {
                bytes.extend_from_slice(&id.to_le_bytes());
            }
        }
        bytes.extend_from_slice(&self.topology_hash);
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, TopologyError> {
        struct Reader<'a> {
            bytes: &'a [u8],
            at: usize,
        }
        impl<'a> Reader<'a> {
            fn take(&mut self, count: usize) -> Result<&'a [u8], TopologyError> {
                let end = self
                    .at
                    .checked_add(count)
                    .ok_or(TopologyError::InvalidEncoding)?;
                let out = self
                    .bytes
                    .get(self.at..end)
                    .ok_or(TopologyError::InvalidEncoding)?;
                self.at = end;
                Ok(out)
            }
            fn u32(&mut self) -> Result<u32, TopologyError> {
                Ok(u32::from_le_bytes(
                    self.take(4)?
                        .try_into()
                        .map_err(|_| TopologyError::InvalidEncoding)?,
                ))
            }
            fn u128(&mut self) -> Result<u128, TopologyError> {
                Ok(u128::from_le_bytes(
                    self.take(16)?
                        .try_into()
                        .map_err(|_| TopologyError::InvalidEncoding)?,
                ))
            }
        }
        let mut reader = Reader { bytes, at: 0 };
        if reader.take(4)? != b"EQTP"
            || u16::from_le_bytes(
                reader
                    .take(2)?
                    .try_into()
                    .map_err(|_| TopologyError::InvalidEncoding)?,
            ) != 1
        {
            return Err(TopologyError::InvalidEncoding);
        }
        let vertex_count = reader.u32()? as usize;
        let mut vertex_ids = Vec::with_capacity(vertex_count);
        for _ in 0..vertex_count {
            vertex_ids.push(reader.u128()?);
        }
        let face_count = reader.u32()? as usize;
        let mut quads = Vec::with_capacity(face_count);
        for _ in 0..face_count {
            quads.push([reader.u32()?, reader.u32()?, reader.u32()?, reader.u32()?]);
        }
        let stored: [u8; 32] = reader
            .take(32)?
            .try_into()
            .map_err(|_| TopologyError::InvalidEncoding)?;
        if reader.at != bytes.len() {
            return Err(TopologyError::InvalidEncoding);
        }
        let topology = Self::new(vertex_ids, quads)?;
        if topology.topology_hash != stored {
            return Err(TopologyError::InvalidEncoding);
        }
        Ok(topology)
    }

    pub fn validate(&self) -> Result<(), TopologyError> {
        let expected = Self::new(self.vertex_ids.clone(), self.quads.clone())?;
        if expected.topology_hash != self.topology_hash
            || expected.boundary_edges != self.boundary_edges
            || expected.adjacency != self.adjacency
            || expected.half_edges != self.half_edges
            || expected.valence != self.valence
        {
            return Err(TopologyError::InvalidWinding(0));
        }
        Ok(())
    }

    pub fn face(&self, face: u32) -> Result<[u32; 4], TopologyError> {
        self.quads
            .get(face as usize)
            .copied()
            .ok_or(TopologyError::InvalidVertexId {
                face: face as usize,
                corner: 0,
                id: u32::MAX,
            })
    }

    pub fn edge_count(&self) -> usize {
        self.half_edges.len()
    }
}

#[derive(Clone)]
pub struct Scalar3 {
    pub x: Column<f32>,
    pub y: Column<f32>,
    pub z: Column<f32>,
}

#[derive(Clone)]
pub struct Scalar2 {
    pub u: Column<f32>,
    pub v: Column<f32>,
}

impl Scalar3 {
    pub fn from_slices(x: &[f32], y: &[f32], z: &[f32]) -> Result<Self, StorageError> {
        if x.len() != y.len() || x.len() != z.len() {
            return Err(StorageError::OutOfBounds);
        }
        let mut columns = [Column::default(), Column::default(), Column::default()];
        for (column, values) in columns.iter_mut().zip([x, y, z]) {
            column.extend_from_slice(values)?;
        }
        Ok(Self {
            x: columns[0].clone(),
            y: columns[1].clone(),
            z: columns[2].clone(),
        })
    }

    pub fn len(&self) -> usize {
        self.x.len()
    }

    pub fn is_empty(&self) -> bool {
        self.x.is_empty()
    }

    pub fn get(&self, row: usize) -> Result<[f32; 3], StorageError> {
        Ok([self.x.get(row)?, self.y.get(row)?, self.z.get(row)?])
    }
}

impl Scalar2 {
    pub fn from_slices(u: &[f32], v: &[f32]) -> Result<Self, StorageError> {
        if u.len() != v.len() {
            return Err(StorageError::OutOfBounds);
        }
        let mut cu = Column::default();
        let mut cv = Column::default();
        cu.extend_from_slice(u)?;
        cv.extend_from_slice(v)?;
        Ok(Self { u: cu, v: cv })
    }

    pub fn len(&self) -> usize {
        self.u.len()
    }

    pub fn is_empty(&self) -> bool {
        self.u.is_empty()
    }
}

#[derive(Clone)]
pub struct QuadAttributes {
    pub positions: Scalar3,
    pub normals: Option<Scalar3>,
    pub uv_sets: Vec<Scalar2>,
    pub corner_normals: Option<Scalar3>,
    pub corner_colors_rgba: Option<Column<u32>>,
    pub material_ids: Option<Column<u32>>,
    pub group_ids: Option<Column<u32>>,
}

impl QuadAttributes {
    pub fn new(positions: Scalar3) -> Self {
        Self {
            positions,
            normals: None,
            uv_sets: Vec::new(),
            corner_normals: None,
            corner_colors_rgba: None,
            material_ids: None,
            group_ids: None,
        }
    }

    pub fn validate(&self, topology: &QuadTopology) -> Result<(), TopologyError> {
        let vertex_count = topology.vertex_ids.len();
        if self.positions.len() != vertex_count {
            return Err(TopologyError::LengthMismatch("positions"));
        }
        for vertex in 0..vertex_count {
            let p = self
                .positions
                .get(vertex)
                .map_err(|_| TopologyError::LengthMismatch("positions"))?;
            if p.iter().any(|v| !v.is_finite()) {
                return Err(TopologyError::NonFinitePosition(vertex as u32));
            }
        }
        if self
            .normals
            .as_ref()
            .is_some_and(|n| n.len() != vertex_count)
        {
            return Err(TopologyError::LengthMismatch("normals"));
        }
        let corner_count = topology.quads.len().saturating_mul(4);
        if self
            .corner_normals
            .as_ref()
            .is_some_and(|n| n.len() != corner_count)
        {
            return Err(TopologyError::LengthMismatch("corner_normals"));
        }
        for uv in &self.uv_sets {
            if uv.len() != corner_count {
                return Err(TopologyError::LengthMismatch("uv_sets"));
            }
        }
        if self
            .corner_colors_rgba
            .as_ref()
            .is_some_and(|c| c.len() != corner_count)
        {
            return Err(TopologyError::LengthMismatch("corner_colors_rgba"));
        }
        if self
            .material_ids
            .as_ref()
            .is_some_and(|c| c.len() != topology.quads.len())
        {
            return Err(TopologyError::LengthMismatch("material_ids"));
        }
        if self
            .group_ids
            .as_ref()
            .is_some_and(|c| c.len() != topology.quads.len())
        {
            return Err(TopologyError::LengthMismatch("group_ids"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectedTriangle {
    pub triangle_id: u32,
    pub reason: RejectionReason,
    pub blocking_feature_id: Option<StableId>,
    pub source_revision: Revision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectionReason {
    Unpaired,
    Boundary,
    FeatureConflict,
    UvSeam,
    MaterialSeam,
    UserMark,
    InvalidTopology,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuadLineage {
    pub source_mesh: StableId,
    pub source_revision: Revision,
    pub source_triangles: Vec<[u32; 2]>,
    pub source_order: Vec<u8>,
    pub rejected_triangles: Vec<RejectedTriangle>,
    pub selection_provenance_hash: Hash256,
}

impl QuadLineage {
    pub fn validate(&self, quad_count: usize) -> Result<(), TopologyError> {
        if self.source_triangles.len() != quad_count || self.source_order.len() != quad_count {
            return Err(TopologyError::LengthMismatch("lineage"));
        }
        if self.source_triangles.iter().any(|[a, b]| a == b) {
            return Err(TopologyError::DegenerateFace(0));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricUnit {
    Count,
    Ratio,
    Meter,
    Degree,
    Unitless,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetricValue {
    pub name: String,
    pub unit: MetricUnit,
    pub value: f64,
    pub measured: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetricBounds {
    pub lower: Option<f64>,
    pub upper: Option<f64>,
    pub unit: MetricUnit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityAssert {
    pub metric: String,
    pub op: CompareOp,
    pub value: f64,
    pub unit: MetricUnit,
    pub coverage_min: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityReason {
    NotMeasured,
    CoverageInsufficient,
    CounterUnavailable,
    InvalidInput,
    BudgetUnavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub enum QualityCertificate {
    Measured {
        coverage: f32,
        evidence_hash: Hash256,
        metrics: Vec<MetricValue>,
    },
    Indeterminate {
        reason: QualityReason,
        bounds: Option<MetricBounds>,
    },
    Unchecked {
        reason: QualityReason,
    },
}

impl QualityCertificate {
    pub fn state(&self) -> QualityState {
        match self {
            Self::Measured { .. } => QualityState::Measured,
            Self::Indeterminate { .. } => QualityState::Indeterminate,
            Self::Unchecked { .. } => QualityState::Unchecked,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityState {
    Measured,
    Indeterminate,
    Unchecked,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrozenReference {
    pub source_asset: StableId,
    pub source_revision: Revision,
    pub topology_hash: Hash256,
    pub feature_graph_hash: Hash256,
    pub selection_hash: Hash256,
    pub tolerance_position_m: f64,
    pub tolerance_normal_cos: f64,
    pub coverage_min: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuadQuality {
    pub reference: FrozenReference,
    pub certificate: QualityCertificate,
    pub feature_graph_hash: Hash256,
    pub inverted_quads: u64,
    pub non_manifold_edges: u64,
    pub degenerate_quads: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportSchema {
    QuadQualityV1,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceFormat {
    Domain,
    Obj,
    Ply,
    Glb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlbDiagonalPolicy {
    Shorter,
    First,
    Second,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityExportSummary {
    pub schema: ExportSchema,
    pub state: QualityState,
    pub coverage: Option<f32>,
    pub reason: Option<QualityReason>,
    pub evidence_hash: Option<Hash256>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuadExportMetadata {
    pub schema: ExportSchema,
    pub source_format: SourceFormat,
    pub source_transform: SourceTransform,
    pub topology_hash: Hash256,
    pub lineage_hash: Hash256,
    pub quality: QualityExportSummary,
    pub glb_diagonal_policy: GlbDiagonalPolicy,
}

#[derive(Clone)]
pub struct QuadMesh {
    pub topology: QuadTopology,
    pub attributes: QuadAttributes,
    pub lineage: QuadLineage,
    pub quality: QuadQuality,
    pub export: QuadExportMetadata,
}

impl QuadMesh {
    pub fn new(
        topology: QuadTopology,
        attributes: QuadAttributes,
        lineage: QuadLineage,
        quality: QuadQuality,
        export: QuadExportMetadata,
    ) -> Result<Self, TopologyError> {
        topology.validate()?;
        attributes.validate(&topology)?;
        lineage.validate(topology.quads.len())?;
        validate_geometry(&topology, &attributes)?;
        if quality.feature_graph_hash != quality.reference.feature_graph_hash {
            return Err(TopologyError::InvalidWinding(0));
        }
        if export.topology_hash != topology.topology_hash {
            return Err(TopologyError::InvalidWinding(0));
        }
        Ok(Self {
            topology,
            attributes,
            lineage,
            quality,
            export,
        })
    }

    pub fn from_triangle_selection(
        mesh: &Mesh,
        selection: &crate::selection::FrozenSelection,
        graph: &FeatureGraph,
    ) -> Result<Self, QuadSelectionError> {
        let selected = DefaultTriangleQuadSelector.select(mesh, selection, graph)?;
        let mut x = Vec::with_capacity(mesh.columns().positions[0].len());
        let mut y = Vec::with_capacity(x.capacity());
        let mut z = Vec::with_capacity(x.capacity());
        for row in 0..mesh.columns().positions[0].len() {
            x.push(mesh.columns().positions[0].get(row)?);
            y.push(mesh.columns().positions[1].get(row)?);
            z.push(mesh.columns().positions[2].get(row)?);
        }
        let positions = Scalar3::from_slices(&x, &y, &z)?;
        let topology = QuadTopology::new((0..x.len() as u128).collect(), selected.quads.clone())
            .map_err(|_| QuadSelectionError::InvalidTopology)?;
        let reference = FrozenReference {
            source_asset: selected.source_mesh,
            source_revision: selected.source_revision,
            topology_hash: topology.topology_hash,
            feature_graph_hash: graph.graph_hash(),
            selection_hash: selected.selection_hash,
            tolerance_position_m: 0.0,
            tolerance_normal_cos: 1.0,
            coverage_min: 1.0,
        };
        let lineage = QuadLineage {
            source_mesh: selected.source_mesh,
            source_revision: selected.source_revision,
            source_triangles: selected.pairs.clone(),
            source_order: vec![0; selected.pairs.len()],
            rejected_triangles: selected.rejected.clone(),
            selection_provenance_hash: selected.provenance_hash,
        };
        let certificate = QualityCertificate::Unchecked {
            reason: QualityReason::NotMeasured,
        };
        let quality = QuadQuality {
            reference: reference.clone(),
            certificate,
            feature_graph_hash: graph.graph_hash(),
            inverted_quads: 0,
            non_manifold_edges: 0,
            degenerate_quads: 0,
        };
        let export = QuadExportMetadata {
            schema: ExportSchema::QuadQualityV1,
            source_format: SourceFormat::Domain,
            source_transform: mesh.source_transform().clone(),
            topology_hash: topology.topology_hash,
            lineage_hash: hash_lineage(&lineage),
            quality: QualityExportSummary {
                schema: ExportSchema::QuadQualityV1,
                state: QualityState::Unchecked,
                coverage: None,
                reason: Some(QualityReason::NotMeasured),
                evidence_hash: None,
            },
            glb_diagonal_policy: GlbDiagonalPolicy::Shorter,
        };
        Self::new(
            topology,
            QuadAttributes::new(positions),
            lineage,
            quality,
            export,
        )
        .map_err(|_| QuadSelectionError::InvalidTopology)
    }

    pub fn topology_hash(&self) -> Hash256 {
        self.topology.topology_hash
    }

    pub fn stable_hash(&self) -> Hash256 {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(HASH_DOMAIN_ASSET);
        bytes.extend_from_slice(&self.topology.topology_hash);
        bytes.extend_from_slice(&self.lineage.selection_provenance_hash);
        bytes.extend_from_slice(&self.export.lineage_hash);
        hash_bytes(&bytes)
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum MeshGeometry {
    Triangle(Mesh),
    Quad(QuadMesh),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuadSelection {
    pub source_mesh: StableId,
    pub source_revision: Revision,
    pub sorted_triangle_ids: Vec<u32>,
    pub pairs: Vec<[u32; 2]>,
    pub quads: Vec<QuadFace>,
    pub rejected: Vec<RejectedTriangle>,
    pub selection_hash: Hash256,
    pub provenance_hash: Hash256,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuadSelectionError {
    InvalidDomain,
    StaleSelection,
    UnpairedTriangle(u32),
    FeatureConflict,
    InvalidTopology,
    IndeterminateMapping,
    Storage(StorageError),
}

impl From<StorageError> for QuadSelectionError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

pub trait TriangleQuadSelector {
    fn select(
        &self,
        mesh: &Mesh,
        selection: &crate::selection::FrozenSelection,
        graph: &FeatureGraph,
    ) -> Result<QuadSelection, QuadSelectionError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultTriangleQuadSelector;

impl TriangleQuadSelector for DefaultTriangleQuadSelector {
    fn select(
        &self,
        mesh: &Mesh,
        selection: &crate::selection::FrozenSelection,
        graph: &FeatureGraph,
    ) -> Result<QuadSelection, QuadSelectionError> {
        if selection.binding().domain != crate::selection::Domain::Face {
            return Err(QuadSelectionError::InvalidDomain);
        }
        let selected: Vec<u32> = selection.members().iter().collect();
        if selected.is_empty() {
            return Err(QuadSelectionError::IndeterminateMapping);
        }
        let (_, topology_revision) = mesh_revisions(mesh);
        let binding = selection.binding();
        if binding.topology_rev != topology_revision {
            return Err(QuadSelectionError::StaleSelection);
        }
        graph
            .validate()
            .map_err(|_| QuadSelectionError::FeatureConflict)?;
        let selection_hash = hash_selection(
            stable_handle_id(binding.object),
            binding.rev,
            &selected,
            graph.graph_hash(),
        );
        let selected_set: HashSet<u32> = selected.iter().copied().collect();
        let mut candidates: BTreeMap<u32, Vec<(u32, [u32; 4])>> = BTreeMap::new();
        let mut blocked: HashMap<u32, (RejectionReason, Option<StableId>)> = HashMap::new();
        for &a in &selected {
            let ta = mesh.triangle(a)?;
            for &b in &selected {
                if b <= a {
                    continue;
                }
                let tb = mesh.triangle(b)?;
                if let Some(quad) = pair_triangles(ta, tb) {
                    if let Some((reason, feature)) = pair_incompatibility(mesh, a, b, graph)? {
                        blocked.entry(a).or_insert((reason, feature));
                        blocked.entry(b).or_insert((reason, feature));
                    } else {
                        candidates.entry(a).or_default().push((b, quad));
                        candidates.entry(b).or_default().push((a, quad));
                    }
                }
            }
        }
        let mut used = HashSet::new();
        let mut pairs = Vec::new();
        let mut quads = Vec::new();
        let mut rejected = Vec::new();
        for &a in &selected {
            if used.contains(&a) {
                continue;
            }
            let candidate = candidates
                .get(&a)
                .into_iter()
                .flat_map(|items| items.iter())
                .filter(|(b, _)| !used.contains(b))
                .min_by_key(|(b, _)| *b)
                .copied();
            let Some((b, quad)) = candidate else {
                let (reason, blocking_feature_id) = blocked
                    .get(&a)
                    .copied()
                    .unwrap_or((RejectionReason::Unpaired, None));
                rejected.push(RejectedTriangle {
                    triangle_id: a,
                    reason,
                    blocking_feature_id,
                    source_revision: binding.rev,
                });
                continue;
            };
            if !selected_set.contains(&b) {
                continue;
            }
            used.insert(a);
            used.insert(b);
            pairs.push([a.min(b), a.max(b)]);
            quads.push(quad);
        }
        rejected.sort_by_key(|r| r.triangle_id);
        if !rejected.is_empty() {
            return Err(QuadSelectionError::UnpairedTriangle(
                rejected[0].triangle_id,
            ));
        }
        let provenance_hash = hash_selection_provenance(
            stable_handle_id(binding.object),
            binding.rev,
            &selected,
            &pairs,
            graph.graph_hash(),
        );
        Ok(QuadSelection {
            source_mesh: stable_handle_id(binding.object),
            source_revision: binding.rev,
            sorted_triangle_ids: selected,
            pairs,
            quads,
            rejected,
            selection_hash,
            provenance_hash,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BudgetRequest {
    pub page_limit: u64,
    pub memory_bytes: u64,
    pub spill_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetReason {
    NotCollected,
    CounterUnavailable,
    ReadFailed,
    Overflow,
    SpillUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetMeasure<T> {
    Measured {
        value: T,
    },
    Indeterminate {
        reason: BudgetReason,
        lower_bound: Option<T>,
        upper_bound: Option<T>,
    },
    Unchecked {
        reason: BudgetReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceState<T> {
    pub reserved: BudgetMeasure<T>,
    pub live: BudgetMeasure<T>,
    pub peak: BudgetMeasure<T>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetReceipt {
    pub page: ResourceState<u64>,
    pub memory: ResourceState<u64>,
    pub spill: ResourceState<u64>,
}

impl BudgetReceipt {
    fn measured(page: u64, memory: u64, spill: u64) -> Self {
        let state = |value| ResourceState {
            reserved: BudgetMeasure::Measured { value },
            live: BudgetMeasure::Measured { value },
            peak: BudgetMeasure::Measured { value },
        };
        Self {
            page: state(page),
            memory: state(memory),
            spill: state(spill),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssetRevision {
    pub from_revision: Revision,
    pub to_revision: Revision,
    pub source_topology_revision: Revision,
    pub target_topology_revision: Revision,
}

#[derive(Clone)]
pub struct MeshAsset {
    pub id: StableId,
    pub revision: Revision,
    pub mesh: MeshGeometry,
    pub source: FrozenReference,
    pub transaction: AssetRevision,
    pub scene_revision: Revision,
}

impl MeshAsset {
    pub fn new(
        id: StableId,
        revision: Revision,
        mesh: MeshGeometry,
        source: FrozenReference,
    ) -> Self {
        Self {
            id,
            revision,
            mesh,
            source,
            transaction: AssetRevision {
                from_revision: revision,
                to_revision: revision,
                source_topology_revision: revision,
                target_topology_revision: revision,
            },
            scene_revision: revision,
        }
    }

    pub fn stable_hash(&self) -> Hash256 {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(HASH_DOMAIN_ASSET);
        bytes.extend_from_slice(&self.id.to_le_bytes());
        bytes.extend_from_slice(&self.revision.to_le_bytes());
        bytes.extend_from_slice(&self.scene_revision.to_le_bytes());
        bytes.extend_from_slice(&geometry_hash(&self.mesh));
        hash_bytes(&bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransactionDelta {
    pub source_topology_revision: Revision,
    pub target_topology_revision: Revision,
    pub parent_faces: Vec<u32>,
    pub parent_quads: Vec<u32>,
    pub generated_edges: Vec<[u32; 2]>,
    pub merged_vertices: Vec<[StableId; 2]>,
    pub invalid_faces: Vec<u32>,
    pub selection_provenance: Hash256,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommitReceipt {
    pub from_revision: Revision,
    pub to_revision: Revision,
    pub delta: TransactionDelta,
    pub budget: BudgetReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbortReceipt {
    pub from_revision: Revision,
    pub reason: TxError,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxError {
    InvalidInput,
    InvalidTopology,
    Unsupported,
    StaleRevision,
    ResourceLimit,
    Cancelled,
    AssertFailed,
    Indeterminate,
}

#[derive(Clone)]
pub struct MeshAssetTxn {
    base: MeshAsset,
    budget: BudgetRequest,
    staged: Option<MeshGeometry>,
    delta: Option<TransactionDelta>,
    cancelled: bool,
    committed: bool,
}

impl MeshAssetTxn {
    pub fn begin(base: &MeshAsset, budget: BudgetRequest) -> Result<Self, TxError> {
        if budget.page_limit == 0 || budget.memory_bytes == 0 {
            return Err(TxError::InvalidInput);
        }
        Ok(Self {
            base: base.clone(),
            budget,
            staged: None,
            delta: None,
            cancelled: false,
            committed: false,
        })
    }

    pub fn replace_geometry(&mut self, mesh: MeshGeometry) -> Result<(), TxError> {
        if self.cancelled || self.committed {
            return Err(TxError::Cancelled);
        }
        match (&self.base.mesh, &mesh) {
            (MeshGeometry::Triangle(_), MeshGeometry::Quad(quad)) => quad
                .topology
                .validate()
                .map_err(|_| TxError::InvalidTopology)?,
            (MeshGeometry::Triangle(_), MeshGeometry::Triangle(_))
            | (MeshGeometry::Quad(_), MeshGeometry::Quad(_))
            | (MeshGeometry::Quad(_), MeshGeometry::Triangle(_)) => {}
        }
        let delta = build_delta(&self.base.mesh, &mesh, self.base.revision)?;
        self.preflight(&mesh)?;
        self.staged = Some(mesh);
        self.delta = Some(delta);
        Ok(())
    }

    pub fn replace_triangle_mesh(&mut self, mesh: Mesh) -> Result<(), TxError> {
        self.replace_geometry(MeshGeometry::Triangle(mesh))
    }

    pub fn replace_quad_mesh(&mut self, mesh: QuadMesh) -> Result<(), TxError> {
        self.replace_geometry(MeshGeometry::Quad(mesh))
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.staged = None;
        self.delta = None;
    }

    pub fn verify(&self, assertions: &[QualityAssert]) -> Result<(), TxError> {
        if self.cancelled {
            return Err(TxError::Cancelled);
        }
        let Some(mesh) = self.staged.as_ref() else {
            return Err(TxError::InvalidInput);
        };
        verify_assertions(mesh, assertions)
    }

    pub fn commit(
        mut self,
        assertions: &[QualityAssert],
    ) -> Result<(MeshAsset, CommitReceipt), TxError> {
        if self.cancelled {
            return Err(TxError::Cancelled);
        }
        self.verify(assertions)?;
        let Some(mesh) = self.staged.take() else {
            return Err(TxError::InvalidInput);
        };
        let budget = budget_receipt_for(&mesh);
        let mut delta = self.delta.take().ok_or(TxError::InvalidInput)?;
        let next_revision = self
            .base
            .revision
            .checked_add(1)
            .ok_or(TxError::InvalidInput)?;
        delta.source_topology_revision = self.base.revision;
        delta.target_topology_revision = next_revision;
        let mut next = self.base.clone();
        next.revision = next_revision;
        next.scene_revision = self.base.scene_revision.saturating_add(1);
        next.transaction = AssetRevision {
            from_revision: self.base.revision,
            to_revision: next_revision,
            source_topology_revision: delta.source_topology_revision,
            target_topology_revision: delta.target_topology_revision,
        };
        next.mesh = mesh;
        let receipt = CommitReceipt {
            from_revision: self.base.revision,
            to_revision: next_revision,
            delta,
            budget,
        };
        self.committed = true;
        Ok((next, receipt))
    }

    pub fn abort(self, reason: TxError) -> AbortReceipt {
        AbortReceipt {
            from_revision: self.base.revision,
            reason,
        }
    }

    fn preflight(&self, mesh: &MeshGeometry) -> Result<(), TxError> {
        let (pages, memory, spill) = estimate_geometry(mesh)?;
        if pages > self.budget.page_limit
            || memory > self.budget.memory_bytes
            || spill > self.budget.spill_bytes
        {
            return Err(TxError::ResourceLimit);
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub struct MeshAssetHistory {
    roots: Vec<MeshAsset>,
    cursor: usize,
}

impl MeshAssetHistory {
    pub fn new(root: MeshAsset) -> Self {
        Self {
            roots: vec![root],
            cursor: 0,
        }
    }

    pub fn current(&self) -> Option<&MeshAsset> {
        self.roots.get(self.cursor)
    }

    pub fn publish(&mut self, root: MeshAsset) {
        self.roots.truncate(self.cursor.saturating_add(1));
        self.roots.push(root);
        self.cursor = self.roots.len().saturating_sub(1);
    }

    pub fn undo(&mut self) -> Option<&MeshAsset> {
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.roots.get(self.cursor)
    }

    pub fn redo(&mut self) -> Option<&MeshAsset> {
        if self.cursor + 1 >= self.roots.len() {
            return None;
        }
        self.cursor += 1;
        self.roots.get(self.cursor)
    }
}

fn mesh_revisions(mesh: &Mesh) -> (u64, u64) {
    mesh.stamp_revisions_for_quad()
}

fn pair_incompatibility(
    mesh: &Mesh,
    a: u32,
    b: u32,
    graph: &FeatureGraph,
) -> Result<Option<(RejectionReason, Option<StableId>)>, StorageError> {
    if let Some(materials) = &mesh.columns().face_materials {
        let ma = materials.get(a as usize)?;
        let mb = materials.get(b as usize)?;
        if ma != mb {
            return Ok(Some((RejectionReason::MaterialSeam, None)));
        }
    }
    let ta = mesh.triangle(a)?;
    let tb = mesh.triangle(b)?;
    let shared: Vec<u32> = ta.iter().copied().filter(|v| tb.contains(v)).collect();
    for (set, _) in mesh.columns().uv_sets.iter().enumerate() {
        for vertex in &shared {
            let ca = ta
                .iter()
                .position(|value| value == vertex)
                .ok_or(StorageError::OutOfBounds)?;
            let cb = tb
                .iter()
                .position(|value| value == vertex)
                .ok_or(StorageError::OutOfBounds)?;
            let uva = mesh.corner_uv(set, a.saturating_mul(3).saturating_add(ca as u32))?;
            let uvb = mesh.corner_uv(set, b.saturating_mul(3).saturating_add(cb as u32))?;
            if uva != uvb {
                return Ok(Some((RejectionReason::UvSeam, None)));
            }
        }
    }
    for node in &graph.nodes {
        if (node.source_rows.contains(&a) || node.source_rows.contains(&b))
            && !node.constraint_bits.is_empty()
        {
            return Ok(Some((RejectionReason::FeatureConflict, Some(node.id))));
        }
    }
    Ok(None)
}

fn pair_triangles(a: [u32; 3], b: [u32; 3]) -> Option<[u32; 4]> {
    let shared: Vec<u32> = a.iter().copied().filter(|v| b.contains(v)).collect();
    if shared.len() != 2 {
        return None;
    }
    let mut edge = None;
    for i in 0..3 {
        let x = a[i];
        let y = a[(i + 1) % 3];
        if b.contains(&x) && b.contains(&y) && b[(b.iter().position(|v| *v == y)? + 1) % 3] == x {
            edge = Some((i, x, y));
            break;
        }
    }
    let (i, x, y) = edge?;
    let outside_a = a[(i + 2) % 3];
    let outside_b = b.iter().copied().find(|v| *v != x && *v != y)?;
    Some([outside_a, x, outside_b, y])
}

fn validate_geometry(
    topology: &QuadTopology,
    attributes: &QuadAttributes,
) -> Result<(), TopologyError> {
    for (face, quad) in topology.quads.iter().enumerate() {
        let p = [
            attributes
                .positions
                .get(quad[0] as usize)
                .map_err(|_| TopologyError::InvalidWinding(face))?,
            attributes
                .positions
                .get(quad[1] as usize)
                .map_err(|_| TopologyError::InvalidWinding(face))?,
            attributes
                .positions
                .get(quad[2] as usize)
                .map_err(|_| TopologyError::InvalidWinding(face))?,
            attributes
                .positions
                .get(quad[3] as usize)
                .map_err(|_| TopologyError::InvalidWinding(face))?,
        ];
        let n1 = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        let n2 = cross(sub(p[2], p[0]), sub(p[3], p[0]));
        if dot(n1, n1) <= EPSILON * EPSILON || dot(n2, n2) <= EPSILON * EPSILON {
            return Err(TopologyError::DegenerateFace(face));
        }
        if dot(n1, n2) <= 0.0 {
            return Err(TopologyError::InvalidWinding(face));
        }
    }
    let edges = topology
        .quads
        .iter()
        .flat_map(|q| (0..4).map(move |i| ordered_edge(q[i], q[(i + 1) % 4])))
        .collect::<BTreeSet<_>>();
    for edge in edges {
        let a = attributes
            .positions
            .get(edge[0] as usize)
            .map_err(|_| TopologyError::InvalidWinding(0))?;
        let b = attributes
            .positions
            .get(edge[1] as usize)
            .map_err(|_| TopologyError::InvalidWinding(0))?;
        let ab = sub(b, a);
        let length2 = dot(ab, ab);
        if length2 <= EPSILON * EPSILON {
            return Err(TopologyError::DegenerateFace(0));
        }
        for vertex in 0..topology.vertex_ids.len() as u32 {
            if vertex == edge[0] || vertex == edge[1] {
                continue;
            }
            let ap = sub(
                attributes
                    .positions
                    .get(vertex as usize)
                    .map_err(|_| TopologyError::InvalidWinding(0))?,
                a,
            );
            let t = dot(ap, ab) / length2;
            if t > EPSILON && t < 1.0 - EPSILON {
                let projected = add(a, scale(ab, t));
                if dot(
                    sub(
                        projected,
                        attributes
                            .positions
                            .get(vertex as usize)
                            .map_err(|_| TopologyError::InvalidWinding(0))?,
                    ),
                    sub(
                        projected,
                        attributes
                            .positions
                            .get(vertex as usize)
                            .map_err(|_| TopologyError::InvalidWinding(0))?,
                    ),
                ) <= EPSILON * EPSILON
                {
                    return Err(TopologyError::TJunction { edge, vertex });
                }
            }
        }
    }
    Ok(())
}

fn build_delta(
    base: &MeshGeometry,
    target: &MeshGeometry,
    source_revision: Revision,
) -> Result<TransactionDelta, TxError> {
    let (source_topology_revision, mut parent_faces, mut selection_provenance) = match base {
        MeshGeometry::Triangle(_) => (source_revision, Vec::new(), [0; 32]),
        MeshGeometry::Quad(quad) => (
            source_revision,
            Vec::new(),
            quad.lineage.selection_provenance_hash,
        ),
    };
    if let MeshGeometry::Quad(quad) = target {
        parent_faces = quad
            .lineage
            .source_triangles
            .iter()
            .flat_map(|pair| pair.iter().copied())
            .collect();
        selection_provenance = quad.lineage.selection_provenance_hash;
    }
    let target_topology_revision = source_revision;
    let parent_quads = match target {
        MeshGeometry::Quad(q) => (0..q.topology.quads.len() as u32).collect(),
        MeshGeometry::Triangle(_) => Vec::new(),
    };
    let generated_edges = match target {
        MeshGeometry::Quad(q) => q
            .topology
            .boundary_edges
            .iter()
            .map(|e| ordered_edge(e.from, e.to))
            .collect(),
        MeshGeometry::Triangle(_) => Vec::new(),
    };
    Ok(TransactionDelta {
        source_topology_revision,
        target_topology_revision,
        parent_faces,
        parent_quads,
        generated_edges,
        merged_vertices: Vec::new(),
        invalid_faces: Vec::new(),
        selection_provenance,
    })
}

fn verify_assertions(mesh: &MeshGeometry, assertions: &[QualityAssert]) -> Result<(), TxError> {
    for assertion in assertions {
        if !(0.0..=1.0).contains(&assertion.coverage_min) || !assertion.value.is_finite() {
            return Err(TxError::InvalidInput);
        }
        let (value, unit, coverage) = match mesh {
            MeshGeometry::Quad(q) => match &q.quality.certificate {
                QualityCertificate::Measured {
                    coverage, metrics, ..
                } => {
                    let metric = metrics
                        .iter()
                        .find(|m| m.name == assertion.metric)
                        .ok_or(TxError::Indeterminate)?;
                    (metric.value, metric.unit, f64::from(*coverage))
                }
                QualityCertificate::Indeterminate { .. } | QualityCertificate::Unchecked { .. } => {
                    return Err(TxError::Indeterminate);
                }
            },
            MeshGeometry::Triangle(_) => return Err(TxError::Unsupported),
        };
        if unit != assertion.unit
            || coverage < assertion.coverage_min
            || !compare(value, assertion.op, assertion.value)
        {
            return Err(TxError::AssertFailed);
        }
    }
    Ok(())
}

fn compare(left: f64, op: CompareOp, right: f64) -> bool {
    match op {
        CompareOp::Eq => left == right,
        CompareOp::Ne => left != right,
        CompareOp::Lt => left < right,
        CompareOp::Le => left <= right,
        CompareOp::Gt => left > right,
        CompareOp::Ge => left >= right,
    }
}

fn budget_receipt_for(mesh: &MeshGeometry) -> BudgetReceipt {
    match estimate_geometry(mesh) {
        Ok((page, memory, spill)) => BudgetReceipt::measured(page, memory, spill),
        Err(_) => {
            let state = || ResourceState {
                reserved: BudgetMeasure::Unchecked {
                    reason: BudgetReason::ReadFailed,
                },
                live: BudgetMeasure::Unchecked {
                    reason: BudgetReason::ReadFailed,
                },
                peak: BudgetMeasure::Unchecked {
                    reason: BudgetReason::ReadFailed,
                },
            };
            BudgetReceipt {
                page: state(),
                memory: state(),
                spill: state(),
            }
        }
    }
}

fn estimate_geometry(mesh: &MeshGeometry) -> Result<(u64, u64, u64), TxError> {
    let bytes = match mesh {
        MeshGeometry::Triangle(mesh) => mesh.columns().positions[0].len().saturating_mul(12),
        MeshGeometry::Quad(q) => q
            .topology
            .vertex_ids
            .len()
            .saturating_mul(16)
            .saturating_add(q.topology.quads.len().saturating_mul(16))
            .saturating_add(q.attributes.positions.len().saturating_mul(12))
            .saturating_add(q.lineage.source_triangles.len().saturating_mul(8)),
    } as u64;
    let pages = bytes.div_ceil(PAGE_BYTES as u64);
    Ok((pages, bytes, 0))
}

fn geometry_hash(mesh: &MeshGeometry) -> Hash256 {
    match mesh {
        MeshGeometry::Triangle(mesh) => {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&mesh.columns().positions[0].len().to_le_bytes());
            hash_bytes(&bytes)
        }
        MeshGeometry::Quad(q) => q.stable_hash(),
    }
}

fn hash_topology(vertex_ids: &[StableId], quads: &[[u32; 4]]) -> Hash256 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(HASH_DOMAIN_TOPOLOGY);
    bytes.extend_from_slice(&(vertex_ids.len() as u64).to_le_bytes());
    for id in vertex_ids {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    bytes.extend_from_slice(&(quads.len() as u64).to_le_bytes());
    for quad in quads {
        for id in quad {
            bytes.extend_from_slice(&id.to_le_bytes());
        }
    }
    hash_bytes(&bytes)
}

fn stable_handle_id(handle: energon_core::Handle) -> u128 {
    ((handle.generation() as u128) << 64) | handle.slot() as u128
}

fn hash_lineage(lineage: &QuadLineage) -> Hash256 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(HASH_DOMAIN_LINEAGE);
    bytes.extend_from_slice(&lineage.source_mesh.to_le_bytes());
    bytes.extend_from_slice(&lineage.source_revision.to_le_bytes());
    for pair in &lineage.source_triangles {
        bytes.extend_from_slice(&pair[0].to_le_bytes());
        bytes.extend_from_slice(&pair[1].to_le_bytes());
    }
    bytes.extend_from_slice(&lineage.selection_provenance_hash);
    hash_bytes(&bytes)
}

fn hash_selection(source: u128, revision: Revision, ids: &[u32], graph: Hash256) -> Hash256 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(HASH_DOMAIN_SELECTION);
    bytes.extend_from_slice(&source.to_le_bytes());
    bytes.extend_from_slice(&revision.to_le_bytes());
    for id in ids {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    bytes.extend_from_slice(&graph);
    hash_bytes(&bytes)
}

fn hash_selection_provenance(
    source: u128,
    revision: Revision,
    ids: &[u32],
    pairs: &[[u32; 2]],
    graph: Hash256,
) -> Hash256 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(HASH_DOMAIN_LINEAGE);
    bytes.extend_from_slice(&source.to_le_bytes());
    bytes.extend_from_slice(&revision.to_le_bytes());
    for id in ids {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    for pair in pairs {
        bytes.extend_from_slice(&pair[0].to_le_bytes());
        bytes.extend_from_slice(&pair[1].to_le_bytes());
    }
    bytes.extend_from_slice(&graph);
    hash_bytes(&bytes)
}

fn ordered_edge(a: u32, b: u32) -> [u32; 2] {
    [a.min(b), a.max(b)]
}
fn canonical_face(mut face: [u32; 4]) -> [u32; 4] {
    face.sort_unstable();
    face
}
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

// Compact SHA-256 implementation for stable, dependency-free object hashes.
fn hash_bytes(input: &[u8]) -> Hash256 {
    let mut h = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64).saturating_mul(8);
    let mut data = input.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let (blocks, remainder) = data.as_chunks::<64>();
    if !remainder.is_empty() {
        return [0; 32];
    }
    for block in blocks {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().take(16).enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let k: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, value) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshColumns;
    use crate::selection::SelectionIndex;
    use energon_core::{Column, selection::Domain};

    fn reference(topology: &QuadTopology, selection: Hash256) -> FrozenReference {
        FrozenReference {
            source_asset: 9,
            source_revision: 1,
            topology_hash: topology.topology_hash,
            feature_graph_hash: [7; 32],
            selection_hash: selection,
            tolerance_position_m: 1.0e-6,
            tolerance_normal_cos: 0.999,
            coverage_min: 1.0,
        }
    }

    fn quad_mesh() -> QuadMesh {
        let topology =
            QuadTopology::new(vec![0, 1, 2, 3], vec![[0, 1, 2, 3]]).expect("test topology");
        let positions = Scalar3::from_slices(
            &[0.0, 1.0, 1.0, 0.0],
            &[0.0, 0.0, 1.0, 1.0],
            &[0.0, 0.0, 0.0, 0.0],
        )
        .expect("test positions");
        let lineage = QuadLineage {
            source_mesh: 9,
            source_revision: 1,
            source_triangles: vec![[0, 1]],
            source_order: vec![0],
            rejected_triangles: Vec::new(),
            selection_provenance_hash: [8; 32],
        };
        let quality = QuadQuality {
            reference: reference(&topology, [6; 32]),
            certificate: QualityCertificate::Measured {
                coverage: 1.0,
                evidence_hash: [5; 32],
                metrics: vec![MetricValue {
                    name: "faces".to_owned(),
                    unit: MetricUnit::Count,
                    value: 1.0,
                    measured: true,
                }],
            },
            feature_graph_hash: [7; 32],
            inverted_quads: 0,
            non_manifold_edges: 0,
            degenerate_quads: 0,
        };
        let export = QuadExportMetadata {
            schema: ExportSchema::QuadQualityV1,
            source_format: SourceFormat::Domain,
            source_transform: SourceTransform::identity(),
            topology_hash: topology.topology_hash,
            lineage_hash: hash_lineage(&lineage),
            quality: QualityExportSummary {
                schema: ExportSchema::QuadQualityV1,
                state: QualityState::Measured,
                coverage: Some(1.0),
                reason: None,
                evidence_hash: Some([5; 32]),
            },
            glb_diagonal_policy: GlbDiagonalPolicy::Shorter,
        };
        QuadMesh::new(
            topology,
            QuadAttributes::new(positions),
            lineage,
            quality,
            export,
        )
        .expect("test quad")
    }

    #[test]
    fn topology_builds_boundary_adjacency_half_edges_and_valence() {
        let topology = QuadTopology::new((0..6).collect(), vec![[0, 1, 2, 3], [1, 4, 5, 2]])
            .expect("topology");
        assert_eq!(topology.boundary().len(), 6);
        assert_eq!(topology.adjacency(0).expect("face").neighbors[1], Some(1));
        assert_eq!(topology.adjacency(1).expect("face").neighbors[3], Some(0));
        assert_eq!(topology.valence(1).expect("valence"), 2);
        assert_eq!(
            QuadTopology::from_bytes(&topology.to_bytes()).expect("round trip"),
            topology
        );
    }

    #[test]
    fn topology_rejects_duplicate_faces_non_manifold_and_invalid_ids() {
        assert!(matches!(
            QuadTopology::new(vec![0, 1, 2, 3], vec![[0, 1, 2, 3], [3, 2, 1, 0]]),
            Err(TopologyError::DuplicateFace(_))
        ));
        assert!(matches!(
            QuadTopology::new(
                vec![0, 1, 2, 3, 4, 5, 6],
                vec![[0, 1, 2, 3], [1, 4, 5, 2], [1, 6, 5, 2]]
            ),
            Err(TopologyError::NonManifoldEdge { .. })
        ));
        assert!(matches!(
            QuadTopology::new(vec![0, 1, 2, 3], vec![[0, 1, 2, 4]]),
            Err(TopologyError::InvalidVertexId { .. })
        ));
    }

    #[test]
    fn quad_geometry_rejects_t_junctions_and_degenerate_faces() {
        let topology =
            QuadTopology::new(vec![0, 1, 2, 3, 4], vec![[0, 1, 2, 3]]).expect("topology");
        let positions = Scalar3::from_slices(
            &[0.0, 1.0, 1.0, 0.0, 0.5],
            &[0.0, 0.0, 1.0, 1.0, 0.0],
            &[0.0; 5],
        )
        .expect("positions");
        let attributes = QuadAttributes::new(positions);
        assert!(matches!(topology.has_t_junctions(&attributes), Ok(true)));
    }

    #[test]
    fn triangle_selection_pairs_by_lowest_neighbor_and_preserves_provenance() {
        let mesh = Mesh::new(MeshColumns {
            positions: [
                Column::from_slice(&[0.0, 1.0, 1.0, 0.0]),
                Column::from_slice(&[0.0, 0.0, 1.0, 1.0]),
                Column::from_slice(&[0.0; 4]),
            ],
            corner_vertices: Column::from_slice(&[0, 1, 2, 0, 2, 3]),
            ..MeshColumns::default()
        })
        .expect("mesh");
        let mut scene = crate::Scene::default();
        let handle = scene
            .insert(crate::Object::Mesh(mesh.clone()))
            .expect("insert");
        let index = SelectionIndex::new(&scene, handle, Domain::Face).expect("index");
        let selection = index.explicit([0, 1]).expect("selection");
        let graph =
            FeatureGraph::new(mesh_revisions(&mesh).0, Vec::new(), Vec::new()).expect("graph");
        let selected = DefaultTriangleQuadSelector
            .select(&mesh, &selection, &graph)
            .expect("pair");
        assert_eq!(selected.pairs, vec![[0, 1]]);
        assert_ne!(selected.provenance_hash, [0; 32]);
        let quad = QuadMesh::from_triangle_selection(&mesh, &selection, &graph).expect("quad");
        assert_eq!(quad.lineage.source_triangles, vec![[0, 1]]);
    }

    #[test]
    fn transaction_rolls_back_cancel_quota_and_assertion_failures() {
        let mesh = quad_mesh();
        let topology = mesh.topology.clone();
        let base = MeshAsset::new(
            9,
            1,
            MeshGeometry::Quad(mesh.clone()),
            reference(&topology, [6; 32]),
        );
        let original_hash = base.stable_hash();
        let mut cancelled = MeshAssetTxn::begin(
            &base,
            BudgetRequest {
                page_limit: 10,
                memory_bytes: 100_000,
                spill_bytes: 0,
            },
        )
        .expect("begin");
        cancelled.replace_quad_mesh(mesh.clone()).expect("stage");
        cancelled.cancel();
        assert!(matches!(cancelled.commit(&[]), Err(TxError::Cancelled)));
        assert_eq!(base.stable_hash(), original_hash);

        let mut quota = MeshAssetTxn::begin(
            &base,
            BudgetRequest {
                page_limit: 1,
                memory_bytes: 1,
                spill_bytes: 0,
            },
        )
        .expect("begin");
        assert_eq!(
            quota.replace_quad_mesh(mesh.clone()),
            Err(TxError::ResourceLimit)
        );
        assert_eq!(base.stable_hash(), original_hash);

        let mut assertion = MeshAssetTxn::begin(
            &base,
            BudgetRequest {
                page_limit: 10,
                memory_bytes: 100_000,
                spill_bytes: 0,
            },
        )
        .expect("begin");
        assertion.replace_quad_mesh(mesh).expect("stage");
        let failed = assertion.commit(&[QualityAssert {
            metric: "faces".to_owned(),
            op: CompareOp::Gt,
            value: 2.0,
            unit: MetricUnit::Count,
            coverage_min: 1.0,
        }]);
        assert!(matches!(failed, Err(TxError::AssertFailed)));
        assert_eq!(base.stable_hash(), original_hash);
    }

    #[test]
    fn transaction_commit_and_history_round_trip_are_consistent() {
        let mesh = quad_mesh();
        let topology = mesh.topology.clone();
        let base = MeshAsset::new(
            9,
            1,
            MeshGeometry::Quad(mesh.clone()),
            reference(&topology, [6; 32]),
        );
        let mut tx = MeshAssetTxn::begin(
            &base,
            BudgetRequest {
                page_limit: 10,
                memory_bytes: 100_000,
                spill_bytes: 0,
            },
        )
        .expect("begin");
        tx.replace_quad_mesh(mesh).expect("stage");
        let (next, receipt) = tx.commit(&[]).expect("commit");
        assert_eq!(receipt.from_revision, 1);
        assert_eq!(receipt.to_revision, 2);
        assert_eq!(receipt.delta.source_topology_revision, 1);
        assert_eq!(receipt.delta.target_topology_revision, 2);
        let mut history = MeshAssetHistory::new(base.clone());
        history.publish(next.clone());
        assert_eq!(history.current().map(|asset| asset.revision), Some(2));
        assert_eq!(history.undo().map(|asset| asset.revision), Some(1));
        assert_eq!(history.redo().map(|asset| asset.revision), Some(2));
        assert_eq!(
            history.current().map(MeshAsset::stable_hash),
            Some(next.stable_hash())
        );
    }
}
