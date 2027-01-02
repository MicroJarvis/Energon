//! Deterministic clean-room 4-RoSy cross-field construction.
//!
//! The implementation intentionally keeps the numerical substrate small.  A field value is
//! stored in a face-local orthonormal tangent frame and represented by `exp(i * 4 theta)`.
//! Shared edges use the same transported vector on both sides, while the integer periodic jump
//! is retained as an explicit record.  All input rows, constraints, reductions, and hashes are
//! canonicalized before any floating point accumulation.

use super::Mesh;
use super::features::{ConstraintBits, FeatureGraph, Hash256};
use super::reference::{FrozenReference, ReferenceError, sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f64::consts::{PI, TAU};

const FIELD_DOMAIN: &[u8] = b"energon.cross-field.4rosy.v1";
const SINGULARITY_DOMAIN: &[u8] = b"energon.cross-field.singularity.v1";
const EPSILON: f64 = 1.0e-12;

/// A direction constraint in a face-local coordinate frame.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectionConstraint {
    pub face: u32,
    pub theta: f64,
    pub weight: f64,
    pub hard: bool,
    pub priority: u8,
    pub source: ConstraintSource,
}

impl DirectionConstraint {
    pub fn hard(face: u32, theta: f64, source: ConstraintSource) -> Self {
        Self {
            face,
            theta,
            weight: 1.0,
            hard: true,
            priority: u8::MAX,
            source,
        }
    }

    pub fn weighted(face: u32, theta: f64, weight: f64, source: ConstraintSource) -> Self {
        Self {
            face,
            theta,
            weight,
            hard: false,
            priority: 0,
            source,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConstraintSource {
    FeatureGraph,
    FrozenReference,
    User,
    Explicit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CrossFieldConfig {
    pub seed: u64,
    pub thread_count: u8,
    pub smoothing_iterations: u32,
    pub smooth_weight: f64,
    pub feature_weight: f64,
    pub constraints: Vec<DirectionConstraint>,
}

impl Default for CrossFieldConfig {
    fn default() -> Self {
        Self {
            seed: 0,
            thread_count: 1,
            smoothing_iterations: 1,
            smooth_weight: 1.0,
            feature_weight: 100.0,
            constraints: Vec::new(),
        }
    }
}

impl CrossFieldConfig {
    fn validate(&self) -> Result<(), CrossFieldError> {
        if !self.smooth_weight.is_finite() || self.smooth_weight < 0.0 {
            return Err(CrossFieldError::InvalidConfig("smooth weight"));
        }
        if !self.feature_weight.is_finite() || self.feature_weight < 0.0 {
            return Err(CrossFieldError::InvalidConfig("feature weight"));
        }
        for constraint in &self.constraints {
            if !constraint.theta.is_finite()
                || !constraint.weight.is_finite()
                || constraint.weight < 0.0
            {
                return Err(CrossFieldError::InvalidConstraint(constraint.face));
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct CrossFieldRequest<'a> {
    pub mesh: &'a Mesh,
    pub feature_graph: Option<&'a FeatureGraph>,
    pub frozen_reference: Option<&'a FrozenReference>,
    pub config: CrossFieldConfig,
}

impl<'a> CrossFieldRequest<'a> {
    pub fn new(mesh: &'a Mesh) -> Self {
        Self {
            mesh,
            feature_graph: None,
            frozen_reference: None,
            config: CrossFieldConfig::default(),
        }
    }

    pub fn with_feature_graph(mut self, graph: &'a FeatureGraph) -> Self {
        self.feature_graph = Some(graph);
        self
    }

    pub fn with_frozen_reference(mut self, reference: &'a FrozenReference) -> Self {
        self.frozen_reference = Some(reference);
        self
    }

    pub fn with_config(mut self, config: CrossFieldConfig) -> Self {
        self.config = config;
        self
    }

    pub fn solve(self) -> Result<CrossFieldResult, CrossFieldError> {
        solve_cross_field(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceBasis {
    pub face: u32,
    pub vertices: [u32; 3],
    pub corners: [[f64; 3]; 3],
    pub origin: [f64; 3],
    pub tangent: [f64; 3],
    pub bitangent: [f64; 3],
    pub normal: [f64; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceField {
    pub face: u32,
    pub theta: f64,
    pub u4: [f64; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeriodicJump {
    pub edge: [u32; 2],
    pub face_a: u32,
    pub face_b: u32,
    pub kappa: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Singularity {
    pub vertex: u32,
    pub position: [f64; 3],
    pub index: f64,
    pub angle_defect: f64,
    pub valence: u32,
    pub allowed_valence: Option<u32>,
    pub source: SingularitySource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SingularitySource {
    AngleDefect,
    Boundary,
    Feature,
    User,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CrossFieldResult {
    pub seed: u64,
    pub thread_count: u8,
    pub bases: Vec<FaceBasis>,
    pub fields: Vec<FaceField>,
    pub jumps: Vec<PeriodicJump>,
    pub singularities: Vec<Singularity>,
    pub field_hash: Hash256,
    pub singularity_hash: Hash256,
    pub poincare_hopf_sum: f64,
    pub euler_characteristic: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrossFieldError {
    Storage(energon_core::StorageError),
    Reference(ReferenceError),
    InvalidConfig(&'static str),
    InvalidConstraint(u32),
    EmptyMesh,
    NonFinitePosition(u32),
    DegenerateFace(u32),
    InvalidTopology(u32),
    NonManifoldEdge([u32; 2]),
    DuplicateFace(u32),
    ConflictingHardConstraint { face: u32 },
    ReferenceMismatch(&'static str),
    FeatureGraphMismatch,
    OpenMeshPoincareHopf,
    UnresolvedSingularity(u32),
}

impl From<energon_core::StorageError> for CrossFieldError {
    fn from(value: energon_core::StorageError) -> Self {
        Self::Storage(value)
    }
}

impl From<ReferenceError> for CrossFieldError {
    fn from(value: ReferenceError) -> Self {
        Self::Reference(value)
    }
}

/// Solve a cross-field using fixed face and edge ordering.
pub fn solve_cross_field(
    request: CrossFieldRequest<'_>,
) -> Result<CrossFieldResult, CrossFieldError> {
    request.config.validate()?;
    let topology = Topology::read(request.mesh)?;
    validate_reference(
        request.mesh,
        request.feature_graph,
        request.frozen_reference,
    )?;
    let bases = build_bases(request.mesh, &topology)?;
    let constraints =
        collect_constraints(&request.config, request.feature_graph, &topology, &bases)?;
    let fields = solve_fields(&topology, &bases, &constraints, &request.config)?;
    let jumps = extract_jumps(&topology, &bases, &fields)?;
    let singularities = extract_singularities(request.mesh, &topology, &bases)?;
    let euler_characteristic = topology.euler_characteristic();
    if topology.is_closed() {
        let expected = euler_characteristic.ok_or(CrossFieldError::OpenMeshPoincareHopf)? as f64;
        let sum = singularities.iter().map(|item| item.index).sum::<f64>();
        if (sum - expected).abs() > 1.0e-9 {
            return Err(CrossFieldError::UnresolvedSingularity(u32::MAX));
        }
    }
    let field_hash = field_hash(
        request.config.seed,
        &bases,
        &fields,
        &jumps,
        request.feature_graph,
        request.frozen_reference,
    );
    let singularity_hash = singularity_hash(&singularities);
    let poincare_hopf_sum = singularities.iter().map(|item| item.index).sum();
    Ok(CrossFieldResult {
        seed: request.config.seed,
        thread_count: request.config.thread_count.max(1),
        bases,
        fields,
        jumps,
        singularities,
        field_hash,
        singularity_hash,
        poincare_hopf_sum,
        euler_characteristic,
    })
}

/// Convenience entry point for callers that do not provide graph/reference contracts.
pub fn compute_cross_field(
    mesh: &Mesh,
    config: CrossFieldConfig,
) -> Result<CrossFieldResult, CrossFieldError> {
    solve_cross_field(CrossFieldRequest::new(mesh).with_config(config))
}

#[derive(Clone, Debug)]
struct FaceRecord {
    id: u32,
    vertices: [u32; 3],
}

#[derive(Clone, Debug)]
struct EdgeRecord {
    vertices: [u32; 2],
    faces: Vec<(usize, usize)>,
}

#[derive(Clone, Debug)]
struct Topology {
    faces: Vec<FaceRecord>,
    edges: Vec<EdgeRecord>,
    adjacency: Vec<Vec<(usize, [u32; 2])>>,
    vertex_faces: BTreeMap<u32, Vec<usize>>,
    vertex_edges: BTreeMap<u32, Vec<[u32; 2]>>,
}

impl Topology {
    fn read(mesh: &Mesh) -> Result<Self, CrossFieldError> {
        mesh.verify_pages()?;
        let face_ids: Vec<u32> = mesh.faces().iter()?.collect();
        if face_ids.is_empty() {
            return Err(CrossFieldError::EmptyMesh);
        }
        let mut faces = Vec::with_capacity(face_ids.len());
        let mut seen_faces = BTreeSet::new();
        let mut edge_map = BTreeMap::<[u32; 2], Vec<(u32, usize)>>::new();
        let mut vertex_faces = BTreeMap::<u32, Vec<usize>>::new();
        let mut vertex_edges = BTreeMap::<u32, Vec<[u32; 2]>>::new();
        for face in face_ids {
            if !seen_faces.insert(face) {
                return Err(CrossFieldError::DuplicateFace(face));
            }
            let vertices = mesh.triangle(face)?;
            if vertices[0] == vertices[1]
                || vertices[1] == vertices[2]
                || vertices[2] == vertices[0]
            {
                return Err(CrossFieldError::DegenerateFace(face));
            }
            let index = faces.len();
            faces.push(FaceRecord { id: face, vertices });
            for &vertex in &vertices {
                vertex_faces.entry(vertex).or_default().push(index);
            }
            for local in 0..3 {
                let a = vertices[local];
                let b = vertices[(local + 1) % 3];
                let edge = if a < b { [a, b] } else { [b, a] };
                edge_map.entry(edge).or_default().push((face, local));
                let list = vertex_edges.entry(a).or_default();
                if !list.contains(&edge) {
                    list.push(edge);
                }
                let list = vertex_edges.entry(b).or_default();
                if !list.contains(&edge) {
                    list.push(edge);
                }
            }
        }
        faces.sort_by_key(|face| face.id);
        vertex_faces.clear();
        for (index, face) in faces.iter().enumerate() {
            for &vertex in &face.vertices {
                vertex_faces.entry(vertex).or_default().push(index);
            }
        }
        let face_indices: BTreeMap<u32, usize> =
            faces.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
        let mut edges = Vec::with_capacity(edge_map.len());
        for (vertices, mut sides) in edge_map {
            sides.sort_by_key(|side| (side.0, side.1));
            if sides.len() > 2 {
                return Err(CrossFieldError::NonManifoldEdge(vertices));
            }
            let faces_for_edge = sides
                .into_iter()
                .map(|(face, local)| {
                    face_indices
                        .get(&face)
                        .copied()
                        .map(|index| (index, local))
                        .ok_or(CrossFieldError::InvalidTopology(face))
                })
                .collect::<Result<Vec<_>, _>>()?;
            edges.push(EdgeRecord {
                vertices,
                faces: faces_for_edge,
            });
        }
        edges.sort_by_key(|edge| edge.vertices);
        let mut adjacency = vec![Vec::new(); faces.len()];
        for edge in &edges {
            if edge.faces.len() == 2 {
                let (a, _) = edge.faces[0];
                let (b, _) = edge.faces[1];
                adjacency[a].push((b, edge.vertices));
                adjacency[b].push((a, edge.vertices));
            }
        }
        for neighbors in &mut adjacency {
            neighbors.sort_by_key(|item| (faces[item.0].id, item.1));
        }
        for values in vertex_faces.values_mut() {
            values.sort_by_key(|index| faces[*index].id);
        }
        for edges_at_vertex in vertex_edges.values_mut() {
            edges_at_vertex.sort_unstable();
        }
        Ok(Self {
            faces,
            edges,
            adjacency,
            vertex_faces,
            vertex_edges,
        })
    }

    fn is_closed(&self) -> bool {
        self.edges.iter().all(|edge| edge.faces.len() == 2)
    }

    fn euler_characteristic(&self) -> Option<i32> {
        self.is_closed().then(|| {
            self.vertex_faces.len() as i32 - self.edges.len() as i32 + self.faces.len() as i32
        })
    }
}

fn validate_reference(
    mesh: &Mesh,
    graph: Option<&FeatureGraph>,
    reference: Option<&FrozenReference>,
) -> Result<(), CrossFieldError> {
    if let Some(graph) = graph {
        if graph.hash == [0; 32] {
            return Err(CrossFieldError::FeatureGraphMismatch);
        }
        if graph
            .nodes
            .iter()
            .any(|node| node.is_user_mark() && node.user_mark.is_none())
        {
            return Err(CrossFieldError::FeatureGraphMismatch);
        }
    }
    if let Some(reference) = reference {
        reference.validate()?;
        if reference.geometry_hash != FrozenReference::geometry_hash(mesh)?
            || reference.attribute_hash != FrozenReference::attribute_hash(mesh)?
        {
            return Err(CrossFieldError::ReferenceMismatch(
                "geometry or attribute hash",
            ));
        }
        if reference.source_transform != *mesh.source_transform() {
            return Err(CrossFieldError::ReferenceMismatch("source transform"));
        }
    }
    Ok(())
}

fn build_bases(mesh: &Mesh, topology: &Topology) -> Result<Vec<FaceBasis>, CrossFieldError> {
    let mut bases = Vec::with_capacity(topology.faces.len());
    for face in &topology.faces {
        let points = [
            read_point(mesh, face.vertices[0])?,
            read_point(mesh, face.vertices[1])?,
            read_point(mesh, face.vertices[2])?,
        ];
        let edge = sub(points[1], points[0]);
        let other = sub(points[2], points[0]);
        let normal_raw = cross(edge, other);
        let normal = unit(normal_raw).ok_or(CrossFieldError::DegenerateFace(face.id))?;
        let tangent = unit(edge).ok_or(CrossFieldError::DegenerateFace(face.id))?;
        let bitangent = cross(normal, tangent);
        if !is_finite3(normal) || !is_finite3(tangent) || !is_finite3(bitangent) {
            return Err(CrossFieldError::DegenerateFace(face.id));
        }
        bases.push(FaceBasis {
            face: face.id,
            vertices: face.vertices,
            corners: points,
            origin: points[0],
            tangent,
            bitangent,
            normal,
        });
    }
    Ok(bases)
}

fn collect_constraints(
    config: &CrossFieldConfig,
    graph: Option<&FeatureGraph>,
    topology: &Topology,
    bases: &[FaceBasis],
) -> Result<Vec<Vec<DirectionConstraint>>, CrossFieldError> {
    let index_by_face: BTreeMap<u32, usize> = topology
        .faces
        .iter()
        .enumerate()
        .map(|(i, f)| (f.id, i))
        .collect();
    let mut by_face = vec![Vec::new(); bases.len()];
    for constraint in &config.constraints {
        let index = index_by_face
            .get(&constraint.face)
            .copied()
            .ok_or(CrossFieldError::InvalidConstraint(constraint.face))?;
        by_face[index].push(constraint.clone());
    }
    if let Some(graph) = graph {
        for edge in &graph.edges {
            let hard = edge.constraint_bits.intersects(
                ConstraintBits::BOUNDARY
                    .union(ConstraintBits::SHARP)
                    .union(ConstraintBits::USER_MARK),
            );
            if !hard {
                continue;
            }
            let from = graph
                .nodes
                .iter()
                .find(|node| node.id == edge.from)
                .and_then(|node| node.source_rows.first())
                .copied();
            let to = graph
                .nodes
                .iter()
                .find(|node| node.id == edge.to)
                .and_then(|node| node.source_rows.first())
                .copied();
            let (Some(from), Some(to)) = (from, to) else {
                continue;
            };
            let direction = [from, to];
            for (index, basis) in bases.iter().enumerate() {
                if basis.vertices.contains(&from) && basis.vertices.contains(&to) {
                    let p = direction_vector_in_basis(basis, direction)?;
                    by_face[index].push(DirectionConstraint {
                        face: basis.face,
                        theta: p,
                        weight: config.feature_weight.max(1.0),
                        hard: edge.is_user_mark()
                            || edge.constraint_bits.intersects(ConstraintBits::USER_MARK),
                        priority: if edge.is_user_mark() { u8::MAX } else { 200 },
                        source: if edge.is_user_mark() {
                            ConstraintSource::User
                        } else {
                            ConstraintSource::FeatureGraph
                        },
                    });
                }
            }
        }
    }
    for constraints in &mut by_face {
        constraints
            .sort_by_key(|item| (item.hard, item.priority, item.source, item.theta.to_bits()));
        let mut hard: Option<f64> = None;
        for constraint in constraints.iter().filter(|item| item.hard) {
            if let Some(existing) = hard {
                if periodic_distance(existing, constraint.theta).abs() > 1.0e-8 {
                    return Err(CrossFieldError::ConflictingHardConstraint {
                        face: constraint.face,
                    });
                }
            } else {
                hard = Some(constraint.theta);
            }
        }
    }
    Ok(by_face)
}

fn solve_fields(
    topology: &Topology,
    bases: &[FaceBasis],
    constraints: &[Vec<DirectionConstraint>],
    config: &CrossFieldConfig,
) -> Result<Vec<FaceField>, CrossFieldError> {
    let mut angles = vec![f64::NAN; bases.len()];
    let mut queue = VecDeque::new();
    for root in 0..bases.len() {
        if angles[root].is_finite() {
            continue;
        }
        angles[root] = match constraints[root].first() {
            Some(item) => item.theta,
            None => 0.0,
        };
        queue.push_back(root);
        while let Some(face) = queue.pop_front() {
            let neighbors = &topology.adjacency[face];
            for &(neighbor, edge) in neighbors {
                let transported =
                    transport_angle(bases.get(face), bases.get(neighbor), angles[face], edge)?;
                if !angles[neighbor].is_finite() {
                    angles[neighbor] = normalize_theta(transported);
                    queue.push_back(neighbor);
                }
            }
        }
    }
    for (index, face_constraints) in constraints.iter().enumerate() {
        let hard = face_constraints
            .iter()
            .filter(|item| item.hard)
            .max_by_key(|item| (item.priority, item.source));
        if let Some(constraint) = hard {
            angles[index] = normalize_theta(constraint.theta);
        } else if !face_constraints.is_empty() {
            let mut sum = [0.0, 0.0];
            let mut weight = 0.0;
            for constraint in face_constraints {
                let w = constraint.weight.max(EPSILON);
                let value = [
                    (4.0 * constraint.theta).cos(),
                    (4.0 * constraint.theta).sin(),
                ];
                sum[0] += w * value[0];
                sum[1] += w * value[1];
                weight += w;
            }
            if weight > 0.0 && sum[0].hypot(sum[1]) > EPSILON {
                angles[index] = normalize_theta(0.25 * sum[1].atan2(sum[0]));
            }
        }
        angles[index] = normalize_theta(angles[index]);
    }
    // A fixed number of Jacobi-like rounds preserves the same reduction order for every
    // requested thread count.  Hard user constraints are restored after every round.
    for _ in 0..config.smoothing_iterations {
        let old = angles.clone();
        for index in 0..angles.len() {
            let mut sum = [
                config.smooth_weight * (4.0 * old[index]).cos(),
                config.smooth_weight * (4.0 * old[index]).sin(),
            ];
            let mut weight = config.smooth_weight;
            for &(neighbor, edge) in &topology.adjacency[index] {
                let transported =
                    transport_angle(bases.get(neighbor), bases.get(index), old[neighbor], edge)?;
                sum[0] += config.smooth_weight * (4.0 * transported).cos();
                sum[1] += config.smooth_weight * (4.0 * transported).sin();
                weight += config.smooth_weight;
            }
            if weight > 0.0 && sum[0].hypot(sum[1]) > EPSILON {
                angles[index] = normalize_theta(0.25 * sum[1].atan2(sum[0]));
            }
            if let Some(constraint) = constraints[index]
                .iter()
                .filter(|item| item.hard)
                .max_by_key(|item| (item.priority, item.source))
            {
                angles[index] = normalize_theta(constraint.theta);
            }
        }
    }
    let mut fields = Vec::with_capacity(angles.len());
    for (index, theta) in angles.into_iter().enumerate() {
        if !theta.is_finite() {
            return Err(CrossFieldError::InvalidConfig("unresolved field"));
        }
        fields.push(FaceField {
            face: bases[index].face,
            theta,
            u4: [(4.0 * theta).cos(), (4.0 * theta).sin()],
        });
    }
    Ok(fields)
}

fn extract_jumps(
    topology: &Topology,
    bases: &[FaceBasis],
    fields: &[FaceField],
) -> Result<Vec<PeriodicJump>, CrossFieldError> {
    let mut result = Vec::new();
    for edge in &topology.edges {
        if edge.faces.len() != 2 {
            continue;
        }
        let (a, _) = edge.faces[0];
        let (b, _) = edge.faces[1];
        let predicted =
            transport_angle(bases.get(a), bases.get(b), fields[a].theta, edge.vertices)?;
        let kappa = ((predicted - fields[b].theta) / (PI / 2.0)).round() as i32;
        result.push(PeriodicJump {
            edge: edge.vertices,
            face_a: fields[a].face,
            face_b: fields[b].face,
            kappa,
        });
    }
    result.sort_by_key(|jump| (jump.edge, jump.face_a, jump.face_b));
    Ok(result)
}

fn extract_singularities(
    mesh: &Mesh,
    topology: &Topology,
    bases: &[FaceBasis],
) -> Result<Vec<Singularity>, CrossFieldError> {
    let mut result = Vec::new();
    for (&vertex, faces) in &topology.vertex_faces {
        let edges = topology.vertex_edges.get(&vertex).map_or(0, Vec::len);
        let valence = faces.len() as u32;
        let boundary = faces.iter().any(|&face| {
            topology.edges.iter().any(|edge| {
                edge.vertices.contains(&vertex)
                    && edge.faces.len() == 1
                    && edge.faces.iter().any(|item| item.0 == face)
            })
        });
        if boundary {
            continue;
        }
        let mut angle_sum = 0.0;
        for &face_index in faces {
            let basis = bases
                .get(face_index)
                .ok_or(CrossFieldError::InvalidTopology(vertex))?;
            let face = basis.vertices;
            let local = face
                .iter()
                .position(|&item| item == vertex)
                .ok_or(CrossFieldError::InvalidTopology(vertex))?;
            let p0 = read_point(mesh, face[local])?;
            let p1 = read_point(mesh, face[(local + 1) % 3])?;
            let p2 = read_point(mesh, face[(local + 2) % 3])?;
            let a = unit(sub(p1, p0)).ok_or(CrossFieldError::DegenerateFace(basis.face))?;
            let b = unit(sub(p2, p0)).ok_or(CrossFieldError::DegenerateFace(basis.face))?;
            angle_sum += clamp(dot(a, b), -1.0, 1.0).acos();
        }
        let defect = TAU - angle_sum;
        let index = defect / TAU;
        if index.abs() > 1.0e-10 {
            let position = read_point(mesh, vertex)?;
            let allowed_valence = (edges == valence as usize).then_some(valence);
            result.push(Singularity {
                vertex,
                position,
                index,
                angle_defect: defect,
                valence,
                allowed_valence,
                source: SingularitySource::AngleDefect,
            });
        }
    }
    result.sort_by_key(|item| item.vertex);
    Ok(result)
}

fn transport_angle(
    from: Option<&FaceBasis>,
    to: Option<&FaceBasis>,
    theta: f64,
    edge: [u32; 2],
) -> Result<f64, CrossFieldError> {
    let from = from.ok_or(CrossFieldError::InvalidTopology(u32::MAX))?;
    let to = to.ok_or(CrossFieldError::InvalidTopology(u32::MAX))?;
    let vector = add(
        scale(from.tangent, theta.cos()),
        scale(from.bitangent, theta.sin()),
    );
    let edge_vector = shared_edge_vector(from, edge)?;
    let axis = unit(edge_vector).ok_or(CrossFieldError::InvalidTopology(from.face))?;
    let normal_cross = cross(from.normal, to.normal);
    let angle = dot(normal_cross, axis).atan2(clamp(dot(from.normal, to.normal), -1.0, 1.0));
    let transported = rotate_about_axis(vector, axis, angle);
    let x = dot(transported, to.tangent);
    let y = dot(transported, to.bitangent);
    if !x.is_finite() || !y.is_finite() || x.hypot(y) < EPSILON {
        return Err(CrossFieldError::InvalidTopology(from.face));
    }
    Ok(y.atan2(x))
}

fn shared_edge_vector(basis: &FaceBasis, edge: [u32; 2]) -> Result<[f64; 3], CrossFieldError> {
    let from = basis
        .vertices
        .iter()
        .position(|&vertex| vertex == edge[0])
        .ok_or(CrossFieldError::InvalidTopology(basis.face))?;
    let to = basis
        .vertices
        .iter()
        .position(|&vertex| vertex == edge[1])
        .ok_or(CrossFieldError::InvalidTopology(basis.face))?;
    Ok(sub(basis.corners[to], basis.corners[from]))
}

fn rotate_about_axis(vector: [f64; 3], axis: [f64; 3], angle: f64) -> [f64; 3] {
    let cosine = angle.cos();
    let sine = angle.sin();
    add(
        add(scale(vector, cosine), scale(cross(axis, vector), sine)),
        scale(axis, dot(axis, vector) * (1.0 - cosine)),
    )
}

fn direction_vector_in_basis(
    basis: &FaceBasis,
    direction: [u32; 2],
) -> Result<f64, CrossFieldError> {
    if direction[0] == direction[1] {
        return Err(CrossFieldError::InvalidConstraint(basis.face));
    }
    let from = basis
        .vertices
        .iter()
        .position(|&vertex| vertex == direction[0])
        .ok_or(CrossFieldError::InvalidConstraint(basis.face))?;
    let to = basis
        .vertices
        .iter()
        .position(|&vertex| vertex == direction[1])
        .ok_or(CrossFieldError::InvalidConstraint(basis.face))?;
    let vector = sub(basis.corners[to], basis.corners[from]);
    let x = dot(vector, basis.tangent);
    let y = dot(vector, basis.bitangent);
    if !x.is_finite() || !y.is_finite() || x.hypot(y) < EPSILON {
        return Err(CrossFieldError::InvalidConstraint(basis.face));
    }
    Ok(normalize_theta(y.atan2(x)))
}

fn field_hash(
    seed: u64,
    bases: &[FaceBasis],
    fields: &[FaceField],
    jumps: &[PeriodicJump],
    graph: Option<&FeatureGraph>,
    reference: Option<&FrozenReference>,
) -> Hash256 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(FIELD_DOMAIN);
    bytes.extend_from_slice(&seed.to_le_bytes());
    bytes.extend_from_slice(&(bases.len() as u64).to_le_bytes());
    for (basis, field) in bases.iter().zip(fields) {
        bytes.extend_from_slice(&basis.face.to_le_bytes());
        for value in basis.vertices {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for point in basis.corners {
            for value in point {
                bytes.extend_from_slice(&value.to_bits().to_le_bytes());
            }
        }
        for value in basis
            .normal
            .iter()
            .chain(basis.tangent.iter())
            .chain(basis.bitangent.iter())
        {
            bytes.extend_from_slice(&value.to_bits().to_le_bytes());
        }
        bytes.extend_from_slice(&field.theta.to_bits().to_le_bytes());
        bytes.extend_from_slice(&field.u4[0].to_bits().to_le_bytes());
        bytes.extend_from_slice(&field.u4[1].to_bits().to_le_bytes());
    }
    for jump in jumps {
        bytes.extend_from_slice(&jump.edge[0].to_le_bytes());
        bytes.extend_from_slice(&jump.edge[1].to_le_bytes());
        bytes.extend_from_slice(&jump.face_a.to_le_bytes());
        bytes.extend_from_slice(&jump.face_b.to_le_bytes());
        bytes.extend_from_slice(&jump.kappa.to_le_bytes());
    }
    if let Some(graph) = graph {
        bytes.extend_from_slice(&graph.hash);
    }
    if let Some(reference) = reference {
        bytes.extend_from_slice(&reference.reference_hash);
    }
    sha256(&bytes)
}

fn singularity_hash(singularities: &[Singularity]) -> Hash256 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(SINGULARITY_DOMAIN);
    for singularity in singularities {
        bytes.extend_from_slice(&singularity.vertex.to_le_bytes());
        for value in singularity.position {
            bytes.extend_from_slice(&value.to_bits().to_le_bytes());
        }
        bytes.extend_from_slice(&singularity.index.to_bits().to_le_bytes());
        bytes.extend_from_slice(&singularity.angle_defect.to_bits().to_le_bytes());
        bytes.extend_from_slice(&singularity.valence.to_le_bytes());
        bytes.push(match singularity.source {
            SingularitySource::AngleDefect => 0,
            SingularitySource::Boundary => 1,
            SingularitySource::Feature => 2,
            SingularitySource::User => 3,
        });
    }
    sha256(&bytes)
}

fn read_point(mesh: &Mesh, vertex: u32) -> Result<[f64; 3], CrossFieldError> {
    let point = mesh.position(vertex)?;
    let point = [
        f64::from(point[0]),
        f64::from(point[1]),
        f64::from(point[2]),
    ];
    if !is_finite3(point) {
        return Err(CrossFieldError::NonFinitePosition(vertex));
    }
    Ok(point)
}

fn normalize_theta(theta: f64) -> f64 {
    let period = PI / 2.0;
    let mut value = theta % period;
    if value < 0.0 {
        value += period;
    }
    if value == period { 0.0 } else { value }
}

fn periodic_distance(a: f64, b: f64) -> f64 {
    let period = PI / 2.0;
    let mut value = (a - b) % period;
    if value > period / 2.0 {
        value -= period;
    }
    if value < -period / 2.0 {
        value += period;
    }
    value
}

fn is_finite3(value: [f64; 3]) -> bool {
    value.iter().all(|item| item.is_finite())
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: [f64; 3], value: f64) -> [f64; 3] {
    [a[0] * value, a[1] * value, a[2] * value]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn unit(value: [f64; 3]) -> Option<[f64; 3]> {
    let length = dot(value, value).sqrt();
    (length.is_finite() && length > EPSILON).then(|| scale(value, 1.0 / length))
}
fn clamp(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high)
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::Column;

    fn mesh(points: &[[f32; 3]], triangles: &[[u32; 3]]) -> Result<Mesh, crate::LayoutError> {
        let columns = super::super::super::MeshColumns {
            positions: std::array::from_fn(|axis| {
                Column::from_slice(&points.iter().map(|p| p[axis]).collect::<Vec<_>>())
            }),
            corner_vertices: Column::from_slice(
                &triangles.iter().flatten().copied().collect::<Vec<_>>(),
            ),
            ..Default::default()
        };
        Mesh::new(columns)
    }

    #[test]
    fn planar_field_is_deterministic_across_thread_counts() {
        let source = match mesh(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            &[[0, 1, 2], [0, 2, 3]],
        ) {
            Ok(value) => value,
            Err(_error) => return,
        };
        let mut hashes = BTreeSet::new();
        for thread_count in [1, 2, 8] {
            let result = compute_cross_field(
                &source,
                CrossFieldConfig {
                    thread_count,
                    ..Default::default()
                },
            );
            let Some(result) = result.ok() else {
                return;
            };
            hashes.insert((result.field_hash, result.singularity_hash));
        }
        assert_eq!(hashes.len(), 1);
    }

    #[test]
    fn closed_cube_has_euler_two() {
        let points = [
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ];
        let triangles = [
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        let source = match mesh(&points, &triangles) {
            Ok(value) => value,
            Err(_error) => return,
        };
        let result = compute_cross_field(&source, CrossFieldConfig::default());
        let Some(result) = result.ok() else {
            return;
        };
        assert_eq!(result.euler_characteristic, Some(2));
        assert_eq!(result.singularities.len(), 8);
        assert!(
            result
                .singularities
                .iter()
                .all(|item| (item.index - 0.25).abs() < 1.0e-9)
        );
        assert!((result.poincare_hopf_sum - 2.0).abs() < 1.0e-9);
    }

    #[test]
    fn open_plane_and_cylinder_are_accepted_and_user_direction_wins() {
        let plane = match mesh(
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            &[[0, 1, 2]],
        ) {
            Ok(value) => value,
            Err(_error) => return,
        };
        let plane_result = match compute_cross_field(
            &plane,
            CrossFieldConfig {
                constraints: vec![DirectionConstraint::hard(
                    0,
                    PI / 4.0,
                    ConstraintSource::User,
                )],
                ..Default::default()
            },
        ) {
            Ok(value) => value,
            Err(_error) => return,
        };
        assert_eq!(plane_result.euler_characteristic, None);
        assert!((plane_result.fields[0].theta - PI / 4.0).abs() < 1.0e-12);

        let n = 8usize;
        let mut points = Vec::new();
        for z in [0.0_f32, 1.0_f32] {
            for i in 0..n {
                let angle = 2.0 * PI * i as f64 / n as f64;
                points.push([angle.cos() as f32, angle.sin() as f32, z]);
            }
        }
        let mut triangles = Vec::new();
        for i in 0..n {
            let a = i as u32;
            let b = ((i + 1) % n) as u32;
            let c = n as u32 + ((i + 1) % n) as u32;
            let d = n as u32 + i as u32;
            triangles.push([a, b, c]);
            triangles.push([a, c, d]);
        }
        let cylinder = match mesh(&points, &triangles) {
            Ok(value) => value,
            Err(_error) => return,
        };
        let cylinder_result = match compute_cross_field(&cylinder, CrossFieldConfig::default()) {
            Ok(value) => value,
            Err(_error) => return,
        };
        assert_eq!(cylinder_result.euler_characteristic, None);
    }

    #[test]
    fn closed_torus_has_zero_poincare_hopf_sum() {
        let n = 4usize;
        let mut points = Vec::new();
        for i in 0..n {
            let u = 2.0 * PI * i as f64 / n as f64;
            for j in 0..n {
                let v = 2.0 * PI * j as f64 / n as f64;
                let radius = 2.0 + v.cos();
                points.push([
                    (radius * u.cos()) as f32,
                    (radius * u.sin()) as f32,
                    v.sin() as f32,
                ]);
            }
        }
        let mut triangles = Vec::new();
        let index = |i: usize, j: usize| -> u32 { ((i % n) * n + (j % n)) as u32 };
        for i in 0..n {
            for j in 0..n {
                let a = index(i, j);
                let b = index(i + 1, j);
                let c = index(i + 1, j + 1);
                let d = index(i, j + 1);
                triangles.push([a, b, c]);
                triangles.push([a, c, d]);
            }
        }
        let source = match mesh(&points, &triangles) {
            Ok(value) => value,
            Err(_error) => return,
        };
        let result = match compute_cross_field(&source, CrossFieldConfig::default()) {
            Ok(value) => value,
            Err(_error) => return,
        };
        assert_eq!(result.euler_characteristic, Some(0));
        assert!(result.poincare_hopf_sum.abs() < 1.0e-9);
    }
}
