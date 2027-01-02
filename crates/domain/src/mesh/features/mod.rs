//! Stable FeatureGraph data model used by mesh operations.
//!
//! The graph is deliberately self-contained. Its canonical byte encoding and hash do not
//! depend on Rust's `Hash`, platform byte order, allocation order, or thread scheduling.

use crate::{
    Mesh,
    selection::{Domain, FrozenSelection},
};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

pub type StableId = u128;
pub type Revision = u64;
pub type Hash256 = [u8; 32];

const HASH_DOMAIN: &[u8] = b"energon.feature-graph.v1";
const WIRE_MAGIC: &[u8; 4] = b"EGRF";
const WIRE_VERSION: u16 = 1;
const MAX_ITEMS: usize = 1_000_000;
const DEFAULT_SHARP_ANGLE_DEGREES: f64 = 35.0;

/// Feature classes are assigned a stable rank for canonical ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum FeatureKind {
    Boundary = 0,
    SharpEdge = 1,
    Corner = 2,
    MaterialSeam = 3,
    UvSeam = 4,
    RepairBarrier = 5,
    Patch = 6,
    UserMark = 7,
}

impl FeatureKind {
    pub const fn rank(self) -> u8 {
        self as u8
    }

    fn from_rank(rank: u8) -> Result<Self, FeatureGraphError> {
        match rank {
            0 => Ok(Self::Boundary),
            1 => Ok(Self::SharpEdge),
            2 => Ok(Self::Corner),
            3 => Ok(Self::MaterialSeam),
            4 => Ok(Self::UvSeam),
            5 => Ok(Self::RepairBarrier),
            6 => Ok(Self::Patch),
            7 => Ok(Self::UserMark),
            _ => Err(FeatureGraphError::UnknownFeatureKind(rank)),
        }
    }
}

/// Relations are assigned a stable rank for canonical ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FeatureRelation {
    Adjacent = 0,
    Contains = 1,
    Blocks = 2,
    DerivedFrom = 3,
    PairedWith = 4,
}

impl FeatureRelation {
    pub const fn rank(self) -> u8 {
        self as u8
    }

    fn from_rank(rank: u8) -> Result<Self, FeatureGraphError> {
        match rank {
            0 => Ok(Self::Adjacent),
            1 => Ok(Self::Contains),
            2 => Ok(Self::Blocks),
            3 => Ok(Self::DerivedFrom),
            4 => Ok(Self::PairedWith),
            _ => Err(FeatureGraphError::UnknownFeatureRelation(rank)),
        }
    }
}

/// Constraint flags from RFC 2.1. Bits 8..=63 are reserved and rejected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ConstraintBits(pub u64);

impl ConstraintBits {
    pub const BOUNDARY: Self = Self(1 << 0);
    pub const SHARP: Self = Self(1 << 1);
    pub const UV_SEAM: Self = Self(1 << 2);
    pub const MATERIAL_SEAM: Self = Self(1 << 3);
    pub const REPAIR_BARRIER: Self = Self(1 << 4);
    pub const USER_MARK: Self = Self(1 << 5);
    pub const PATCH_LIMIT: Self = Self(1 << 6);
    pub const LINEAGE_REQUIRED: Self = Self(1 << 7);
    pub const KNOWN_MASK: u64 = (1 << 8) - 1;

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn from_bits(bits: u64) -> Result<Self, FeatureGraphError> {
        if bits & !Self::KNOWN_MASK != 0 {
            return Err(FeatureGraphError::UnknownConstraintBits {
                bits: bits & !Self::KNOWN_MASK,
            });
        }
        Ok(Self(bits))
    }

    pub fn insert(&mut self, other: Self) -> Result<(), FeatureGraphError> {
        let value = self.0 | other.0;
        *self = Self::from_bits(value)?;
        Ok(())
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UserMark {
    pub mark_id: StableId,
    pub priority: u8,
    pub source_revision: Revision,
    pub hash: Hash256,
}

impl UserMark {
    pub const PRIORITY: u8 = 255;

    pub const fn new(mark_id: StableId, source_revision: Revision, hash: Hash256) -> Self {
        Self {
            mark_id,
            priority: Self::PRIORITY,
            source_revision,
            hash,
        }
    }

    fn validate(&self) -> Result<(), FeatureGraphError> {
        if self.priority != Self::PRIORITY {
            return Err(FeatureGraphError::InvalidUserMarkPriority {
                mark_id: self.mark_id,
                priority: self.priority,
            });
        }
        if self.hash == [0; 32] {
            return Err(FeatureGraphError::EmptyUserMarkHash(self.mark_id));
        }
        Ok(())
    }
}

/// A user mark attached to one or more physical mesh edges, faces, or vertices.
/// Marks are applied after all automatically detected features and therefore
/// always retain the RFC's highest-priority isolation semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshUserMark {
    pub mark: UserMark,
    pub edges: Vec<[u32; 2]>,
    pub faces: Vec<u32>,
    pub vertices: Vec<u32>,
}

impl Default for MeshUserMark {
    fn default() -> Self {
        Self {
            mark: UserMark::new(0, 0, [1; 32]),
            edges: Vec::new(),
            faces: Vec::new(),
            vertices: Vec::new(),
        }
    }
}

impl MeshUserMark {
    pub fn edge(mark: UserMark, edge: [u32; 2]) -> Self {
        Self {
            mark,
            edges: vec![edge],
            faces: Vec::new(),
            vertices: Vec::new(),
        }
    }

    pub fn face(mark: UserMark, face: u32) -> Self {
        Self {
            mark,
            edges: Vec::new(),
            faces: vec![face],
            vertices: Vec::new(),
        }
    }

    pub fn vertex(mark: UserMark, vertex: u32) -> Self {
        Self {
            mark,
            edges: Vec::new(),
            faces: Vec::new(),
            vertices: vec![vertex],
        }
    }

    fn validate(&self) -> Result<(), FeatureGraphError> {
        self.mark.validate()
    }
}

/// Controls Mesh-driven feature extraction. The default sharp-edge threshold
/// is the v1.0.1 value of 35 degrees.
#[derive(Clone, Debug, PartialEq)]
pub struct FeatureGraphBuildOptions {
    pub revision: Revision,
    pub sharp_angle_degrees: f64,
    pub detect_thin_walls: bool,
    pub thin_wall_distance_m: f64,
}

impl Default for FeatureGraphBuildOptions {
    fn default() -> Self {
        Self {
            revision: 0,
            sharp_angle_degrees: DEFAULT_SHARP_ANGLE_DEGREES,
            detect_thin_walls: true,
            thin_wall_distance_m: 0.,
        }
    }
}

impl FeatureGraphBuildOptions {
    pub fn with_revision(mut self, revision: Revision) -> Self {
        self.revision = revision;
        self
    }

    pub fn with_sharp_angle_degrees(mut self, degrees: f64) -> Self {
        self.sharp_angle_degrees = degrees;
        self
    }

    pub fn with_thin_wall_distance_m(mut self, distance_m: f64) -> Self {
        self.thin_wall_distance_m = distance_m;
        self
    }

    pub fn without_thin_walls(mut self) -> Self {
        self.detect_thin_walls = false;
        self
    }

    fn validate(&self) -> Result<(), FeatureGraphError> {
        if !self.sharp_angle_degrees.is_finite()
            || !(0.0..=180.0).contains(&self.sharp_angle_degrees)
        {
            return Err(FeatureGraphError::InvalidSharpAngle {
                degrees: self.sharp_angle_degrees,
            });
        }
        if !self.thin_wall_distance_m.is_finite() || self.thin_wall_distance_m < 0. {
            return Err(FeatureGraphError::InvalidThinWallDistance {
                distance_m: self.thin_wall_distance_m,
            });
        }
        Ok(())
    }
}

/// A maximal same-kind feature chain. Chains stop at a junction, preserving
/// deterministic splitting where three or more feature edges meet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureChain {
    pub kind: FeatureKind,
    pub node_ids: Vec<StableId>,
    pub edges: Vec<[u32; 2]>,
    pub junctions: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureNode {
    pub id: StableId,
    pub kind: FeatureKind,
    pub source_rows: Vec<u32>,
    pub constraint_bits: ConstraintBits,
    pub user_mark: Option<UserMark>,
}

impl FeatureNode {
    pub fn detected(
        id: StableId,
        kind: FeatureKind,
        source_rows: Vec<u32>,
        constraint_bits: ConstraintBits,
    ) -> Self {
        Self {
            id,
            kind,
            source_rows,
            constraint_bits,
            user_mark: None,
        }
    }

    pub fn user_mark(id: StableId, source_rows: Vec<u32>, mark: UserMark) -> Self {
        Self {
            id,
            kind: FeatureKind::UserMark,
            source_rows,
            constraint_bits: ConstraintBits::USER_MARK,
            user_mark: Some(mark),
        }
    }

    pub const fn is_user_mark(&self) -> bool {
        self.user_mark.is_some() || self.constraint_bits.contains(ConstraintBits::USER_MARK)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureEdge {
    pub id: StableId,
    pub from: StableId,
    pub to: StableId,
    pub relation: FeatureRelation,
    pub constraint_bits: ConstraintBits,
    pub user_mark: Option<UserMark>,
}

impl FeatureEdge {
    pub fn detected(
        id: StableId,
        from: StableId,
        to: StableId,
        relation: FeatureRelation,
        constraint_bits: ConstraintBits,
    ) -> Self {
        Self {
            id,
            from,
            to,
            relation,
            constraint_bits,
            user_mark: None,
        }
    }

    pub fn marked(
        id: StableId,
        from: StableId,
        to: StableId,
        relation: FeatureRelation,
        mark: UserMark,
    ) -> Self {
        Self {
            id,
            from,
            to,
            relation,
            constraint_bits: ConstraintBits::USER_MARK,
            user_mark: Some(mark),
        }
    }

    pub const fn is_user_mark(&self) -> bool {
        self.user_mark.is_some() || self.constraint_bits.contains(ConstraintBits::USER_MARK)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureGraph {
    pub revision: Revision,
    pub nodes: Vec<FeatureNode>,
    pub edges: Vec<FeatureEdge>,
    pub hash: Hash256,
}

/// A two-layer builder. Auto-detected features are collected first, then user marks are applied
/// as an immutable highest-priority layer before canonicalization.
#[derive(Clone, Debug, Default)]
pub struct FeatureGraphBuilder {
    revision: Revision,
    detected_nodes: Vec<FeatureNode>,
    detected_edges: Vec<FeatureEdge>,
    user_mark_nodes: Vec<(StableId, UserMark)>,
    user_mark_edges: Vec<(StableId, UserMark)>,
}

impl FeatureGraphBuilder {
    pub const fn new(revision: Revision) -> Self {
        Self {
            revision,
            detected_nodes: Vec::new(),
            detected_edges: Vec::new(),
            user_mark_nodes: Vec::new(),
            user_mark_edges: Vec::new(),
        }
    }

    pub fn from_mesh(
        mesh: &Mesh,
        selection: Option<&FrozenSelection>,
        user_marks: &[MeshUserMark],
    ) -> Result<FeatureGraph, FeatureGraphError> {
        FeatureGraph::from_mesh(mesh, selection, user_marks)
    }

    pub fn from_mesh_with_options(
        mesh: &Mesh,
        selection: Option<&FrozenSelection>,
        user_marks: &[MeshUserMark],
        options: FeatureGraphBuildOptions,
    ) -> Result<FeatureGraph, FeatureGraphError> {
        FeatureGraph::from_mesh_with_options(mesh, selection, user_marks, options)
    }

    pub fn add_detected_node(&mut self, node: FeatureNode) -> Result<(), FeatureGraphError> {
        if node.user_mark.is_some() || node.is_user_mark() {
            return Err(FeatureGraphError::UserMarkMustBeLayered);
        }
        node.constraint_bits.validate()?;
        self.detected_nodes.push(node);
        Ok(())
    }

    pub fn add_detected_edge(&mut self, edge: FeatureEdge) -> Result<(), FeatureGraphError> {
        if edge.user_mark.is_some() || edge.is_user_mark() {
            return Err(FeatureGraphError::UserMarkMustBeLayered);
        }
        edge.constraint_bits.validate()?;
        self.detected_edges.push(edge);
        Ok(())
    }

    pub fn add_user_mark_node(
        &mut self,
        node_id: StableId,
        mark: UserMark,
    ) -> Result<(), FeatureGraphError> {
        mark.validate()?;
        self.user_mark_nodes.push((node_id, mark));
        Ok(())
    }

    pub fn add_user_mark_edge(
        &mut self,
        edge_id: StableId,
        mark: UserMark,
    ) -> Result<(), FeatureGraphError> {
        mark.validate()?;
        self.user_mark_edges.push((edge_id, mark));
        Ok(())
    }

    pub fn build(self) -> Result<FeatureGraph, FeatureGraphError> {
        let mut nodes = self.detected_nodes;
        let mut edges = self.detected_edges;
        let node_ids: HashSet<StableId> = nodes.iter().map(|node| node.id).collect();
        let edge_ids: HashSet<StableId> = edges.iter().map(|edge| edge.id).collect();

        for (node_id, mark) in self.user_mark_nodes {
            if let Some(node) = nodes.iter_mut().find(|node| node.id == node_id) {
                apply_mark(&mut node.user_mark, &mut node.constraint_bits, mark)?;
            } else {
                nodes.push(FeatureNode::user_mark(node_id, Vec::new(), mark));
            }
        }
        for (edge_id, mark) in self.user_mark_edges {
            if let Some(edge) = edges.iter_mut().find(|edge| edge.id == edge_id) {
                apply_mark(&mut edge.user_mark, &mut edge.constraint_bits, mark)?;
            } else {
                return Err(FeatureGraphError::UserMarkTargetMissing(edge_id));
            }
        }

        // Keep these sets live in this layer so duplicate IDs introduced by layering are explicit.
        let _ = (node_ids, edge_ids);
        FeatureGraph::new(self.revision, nodes, edges)
    }
}

fn apply_mark(
    slot: &mut Option<UserMark>,
    bits: &mut ConstraintBits,
    mark: UserMark,
) -> Result<(), FeatureGraphError> {
    mark.validate()?;
    if let Some(existing) = slot
        && (existing.mark_id != mark.mark_id || existing.hash != mark.hash)
    {
        return Err(FeatureGraphError::MultipleUserMarks);
    }
    bits.insert(ConstraintBits::USER_MARK)?;
    *slot = Some(mark);
    Ok(())
}

impl FeatureGraph {
    pub fn new(
        revision: Revision,
        nodes: Vec<FeatureNode>,
        edges: Vec<FeatureEdge>,
    ) -> Result<Self, FeatureGraphError> {
        let mut graph = Self {
            revision,
            nodes,
            edges,
            hash: [0; 32],
        };
        graph.canonicalize_in_place()?;
        Ok(graph)
    }

    pub fn detect(
        revision: Revision,
        nodes: impl IntoIterator<Item = FeatureNode>,
        edges: impl IntoIterator<Item = FeatureEdge>,
    ) -> Result<Self, FeatureGraphError> {
        let mut builder = FeatureGraphBuilder::new(revision);
        for node in nodes {
            builder.add_detected_node(node)?;
        }
        for edge in edges {
            builder.add_detected_edge(edge)?;
        }
        builder.build()
    }

    /// Build a graph directly from a Mesh. The selection is consumed exactly
    /// as remesh consumes it. User marks are applied after automatic features.
    pub fn from_mesh(
        mesh: &Mesh,
        selection: Option<&FrozenSelection>,
        user_marks: &[MeshUserMark],
    ) -> Result<Self, FeatureGraphError> {
        let mut options = FeatureGraphBuildOptions::default();
        if let Some(selection) = selection {
            options.revision = selection.binding().rev;
        }
        Self::from_mesh_with_options(mesh, selection, user_marks, options)
    }

    pub fn from_mesh_with_options(
        mesh: &Mesh,
        selection: Option<&FrozenSelection>,
        user_marks: &[MeshUserMark],
        options: FeatureGraphBuildOptions,
    ) -> Result<Self, FeatureGraphError> {
        let selected = selected_faces(mesh, selection)?;
        Self::from_mesh_face_mask(mesh, &selected, user_marks, options)
    }

    /// Internal entry used by remesh after it has already validated its exact
    /// face mask. Keeping the mask here avoids manufacturing a selection that
    /// could acquire a different revision ticket.
    pub(crate) fn from_mesh_face_mask(
        mesh: &Mesh,
        selected: &[bool],
        user_marks: &[MeshUserMark],
        options: FeatureGraphBuildOptions,
    ) -> Result<Self, FeatureGraphError> {
        options.validate()?;
        for mark in user_marks {
            mark.validate()?;
        }
        let faces = mesh_faces(mesh, selected)?;
        let mut detected = BTreeMap::<MeshEdge, MeshFeatureMask>::new();
        let mut face_edges = HashMap::<u32, Vec<MeshEdge>>::new();
        let mut edge_sides = BTreeMap::<MeshEdge, Vec<MeshHalfEdge>>::new();
        for face in &faces {
            let mut edges = Vec::with_capacity(3);
            for local in 0..3 {
                let from = face.vertices[local];
                let to = face.vertices[(local + 1) % 3];
                let edge = MeshEdge::new(from, to)?;
                edges.push(edge);
                edge_sides.entry(edge).or_default().push(MeshHalfEdge {
                    face: face.id,
                    local,
                });
            }
            face_edges.insert(face.id, edges);
        }

        for (edge, sides) in &edge_sides {
            let mask = detected.entry(*edge).or_default();
            if sides.len() != 2 {
                mask.bits |= ConstraintBits::BOUNDARY.bits();
                mask.kinds.insert(FeatureKind::Boundary);
            }
            for side in sides {
                let marked = mesh
                    .marked
                    .as_ref()
                    .map(|column| column.get(side.face as usize))
                    .transpose()?;
                if marked.is_some_and(|value| value & (1 << side.local) != 0) {
                    mask.bits |= ConstraintBits::USER_MARK.bits();
                    mask.kinds.insert(FeatureKind::UserMark);
                    mask.generated_user_mark = true;
                }
                let repair = mesh
                    .repair_marked
                    .as_ref()
                    .map(|column| column.get(side.face as usize))
                    .transpose()?;
                if repair.is_some_and(|value| value & (1 << side.local) != 0) {
                    mask.bits |= ConstraintBits::REPAIR_BARRIER.bits();
                    mask.kinds.insert(FeatureKind::RepairBarrier);
                }
            }
            if sides.len() != 2 {
                continue;
            }
            let [left, right] = [&sides[0], &sides[1]];
            let Some(left_face) = faces.iter().find(|face| face.id == left.face) else {
                return Err(FeatureGraphError::InvalidMeshEdge(edge.vertices));
            };
            let Some(right_face) = faces.iter().find(|face| face.id == right.face) else {
                return Err(FeatureGraphError::InvalidMeshEdge(edge.vertices));
            };
            if left_face.selected != right_face.selected {
                mask.bits |= ConstraintBits::PATCH_LIMIT.bits();
                mask.kinds.insert(FeatureKind::Patch);
            }
            if normals_dot(left_face.normal, right_face.normal)
                < options.sharp_angle_degrees.to_radians().cos()
            {
                mask.bits |= ConstraintBits::SHARP.bits();
                mask.kinds.insert(FeatureKind::SharpEdge);
            }
            if left_face.material != right_face.material {
                mask.bits |= ConstraintBits::MATERIAL_SEAM.bits();
                mask.kinds.insert(FeatureKind::MaterialSeam);
            }
            if left_face.group != right_face.group {
                mask.bits |= ConstraintBits::MATERIAL_SEAM.bits();
                mask.kinds.insert(FeatureKind::MaterialSeam);
            }
            if !corners_match(mesh, left_face, right_face, left.local, right.local)? {
                mask.bits |= ConstraintBits::UV_SEAM.bits();
                mask.kinds.insert(FeatureKind::UvSeam);
            }
        }

        if options.detect_thin_walls && options.thin_wall_distance_m > 0. {
            for (left_index, left) in faces.iter().enumerate() {
                for right in faces.iter().skip(left_index + 1) {
                    if edge_sides.values().any(|sides| {
                        sides.iter().any(|side| side.face == left.id)
                            && sides.iter().any(|side| side.face == right.id)
                    }) {
                        continue;
                    }
                    let limit = if options.thin_wall_distance_m > 0. {
                        options.thin_wall_distance_m
                    } else {
                        0.35 * left.edge_scale.min(right.edge_scale)
                    };
                    if normals_dot(left.normal, right.normal) > -0.5
                        || distance(left.centroid, right.centroid) > limit
                    {
                        continue;
                    }
                    if let Some(edges) = face_edges.get(&left.id) {
                        for edge in edges {
                            let feature = detected.entry(*edge).or_default();
                            feature.bits |= ConstraintBits::REPAIR_BARRIER.bits();
                            feature.kinds.insert(FeatureKind::RepairBarrier);
                        }
                    }
                    if let Some(edges) = face_edges.get(&right.id) {
                        for edge in edges {
                            let feature = detected.entry(*edge).or_default();
                            feature.bits |= ConstraintBits::REPAIR_BARRIER.bits();
                            feature.kinds.insert(FeatureKind::RepairBarrier);
                        }
                    }
                }
            }
        }

        let mut explicit_marks = BTreeMap::<MeshEdge, UserMark>::new();
        for mark in user_marks {
            let mut targets = mark.edges.clone();
            for face_id in &mark.faces {
                if let Some(edges) = face_edges.get(face_id) {
                    targets.extend(edges.iter().map(|edge| edge.vertices));
                }
            }
            for vertex in &mark.vertices {
                for edge in edge_sides.keys() {
                    if edge.vertices.contains(vertex) {
                        targets.push(edge.vertices);
                    }
                }
            }
            for edge in targets {
                let edge = MeshEdge::new(edge[0], edge[1])?;
                if let Some(existing) = explicit_marks.get(&edge)
                    && (existing.mark_id != mark.mark.mark_id || existing.hash != mark.mark.hash)
                {
                    return Err(FeatureGraphError::MultipleUserMarks);
                }
                explicit_marks.insert(edge, mark.mark);
                let feature = detected.entry(edge).or_default();
                feature.bits |= ConstraintBits::USER_MARK.bits();
                feature.kinds.insert(FeatureKind::UserMark);
            }
        }

        let revision = options.revision;
        let mut nodes = Vec::new();
        let mut edge_nodes = BTreeMap::<(FeatureKind, MeshEdge), StableId>::new();
        for (edge, feature) in &detected {
            let bits = ConstraintBits::from_bits(feature.bits)?;
            let mut kinds: Vec<_> = feature.kinds.iter().copied().collect();
            kinds.sort_by_key(|kind| kind.rank());
            for kind in kinds {
                let id = mesh_feature_id(kind, *edge);
                let user_mark = if kind == FeatureKind::UserMark {
                    explicit_marks.get(edge).copied().or_else(|| {
                        feature
                            .generated_user_mark
                            .then(|| derived_user_mark(revision, *edge))
                    })
                } else {
                    None
                };
                let node = if let Some(mark) = user_mark {
                    FeatureNode::user_mark(id, vec![edge.vertices[0], edge.vertices[1]], mark)
                } else {
                    let kind_bits = feature_bits_for_kind(kind, bits);
                    FeatureNode::detected(
                        id,
                        kind,
                        vec![edge.vertices[0], edge.vertices[1]],
                        kind_bits,
                    )
                };
                edge_nodes.insert((kind, *edge), id);
                nodes.push(node);
            }
        }

        let mut relations = Vec::new();
        add_chain_relations(&edge_nodes, &mut nodes, &mut relations);
        FeatureGraph::new(revision, nodes, relations)
    }

    /// Return deterministic maximal chains for one feature kind. A chain is
    /// split at every junction, including a user-marked edge.
    pub fn chains(&self, kind: FeatureKind) -> Result<Vec<FeatureChain>, FeatureGraphError> {
        self.validate()?;
        let mut edges = Vec::new();
        for node in self.nodes.iter().filter(|node| node.kind == kind) {
            if node.source_rows.len() == 2 {
                edges.push((node.id, [node.source_rows[0], node.source_rows[1]]));
            }
        }
        build_feature_chains(kind, edges)
    }

    pub fn canonicalize(mut self) -> Result<Self, FeatureGraphError> {
        self.canonicalize_in_place()?;
        Ok(self)
    }

    pub fn canonicalize_in_place(&mut self) -> Result<(), FeatureGraphError> {
        validate_and_normalize(&mut self.nodes, &mut self.edges)?;
        self.hash = compute_hash(self.revision, &self.nodes, &self.edges);
        Ok(())
    }

    pub fn validate(&self) -> Result<(), FeatureGraphError> {
        let mut nodes = self.nodes.clone();
        let mut edges = self.edges.clone();
        validate_and_normalize(&mut nodes, &mut edges)?;
        if nodes != self.nodes || edges != self.edges {
            return Err(FeatureGraphError::NonCanonicalOrdering);
        }
        let expected = compute_hash(self.revision, &self.nodes, &self.edges);
        if expected != self.hash {
            return Err(FeatureGraphError::HashMismatch {
                expected,
                actual: self.hash,
            });
        }
        Ok(())
    }

    pub fn stable_hash(&self) -> Hash256 {
        compute_hash(self.revision, &self.nodes, &self.edges)
    }

    pub const fn graph_hash(&self) -> Hash256 {
        self.hash
    }

    pub fn checked_clone(&self) -> Result<Self, FeatureGraphError> {
        self.validate()?;
        Ok(self.clone())
    }

    pub fn clone_verified(&self) -> Result<Self, FeatureGraphError> {
        self.checked_clone()
    }

    pub fn aggregate_constraints(&self) -> ConstraintBits {
        self.nodes
            .iter()
            .map(|node| node.constraint_bits)
            .chain(self.edges.iter().map(|edge| edge.constraint_bits))
            .fold(ConstraintBits::empty(), ConstraintBits::union)
    }

    /// Validate a request against this graph. User marks remain mandatory even when feature
    /// preservation is disabled, and requested bits must be present in the graph.
    pub fn validate_request(
        &self,
        requested: ConstraintBits,
        preserve_features: bool,
    ) -> Result<(), FeatureGraphError> {
        requested.validate()?;
        let available = self.aggregate_constraints();
        if requested.bits() & !available.bits() != 0 {
            return Err(FeatureGraphError::ConstraintNotPresent {
                bits: requested.bits() & !available.bits(),
            });
        }
        let has_user_marks = self.nodes.iter().any(FeatureNode::is_user_mark)
            || self.edges.iter().any(FeatureEdge::is_user_mark);
        if has_user_marks && (!preserve_features || !requested.contains(ConstraintBits::USER_MARK))
        {
            return Err(FeatureGraphError::FeatureConflict);
        }
        Ok(())
    }

    /// User marks define hard separators. Components are returned in canonical node order.
    pub fn split_at_user_marks(&self) -> Result<Vec<FeatureComponent>, FeatureGraphError> {
        self.validate()?;
        let mut parent: Vec<usize> = (0..self.nodes.len()).collect();
        let node_index: std::collections::HashMap<StableId, usize> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.id, index))
            .collect();
        let user_marked_nodes: HashSet<StableId> = self
            .nodes
            .iter()
            .filter(|node| node.is_user_mark())
            .map(|node| node.id)
            .collect();
        for edge in &self.edges {
            if edge.is_user_mark()
                || user_marked_nodes.contains(&edge.from)
                || user_marked_nodes.contains(&edge.to)
            {
                continue;
            }
            let Some(&from) = node_index.get(&edge.from) else {
                return Err(FeatureGraphError::MissingEndpoint(edge.from));
            };
            let Some(&to) = node_index.get(&edge.to) else {
                return Err(FeatureGraphError::MissingEndpoint(edge.to));
            };
            union(&mut parent, from, to);
        }
        let mut groups: std::collections::BTreeMap<usize, Vec<StableId>> =
            std::collections::BTreeMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            let root = find(&mut parent, index);
            groups.entry(root).or_default().push(node.id);
        }
        Ok(groups
            .into_values()
            .map(|mut node_ids| {
                node_ids.sort_unstable();
                FeatureComponent { node_ids }
            })
            .collect())
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>, FeatureGraphError> {
        self.validate()?;
        Ok(encode_payload(self.revision, &self.nodes, &self.edges))
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, FeatureGraphError> {
        let payload = self.canonical_bytes()?;
        let payload_len: u32 = payload
            .len()
            .try_into()
            .map_err(|_| FeatureGraphError::EncodingTooLarge)?;
        let mut out = Vec::with_capacity(4 + 2 + 4 + payload.len() + 32);
        out.extend_from_slice(WIRE_MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&payload);
        out.extend_from_slice(&self.hash);
        Ok(out)
    }

    pub fn encode(&self) -> Result<Vec<u8>, FeatureGraphError> {
        self.to_bytes()
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FeatureGraphError> {
        let mut reader = Reader::new(bytes);
        if reader.take(4)? != WIRE_MAGIC {
            return Err(FeatureGraphError::InvalidEncoding("bad magic"));
        }
        if reader.u16()? != WIRE_VERSION {
            return Err(FeatureGraphError::InvalidEncoding("unsupported version"));
        }
        let payload_len = reader.u32()? as usize;
        if payload_len > bytes.len() || reader.remaining() < payload_len + 32 {
            return Err(FeatureGraphError::InvalidEncoding("truncated payload"));
        }
        let payload = reader.take(payload_len)?.to_vec();
        let stored_hash = read_hash(&mut reader)?;
        if reader.remaining() != 0 {
            return Err(FeatureGraphError::InvalidEncoding("trailing bytes"));
        }
        let mut payload_reader = Reader::new(&payload);
        let revision = payload_reader.u64()?;
        let node_count = bounded_count(payload_reader.u32()?)?;
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            nodes.push(read_node(&mut payload_reader)?);
        }
        let edge_count = bounded_count(payload_reader.u32()?)?;
        let mut edges = Vec::with_capacity(edge_count);
        for _ in 0..edge_count {
            edges.push(read_edge(&mut payload_reader)?);
        }
        if payload_reader.remaining() != 0 {
            return Err(FeatureGraphError::InvalidEncoding("payload trailing bytes"));
        }
        let graph = Self {
            revision,
            nodes,
            edges,
            hash: stored_hash,
        };
        graph.validate()?;
        Ok(graph)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FeatureGraphError> {
        Self::from_bytes(bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureComponent {
    pub node_ids: Vec<StableId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct MeshEdge {
    vertices: [u32; 2],
}

impl MeshEdge {
    fn new(a: u32, b: u32) -> Result<Self, FeatureGraphError> {
        if a == b {
            return Err(FeatureGraphError::InvalidMeshEdge([a, b]));
        }
        Ok(Self {
            vertices: [a.min(b), a.max(b)],
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct MeshHalfEdge {
    face: u32,
    local: usize,
}

#[derive(Clone, Debug)]
struct MeshFace {
    id: u32,
    vertices: [u32; 3],
    selected: bool,
    normal: [f64; 3],
    centroid: [f64; 3],
    edge_scale: f64,
    material: Option<u32>,
    group: Option<u32>,
}

#[derive(Clone, Debug, Default)]
struct MeshFeatureMask {
    bits: u64,
    kinds: HashSet<FeatureKind>,
    generated_user_mark: bool,
}

fn selected_faces(
    mesh: &Mesh,
    selection: Option<&FrozenSelection>,
) -> Result<Vec<bool>, FeatureGraphError> {
    let face_count = mesh.columns().corner_vertices.len() / 3;
    let mut selected = vec![false; face_count];
    let Some(selection) = selection else {
        for face in mesh.faces().iter().map_err(FeatureGraphError::Storage)? {
            if let Some(value) = selected.get_mut(face as usize) {
                *value = true;
            }
        }
        return Ok(selected);
    };
    if !selection.matches_mesh(mesh) {
        return Err(FeatureGraphError::StaleSelection);
    }
    match selection.binding().domain {
        Domain::Face => {
            for face in selection.members().iter() {
                let Some(value) = selected.get_mut(face as usize) else {
                    return Err(FeatureGraphError::InvalidSelectionRow(face));
                };
                if *value
                    || !mesh
                        .faces()
                        .is_active(face)
                        .map_err(FeatureGraphError::Storage)?
                {
                    return Err(FeatureGraphError::InvalidSelectionRow(face));
                }
                *value = true;
            }
        }
        Domain::Vertex => {
            let vertices: HashSet<_> = selection.members().iter().collect();
            for face in mesh.faces().iter().map_err(FeatureGraphError::Storage)? {
                let triangle = mesh.triangle(face).map_err(FeatureGraphError::Storage)?;
                if triangle.iter().all(|vertex| vertices.contains(vertex)) {
                    selected[face as usize] = true;
                }
            }
        }
        _ => return Err(FeatureGraphError::InvalidSelectionDomain),
    }
    Ok(selected)
}

fn mesh_faces(mesh: &Mesh, selected: &[bool]) -> Result<Vec<MeshFace>, FeatureGraphError> {
    let mut faces = Vec::new();
    let columns = mesh.columns();
    for face in mesh.faces().iter().map_err(FeatureGraphError::Storage)? {
        let vertices = mesh.triangle(face).map_err(FeatureGraphError::Storage)?;
        let points = vertices.map(|vertex| {
            mesh.position(vertex)
                .map(|point| point.map(f64::from))
                .map_err(FeatureGraphError::Storage)
        });
        let [p0, p1, p2] = points;
        let points = [p0?, p1?, p2?];
        let normal = cross3(sub3(points[1], points[0]), sub3(points[2], points[0]));
        let normal_length = length3(normal);
        if !normal_length.is_finite() || normal_length == 0. {
            return Err(FeatureGraphError::InvalidFace(face));
        }
        let material = columns
            .face_materials
            .as_ref()
            .map(|column| column.get(face as usize))
            .transpose()
            .map_err(FeatureGraphError::Storage)?;
        let group = columns
            .face_groups
            .as_ref()
            .map(|column| column.get(face as usize))
            .transpose()
            .map_err(FeatureGraphError::Storage)?;
        let selected_value = selected
            .get(face as usize)
            .copied()
            .ok_or(FeatureGraphError::InvalidSelectionRow(face))?;
        let edge_scale = (0..3)
            .map(|index| distance(points[index], points[(index + 1) % 3]))
            .fold(f64::INFINITY, f64::min);
        faces.push(MeshFace {
            id: face,
            vertices,
            selected: selected_value,
            normal: scale3(normal, 1. / normal_length),
            centroid: scale3(add3(add3(points[0], points[1]), points[2]), 1. / 3.),
            edge_scale,
            material,
            group,
        });
    }
    Ok(faces)
}

fn corners_match(
    mesh: &Mesh,
    left: &MeshFace,
    right: &MeshFace,
    left_local: usize,
    right_local: usize,
) -> Result<bool, FeatureGraphError> {
    let left_corners = [left_local, (left_local + 1) % 3];
    let right_corners = [(right_local + 1) % 3, right_local];
    for (left_corner, right_corner) in left_corners.into_iter().zip(right_corners) {
        let left_row = left.id * 3 + left_corner as u32;
        let right_row = right.id * 3 + right_corner as u32;
        for set in 0..mesh.columns().uv_sets.len() {
            if mesh
                .corner_uv(set, left_row)
                .map_err(FeatureGraphError::Storage)?
                != mesh
                    .corner_uv(set, right_row)
                    .map_err(FeatureGraphError::Storage)?
            {
                return Ok(false);
            }
        }
        let Some(normals) = &mesh.columns().corner_normals else {
            continue;
        };
        let left_normal = [
            normals[0]
                .get(left_row as usize)
                .map_err(FeatureGraphError::Storage)?,
            normals[1]
                .get(left_row as usize)
                .map_err(FeatureGraphError::Storage)?,
            normals[2]
                .get(left_row as usize)
                .map_err(FeatureGraphError::Storage)?,
        ];
        let right_normal = [
            normals[0]
                .get(right_row as usize)
                .map_err(FeatureGraphError::Storage)?,
            normals[1]
                .get(right_row as usize)
                .map_err(FeatureGraphError::Storage)?,
            normals[2]
                .get(right_row as usize)
                .map_err(FeatureGraphError::Storage)?,
        ];
        if left_normal != right_normal {
            return Ok(false);
        }
    }
    Ok(true)
}

fn feature_bits_for_kind(kind: FeatureKind, all: ConstraintBits) -> ConstraintBits {
    let bit = match kind {
        FeatureKind::Boundary => ConstraintBits::BOUNDARY,
        FeatureKind::SharpEdge => ConstraintBits::SHARP,
        FeatureKind::MaterialSeam => ConstraintBits::MATERIAL_SEAM,
        FeatureKind::UvSeam => ConstraintBits::UV_SEAM,
        FeatureKind::RepairBarrier => ConstraintBits::REPAIR_BARRIER,
        FeatureKind::Patch => ConstraintBits::PATCH_LIMIT,
        FeatureKind::UserMark => ConstraintBits::USER_MARK,
        FeatureKind::Corner => ConstraintBits::empty(),
    };
    ConstraintBits(all.bits() & bit.bits())
}

fn mesh_feature_id(kind: FeatureKind, edge: MeshEdge) -> StableId {
    (u128::from(kind.rank()) << 120)
        | (u128::from(edge.vertices[0]) << 64)
        | u128::from(edge.vertices[1])
}

fn mesh_corner_id(kind: FeatureKind, vertex: u32) -> StableId {
    (u128::from(kind.rank()) << 120) | (1_u128 << 119) | u128::from(vertex)
}

fn relation_id(from: StableId, to: StableId, relation: FeatureRelation) -> StableId {
    from.rotate_left(17) ^ to.rotate_right(11) ^ u128::from(relation.rank())
}

fn add_chain_relations(
    edge_nodes: &BTreeMap<(FeatureKind, MeshEdge), StableId>,
    nodes: &mut Vec<FeatureNode>,
    relations: &mut Vec<FeatureEdge>,
) {
    let kinds: HashSet<_> = edge_nodes.keys().map(|(kind, _)| *kind).collect();
    for kind in kinds {
        let entries: Vec<_> = edge_nodes
            .iter()
            .filter_map(|((entry_kind, edge), id)| (*entry_kind == kind).then_some((*edge, *id)))
            .collect();
        let mut by_vertex = BTreeMap::<u32, Vec<(MeshEdge, StableId)>>::new();
        for (edge, id) in &entries {
            for vertex in edge.vertices {
                by_vertex.entry(vertex).or_default().push((*edge, *id));
            }
        }
        for (vertex, incident) in by_vertex {
            if incident.len() == 2 {
                let [left, right] = [incident[0].1, incident[1].1];
                relations.push(FeatureEdge::detected(
                    relation_id(left, right, FeatureRelation::Adjacent),
                    left,
                    right,
                    FeatureRelation::Adjacent,
                    ConstraintBits::empty(),
                ));
            } else if incident.len() > 2 {
                let corner = mesh_corner_id(kind, vertex);
                nodes.push(FeatureNode::detected(
                    corner,
                    FeatureKind::Corner,
                    vec![vertex],
                    ConstraintBits::empty(),
                ));
                for (_, id) in incident {
                    relations.push(FeatureEdge::detected(
                        relation_id(corner, id, FeatureRelation::Contains),
                        corner,
                        id,
                        FeatureRelation::Contains,
                        ConstraintBits::empty(),
                    ));
                }
            }
        }
    }
}

fn build_feature_chains(
    kind: FeatureKind,
    edges: Vec<(StableId, [u32; 2])>,
) -> Result<Vec<FeatureChain>, FeatureGraphError> {
    let mut by_vertex = BTreeMap::<u32, Vec<usize>>::new();
    for (index, (_, edge)) in edges.iter().enumerate() {
        if edge[0] == edge[1] {
            return Err(FeatureGraphError::InvalidMeshEdge(*edge));
        }
        for vertex in edge {
            by_vertex.entry(*vertex).or_default().push(index);
        }
    }
    let mut used = vec![false; edges.len()];
    let mut chains = Vec::new();
    for start in 0..edges.len() {
        if used[start] {
            continue;
        }
        let mut indices = vec![start];
        used[start] = true;
        let mut current = edges[start].1[1];
        while by_vertex
            .get(&current)
            .is_some_and(|incident| incident.len() == 2)
        {
            let Some(next) = by_vertex[&current]
                .iter()
                .copied()
                .find(|index| !used[*index])
            else {
                break;
            };
            used[next] = true;
            indices.push(next);
            current = if edges[next].1[0] == current {
                edges[next].1[1]
            } else {
                edges[next].1[0]
            };
        }
        let mut chain_edges = indices
            .iter()
            .map(|index| edges[*index].1)
            .collect::<Vec<_>>();
        chain_edges.sort_unstable();
        let mut node_ids = indices
            .iter()
            .map(|index| edges[*index].0)
            .collect::<Vec<_>>();
        node_ids.sort_unstable();
        let mut junctions = chain_edges
            .iter()
            .flatten()
            .copied()
            .filter(|vertex| {
                by_vertex
                    .get(vertex)
                    .is_some_and(|incident| incident.len() > 2)
            })
            .collect::<Vec<_>>();
        junctions.sort_unstable();
        junctions.dedup();
        chains.push(FeatureChain {
            kind,
            node_ids,
            edges: chain_edges,
            junctions,
        });
    }
    chains.sort_by(|left, right| left.edges.cmp(&right.edges));
    Ok(chains)
}

fn derived_user_mark(revision: Revision, edge: MeshEdge) -> UserMark {
    let mark_id = mesh_feature_id(FeatureKind::UserMark, edge);
    let mut hash = [0_u8; 32];
    hash[..16].copy_from_slice(&mark_id.to_le_bytes());
    hash[16..24].copy_from_slice(&revision.to_le_bytes());
    hash[24..].copy_from_slice(&u64::from(edge.vertices[0]).to_le_bytes());
    UserMark::new(mark_id, revision, hash)
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale3(a: [f64; 3], scale: f64) -> [f64; 3] {
    [a[0] * scale, a[1] * scale, a[2] * scale]
}

fn length3(a: [f64; 3]) -> f64 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    length3(sub3(a, b))
}

fn normals_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[derive(Clone, Debug, PartialEq)]
pub enum FeatureGraphError {
    Storage(energon_core::StorageError),
    StaleSelection,
    InvalidSelectionDomain,
    InvalidSelectionRow(u32),
    InvalidFace(u32),
    InvalidMeshEdge([u32; 2]),
    InvalidSharpAngle { degrees: f64 },
    InvalidThinWallDistance { distance_m: f64 },
    UnknownConstraintBits { bits: u64 },
    InvalidUserMarkPriority { mark_id: StableId, priority: u8 },
    EmptyUserMarkHash(StableId),
    UserMarkMustBeLayered,
    UserMarkTargetMissing(StableId),
    MultipleUserMarks,
    DuplicateNodeId(StableId),
    DuplicateEdgeId(StableId),
    DuplicateSourceRow { id: StableId, row: u32 },
    MissingEndpoint(StableId),
    SelfEdge(StableId),
    InvalidUserMarkBit(StableId),
    UserMarkMissingBit(StableId),
    InvalidEncoding(&'static str),
    UnknownFeatureKind(u8),
    UnknownFeatureRelation(u8),
    NonCanonicalOrdering,
    HashMismatch { expected: Hash256, actual: Hash256 },
    ConstraintNotPresent { bits: u64 },
    FeatureConflict,
    EncodingTooLarge,
}

impl fmt::Display for FeatureGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(f, "mesh storage error: {error:?}"),
            Self::StaleSelection => f.write_str("selection does not match mesh"),
            Self::InvalidSelectionDomain => f.write_str("selection domain is not face or vertex"),
            Self::InvalidSelectionRow(row) => write!(f, "invalid selection row {row}"),
            Self::InvalidFace(row) => write!(f, "invalid or degenerate face {row}"),
            Self::InvalidMeshEdge(edge) => {
                write!(f, "invalid mesh edge [{}, {}]", edge[0], edge[1])
            }
            Self::InvalidSharpAngle { degrees } => {
                write!(f, "invalid sharp angle threshold {degrees}")
            }
            Self::InvalidThinWallDistance { distance_m } => {
                write!(f, "invalid thin-wall distance {distance_m}")
            }
            Self::UnknownConstraintBits { bits } => {
                write!(f, "unknown constraint bits 0x{bits:016x}")
            }
            Self::InvalidUserMarkPriority { mark_id, priority } => {
                write!(
                    f,
                    "user mark {mark_id} has priority {priority}, expected 255"
                )
            }
            Self::EmptyUserMarkHash(mark_id) => write!(f, "user mark {mark_id} has an empty hash"),
            Self::UserMarkMustBeLayered => {
                f.write_str("user marks must be applied in the user layer")
            }
            Self::UserMarkTargetMissing(id) => write!(f, "user mark target {id} is missing"),
            Self::MultipleUserMarks => f.write_str("a feature cannot carry multiple user marks"),
            Self::DuplicateNodeId(id) => write!(f, "duplicate feature node id {id}"),
            Self::DuplicateEdgeId(id) => write!(f, "duplicate feature edge id {id}"),
            Self::DuplicateSourceRow { id, row } => {
                write!(f, "feature {id} repeats source row {row}")
            }
            Self::MissingEndpoint(id) => write!(f, "feature edge endpoint {id} is missing"),
            Self::SelfEdge(id) => write!(f, "feature edge {id} is a self-edge"),
            Self::InvalidUserMarkBit(id) => {
                write!(f, "user mark {id} has an invalid constraint bit")
            }
            Self::UserMarkMissingBit(id) => write!(f, "user mark {id} is missing USER_MARK bit"),
            Self::InvalidEncoding(reason) => write!(f, "invalid feature graph encoding: {reason}"),
            Self::UnknownFeatureKind(rank) => write!(f, "unknown feature kind rank {rank}"),
            Self::UnknownFeatureRelation(rank) => write!(f, "unknown feature relation rank {rank}"),
            Self::NonCanonicalOrdering => f.write_str("feature graph is not canonical"),
            Self::HashMismatch { .. } => {
                f.write_str("feature graph hash does not match canonical bytes")
            }
            Self::ConstraintNotPresent { bits } => {
                write!(f, "requested constraints are absent: 0x{bits:016x}")
            }
            Self::FeatureConflict => f.write_str("feature_conflict"),
            Self::EncodingTooLarge => f.write_str("feature graph encoding is too large"),
        }
    }
}

impl std::error::Error for FeatureGraphError {}

impl From<energon_core::StorageError> for FeatureGraphError {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Storage(error)
    }
}

impl ConstraintBits {
    fn validate(self) -> Result<(), FeatureGraphError> {
        Self::from_bits(self.0).map(|_| ())
    }
}

fn apply_user_mark_invariant(
    mark: Option<UserMark>,
    bits: ConstraintBits,
) -> Result<(), FeatureGraphError> {
    if let Some(mark) = mark {
        mark.validate()?;
        if !bits.contains(ConstraintBits::USER_MARK) {
            return Err(FeatureGraphError::UserMarkMissingBit(mark.mark_id));
        }
    }
    Ok(())
}

fn validate_and_normalize(
    nodes: &mut [FeatureNode],
    edges: &mut [FeatureEdge],
) -> Result<(), FeatureGraphError> {
    if nodes.len() > MAX_ITEMS || edges.len() > MAX_ITEMS {
        return Err(FeatureGraphError::EncodingTooLarge);
    }
    let mut node_ids = HashSet::with_capacity(nodes.len());
    for node in nodes.iter_mut() {
        node.constraint_bits.validate()?;
        apply_user_mark_invariant(node.user_mark, node.constraint_bits)?;
        if node.kind == FeatureKind::UserMark && node.user_mark.is_none() {
            return Err(FeatureGraphError::InvalidUserMarkBit(node.id));
        }
        if node.is_user_mark() && node.user_mark.is_none() {
            return Err(FeatureGraphError::InvalidUserMarkBit(node.id));
        }
        if !node_ids.insert(node.id) {
            return Err(FeatureGraphError::DuplicateNodeId(node.id));
        }
        sort_rows(&mut node.source_rows, node.id)?;
    }
    let mut edge_ids = HashSet::with_capacity(edges.len());
    for edge in edges.iter() {
        edge.constraint_bits.validate()?;
        apply_user_mark_invariant(edge.user_mark, edge.constraint_bits)?;
        if edge.is_user_mark() && edge.user_mark.is_none() {
            return Err(FeatureGraphError::InvalidUserMarkBit(edge.id));
        }
        if edge.from == edge.to {
            return Err(FeatureGraphError::SelfEdge(edge.id));
        }
        if !edge_ids.insert(edge.id) {
            return Err(FeatureGraphError::DuplicateEdgeId(edge.id));
        }
    }
    for edge in edges.iter() {
        if !node_ids.contains(&edge.from) {
            return Err(FeatureGraphError::MissingEndpoint(edge.from));
        }
        if !node_ids.contains(&edge.to) {
            return Err(FeatureGraphError::MissingEndpoint(edge.to));
        }
    }
    nodes.sort_by(node_order);
    edges.sort_by(edge_order);
    Ok(())
}

fn sort_rows(rows: &mut Vec<u32>, id: StableId) -> Result<(), FeatureGraphError> {
    let mut sorted = rows.clone();
    sorted.sort_unstable();
    for pair in sorted.windows(2) {
        if pair[0] == pair[1] {
            return Err(FeatureGraphError::DuplicateSourceRow { id, row: pair[0] });
        }
    }
    *rows = sorted;
    Ok(())
}

fn node_order(a: &FeatureNode, b: &FeatureNode) -> Ordering {
    a.kind
        .rank()
        .cmp(&b.kind.rank())
        .then_with(|| a.id.to_be_bytes().cmp(&b.id.to_be_bytes()))
        .then_with(|| rows_bytes(&a.source_rows).cmp(&rows_bytes(&b.source_rows)))
}

fn edge_order(a: &FeatureEdge, b: &FeatureEdge) -> Ordering {
    let (a_min, a_max) = (a.from.min(a.to), a.from.max(a.to));
    let (b_min, b_max) = (b.from.min(b.to), b.from.max(b.to));
    a.relation
        .rank()
        .cmp(&b.relation.rank())
        .then_with(|| a_min.to_be_bytes().cmp(&b_min.to_be_bytes()))
        .then_with(|| a_max.to_be_bytes().cmp(&b_max.to_be_bytes()))
        .then_with(|| a.id.to_be_bytes().cmp(&b.id.to_be_bytes()))
}

fn rows_bytes(rows: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(rows.len() * 4);
    for row in rows {
        bytes.extend_from_slice(&row.to_le_bytes());
    }
    bytes
}

fn compute_hash(revision: Revision, nodes: &[FeatureNode], edges: &[FeatureEdge]) -> Hash256 {
    let payload = encode_payload(revision, nodes, edges);
    let mut hasher = Sha256::new();
    hasher.update(HASH_DOMAIN);
    hasher.update(&payload);
    hasher.finish()
}

fn encode_payload(revision: Revision, nodes: &[FeatureNode], edges: &[FeatureEdge]) -> Vec<u8> {
    let mut out = Vec::new();
    push_u64(&mut out, revision);
    push_u32(&mut out, nodes.len() as u32);
    for node in nodes {
        push_u128(&mut out, node.id);
        out.push(node.kind.rank());
        push_u32(&mut out, node.source_rows.len() as u32);
        for row in &node.source_rows {
            push_u32(&mut out, *row);
        }
        push_u64(&mut out, node.constraint_bits.bits());
        encode_mark(&mut out, node.user_mark);
    }
    push_u32(&mut out, edges.len() as u32);
    for edge in edges {
        push_u128(&mut out, edge.id);
        let (from, to) = (edge.from.min(edge.to), edge.from.max(edge.to));
        push_u128(&mut out, from);
        push_u128(&mut out, to);
        out.push(edge.relation.rank());
        push_u64(&mut out, edge.constraint_bits.bits());
        encode_mark(&mut out, edge.user_mark);
    }
    out
}

fn encode_mark(out: &mut Vec<u8>, mark: Option<UserMark>) {
    match mark {
        None => out.push(0),
        Some(mark) => {
            out.push(1);
            push_u128(out, mark.mark_id);
            out.push(mark.priority);
            push_u64(out, mark.source_revision);
            out.extend_from_slice(&mark.hash);
        }
    }
}

fn read_node(reader: &mut Reader<'_>) -> Result<FeatureNode, FeatureGraphError> {
    let id = reader.u128()?;
    let kind = FeatureKind::from_rank(reader.u8()?)?;
    let count = bounded_count(reader.u32()?)?;
    let mut source_rows = Vec::with_capacity(count);
    for _ in 0..count {
        source_rows.push(reader.u32()?);
    }
    let bits = ConstraintBits::from_bits(reader.u64()?)?;
    let user_mark = read_mark(reader)?;
    Ok(FeatureNode {
        id,
        kind,
        source_rows,
        constraint_bits: bits,
        user_mark,
    })
}

fn read_edge(reader: &mut Reader<'_>) -> Result<FeatureEdge, FeatureGraphError> {
    let id = reader.u128()?;
    let from = reader.u128()?;
    let to = reader.u128()?;
    let relation = FeatureRelation::from_rank(reader.u8()?)?;
    let constraint_bits = ConstraintBits::from_bits(reader.u64()?)?;
    let user_mark = read_mark(reader)?;
    Ok(FeatureEdge {
        id,
        from,
        to,
        relation,
        constraint_bits,
        user_mark,
    })
}

fn read_mark(reader: &mut Reader<'_>) -> Result<Option<UserMark>, FeatureGraphError> {
    match reader.u8()? {
        0 => Ok(None),
        1 => Ok(Some(UserMark {
            mark_id: reader.u128()?,
            priority: reader.u8()?,
            source_revision: reader.u64()?,
            hash: read_hash(reader)?,
        })),
        _ => Err(FeatureGraphError::InvalidEncoding(
            "invalid optional marker",
        )),
    }
}

fn read_hash(reader: &mut Reader<'_>) -> Result<Hash256, FeatureGraphError> {
    let bytes = reader.take(32)?;
    let mut hash = [0; 32];
    hash.copy_from_slice(bytes);
    Ok(hash)
}

fn bounded_count(value: u32) -> Result<usize, FeatureGraphError> {
    let count = value as usize;
    if count > MAX_ITEMS {
        return Err(FeatureGraphError::EncodingTooLarge);
    }
    Ok(count)
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u128(out: &mut Vec<u8>, value: u128) {
    out.extend_from_slice(&value.to_le_bytes());
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn take(&mut self, amount: usize) -> Result<&'a [u8], FeatureGraphError> {
        let end = self
            .offset
            .checked_add(amount)
            .ok_or(FeatureGraphError::InvalidEncoding("length overflow"))?;
        if end > self.bytes.len() {
            return Err(FeatureGraphError::InvalidEncoding(
                "unexpected end of input",
            ));
        }
        let result = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(result)
    }

    fn u8(&mut self) -> Result<u8, FeatureGraphError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, FeatureGraphError> {
        let mut bytes = [0; 2];
        bytes.copy_from_slice(self.take(2)?);
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32, FeatureGraphError> {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64, FeatureGraphError> {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(bytes))
    }

    fn u128(&mut self) -> Result<u128, FeatureGraphError> {
        let mut bytes = [0; 16];
        bytes.copy_from_slice(self.take(16)?);
        Ok(u128::from_le_bytes(bytes))
    }
}

fn find(parent: &mut [usize], value: usize) -> usize {
    if parent[value] != value {
        let root = find(parent, parent[value]);
        parent[value] = root;
    }
    parent[value]
}

fn union(parent: &mut [usize], a: usize, b: usize) {
    let root_a = find(parent, a);
    let root_b = find(parent, b);
    if root_a != root_b {
        parent[root_b] = root_a;
    }
}

struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    length_bits: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0; 64],
            buffer_len: 0,
            length_bits: 0,
        }
    }

    fn update(&mut self, mut bytes: &[u8]) {
        self.length_bits = self.length_bits.wrapping_add((bytes.len() as u64) << 3);
        while !bytes.is_empty() {
            let room = 64 - self.buffer_len;
            let take = room.min(bytes.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&bytes[..take]);
            self.buffer_len += take;
            bytes = &bytes[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                sha256_block(&mut self.state, &block);
                self.buffer_len = 0;
            }
        }
    }

    fn finish(mut self) -> Hash256 {
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..].fill(0);
            let block = self.buffer;
            sha256_block(&mut self.state, &block);
            self.buffer_len = 0;
        }
        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..].copy_from_slice(&self.length_bits.to_be_bytes());
        let block = self.buffer;
        sha256_block(&mut self.state, &block);
        let mut output = [0; 32];
        for (index, word) in self.state.iter().enumerate() {
            output[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        output
    }
}

fn sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = [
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
    let mut schedule = [0u32; 64];
    let (chunks, _) = block.as_chunks::<4>();
    for (index, chunk) in chunks.iter().take(16).enumerate() {
        schedule[index] = u32::from_be_bytes(*chunk);
    }
    for index in 16..64 {
        let s0 = schedule[index - 15].rotate_right(7)
            ^ schedule[index - 15].rotate_right(18)
            ^ (schedule[index - 15] >> 3);
        let s1 = schedule[index - 2].rotate_right(17)
            ^ schedule[index - 2].rotate_right(19)
            ^ (schedule[index - 2] >> 10);
        schedule[index] = schedule[index - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[index - 7])
            .wrapping_add(s1);
    }
    let mut working = *state;
    for index in 0..64 {
        let s1 =
            working[4].rotate_right(6) ^ working[4].rotate_right(11) ^ working[4].rotate_right(25);
        let choice = (working[4] & working[5]) ^ ((!working[4]) & working[6]);
        let temp1 = working[7]
            .wrapping_add(s1)
            .wrapping_add(choice)
            .wrapping_add(K[index])
            .wrapping_add(schedule[index]);
        let s0 =
            working[0].rotate_right(2) ^ working[0].rotate_right(13) ^ working[0].rotate_right(22);
        let majority =
            (working[0] & working[1]) ^ (working[0] & working[2]) ^ (working[1] & working[2]);
        let temp2 = s0.wrapping_add(majority);
        working = [
            temp1.wrapping_add(temp2),
            working[0],
            working[1],
            working[2],
            working[3].wrapping_add(temp1),
            working[4],
            working[5],
            working[6],
        ];
    }
    for index in 0..8 {
        state[index] = state[index].wrapping_add(working[index]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::Column;

    fn mark(id: StableId) -> UserMark {
        UserMark::new(id, 9, [id as u8 + 1; 32])
    }

    #[test]
    fn canonical_order_hash_and_round_trip_are_stable() {
        let graph = FeatureGraph::new(
            4,
            vec![
                FeatureNode::detected(2, FeatureKind::SharpEdge, vec![8, 2], ConstraintBits::SHARP),
                FeatureNode::detected(1, FeatureKind::Boundary, vec![5], ConstraintBits::BOUNDARY),
            ],
            vec![FeatureEdge::detected(
                3,
                2,
                1,
                FeatureRelation::Blocks,
                ConstraintBits::SHARP,
            )],
        )
        .expect("valid graph");
        assert_eq!(graph.nodes[0].id, 1);
        assert_eq!(graph.nodes[1].source_rows, vec![2, 8]);
        assert_eq!(graph.validate(), Ok(()));
        let bytes = graph.to_bytes().expect("encoding");
        let decoded = FeatureGraph::from_bytes(&bytes).expect("decoding");
        assert_eq!(decoded.canonical_bytes(), graph.canonical_bytes());
        assert_eq!(decoded.graph_hash(), graph.stable_hash());
    }

    #[test]
    fn reversed_edge_endpoints_have_identical_canonical_bytes_and_hash() {
        let nodes = vec![
            FeatureNode::detected(1, FeatureKind::Boundary, vec![1], ConstraintBits::BOUNDARY),
            FeatureNode::detected(2, FeatureKind::SharpEdge, vec![2], ConstraintBits::SHARP),
        ];
        let forward = FeatureGraph::new(
            2,
            nodes.clone(),
            vec![FeatureEdge::detected(
                9,
                1,
                2,
                FeatureRelation::Adjacent,
                ConstraintBits::SHARP,
            )],
        )
        .expect("forward graph");
        let reverse = FeatureGraph::new(
            2,
            nodes,
            vec![FeatureEdge::detected(
                9,
                2,
                1,
                FeatureRelation::Adjacent,
                ConstraintBits::SHARP,
            )],
        )
        .expect("reverse graph");
        assert_eq!(forward.canonical_bytes(), reverse.canonical_bytes());
        assert_eq!(forward.graph_hash(), reverse.graph_hash());
    }

    #[test]
    fn duplicate_rows_unknown_bits_and_bad_hash_fail_closed() {
        let duplicate = FeatureGraph::new(
            1,
            vec![FeatureNode::detected(
                1,
                FeatureKind::Boundary,
                vec![3, 3],
                ConstraintBits::BOUNDARY,
            )],
            Vec::new(),
        );
        assert!(matches!(
            duplicate,
            Err(FeatureGraphError::DuplicateSourceRow { .. })
        ));
        assert!(matches!(
            ConstraintBits::from_bits(1 << 8),
            Err(FeatureGraphError::UnknownConstraintBits { .. })
        ));
        let mut graph = FeatureGraph::new(
            1,
            vec![FeatureNode::detected(
                1,
                FeatureKind::Boundary,
                vec![],
                ConstraintBits::BOUNDARY,
            )],
            Vec::new(),
        )
        .expect("valid graph");
        graph.hash[0] ^= 1;
        assert!(matches!(
            graph.validate(),
            Err(FeatureGraphError::HashMismatch { .. })
        ));
    }

    #[test]
    fn user_marks_are_applied_after_detection_and_cannot_be_disabled() {
        let mut builder = FeatureGraphBuilder::new(7);
        builder
            .add_detected_node(FeatureNode::detected(
                10,
                FeatureKind::Patch,
                vec![1],
                ConstraintBits::PATCH_LIMIT,
            ))
            .expect("detected node");
        builder.add_user_mark_node(10, mark(99)).expect("mark node");
        let graph = builder.build().expect("graph");
        assert!(
            graph.nodes[0]
                .constraint_bits
                .contains(ConstraintBits::USER_MARK)
        );
        assert_eq!(
            graph.nodes[0].user_mark.map(|value| value.priority),
            Some(255)
        );
        assert!(matches!(
            graph.validate_request(ConstraintBits::PATCH_LIMIT, false),
            Err(FeatureGraphError::FeatureConflict)
        ));
        assert_eq!(
            graph.validate_request(ConstraintBits::USER_MARK, true),
            Ok(())
        );
    }

    #[test]
    fn user_marked_node_splits_the_minimal_chain() {
        let mut builder = FeatureGraphBuilder::new(1);
        for id in 1..=3 {
            builder
                .add_detected_node(FeatureNode::detected(
                    id,
                    FeatureKind::Patch,
                    vec![id as u32],
                    ConstraintBits::PATCH_LIMIT,
                ))
                .expect("node");
        }
        for (edge_id, from, to) in [(11, 1, 2), (12, 2, 3)] {
            builder
                .add_detected_edge(FeatureEdge::detected(
                    edge_id,
                    from,
                    to,
                    FeatureRelation::Adjacent,
                    ConstraintBits::empty(),
                ))
                .expect("edge");
        }
        builder.add_user_mark_node(2, mark(88)).expect("mark");
        let components = builder
            .build()
            .expect("graph")
            .split_at_user_marks()
            .expect("split");
        assert_eq!(
            components,
            vec![
                FeatureComponent { node_ids: vec![1] },
                FeatureComponent { node_ids: vec![2] },
                FeatureComponent { node_ids: vec![3] },
            ]
        );
    }

    #[test]
    fn user_mark_edges_split_components() {
        let mut builder = FeatureGraphBuilder::new(1);
        for id in 1..=3 {
            builder
                .add_detected_node(FeatureNode::detected(
                    id,
                    FeatureKind::Patch,
                    vec![id as u32],
                    ConstraintBits::PATCH_LIMIT,
                ))
                .expect("node");
        }
        builder
            .add_detected_edge(FeatureEdge::detected(
                11,
                1,
                2,
                FeatureRelation::Adjacent,
                ConstraintBits::empty(),
            ))
            .expect("edge");
        builder
            .add_detected_edge(FeatureEdge::detected(
                12,
                2,
                3,
                FeatureRelation::Adjacent,
                ConstraintBits::empty(),
            ))
            .expect("edge");
        builder.add_user_mark_edge(12, mark(77)).expect("mark");
        let components = builder
            .build()
            .expect("graph")
            .split_at_user_marks()
            .expect("split");
        assert_eq!(
            components,
            vec![
                FeatureComponent {
                    node_ids: vec![1, 2]
                },
                FeatureComponent { node_ids: vec![3] }
            ]
        );
    }

    #[test]
    fn mesh_builder_detects_boundary_selection_and_user_mark_layers() {
        let mesh = Mesh::new(crate::MeshColumns {
            positions: std::array::from_fn(|axis| {
                Column::from_slice(match axis {
                    0 => &[0., 1., 1., 0.],
                    1 => &[0., 0., 1., 1.],
                    _ => &[0., 0., 0., 0.],
                })
            }),
            corner_vertices: Column::from_slice(&[0, 1, 2, 0, 2, 3]),
            ..Default::default()
        })
        .expect("mesh");
        let mark = MeshUserMark::edge(mark(88), [0, 2]);
        let graph = FeatureGraph::from_mesh(&mesh, None, &[mark]).expect("graph");
        let boundaries = graph
            .nodes
            .iter()
            .filter(|node| node.kind == FeatureKind::Boundary)
            .count();
        assert_eq!(boundaries, 4);
        assert!(graph.nodes.iter().any(|node| {
            node.kind == FeatureKind::UserMark
                && node.source_rows == vec![0, 2]
                && node.constraint_bits.contains(ConstraintBits::USER_MARK)
        }));
        assert_eq!(
            graph.chains(FeatureKind::Boundary).expect("chains").len(),
            1
        );

        let selected = [true, false];
        let graph = FeatureGraph::from_mesh_face_mask(
            &mesh,
            &selected,
            &[],
            FeatureGraphBuildOptions::default(),
        )
        .expect("selection graph");
        assert!(graph.nodes.iter().any(|node| {
            node.kind == FeatureKind::Patch
                && node.source_rows == vec![0, 2]
                && node.constraint_bits.contains(ConstraintBits::PATCH_LIMIT)
        }));
    }

    #[test]
    fn mesh_builder_applies_configured_sharp_threshold() {
        let mesh = Mesh::new(crate::MeshColumns {
            positions: std::array::from_fn(|axis| {
                Column::from_slice(match axis {
                    0 => &[0., 1., 0., 0.],
                    1 => &[0., 0., 1., 0.],
                    _ => &[0., 0., 0., 1.],
                })
            }),
            corner_vertices: Column::from_slice(&[0, 1, 2, 0, 3, 1]),
            ..Default::default()
        })
        .expect("mesh");
        let graph = FeatureGraph::from_mesh_with_options(
            &mesh,
            None,
            &[],
            FeatureGraphBuildOptions::default().with_sharp_angle_degrees(10.),
        )
        .expect("graph");
        assert!(
            graph
                .nodes
                .iter()
                .any(|node| node.kind == FeatureKind::SharpEdge)
        );
        let graph = FeatureGraph::from_mesh_with_options(
            &mesh,
            None,
            &[],
            FeatureGraphBuildOptions::default().with_sharp_angle_degrees(180.),
        )
        .expect("graph");
        assert!(
            !graph
                .nodes
                .iter()
                .any(|node| node.kind == FeatureKind::SharpEdge)
        );
    }

    #[test]
    fn sha256_matches_known_vector() {
        let mut hasher = Sha256::new();
        hasher.update(b"abc");
        let hash = hasher.finish();
        assert_eq!(
            hash,
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad,
            ]
        );
    }
}
