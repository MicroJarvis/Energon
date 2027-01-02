//! Deterministic frozen-reference geometry and query substrate.
//!
//! The baseline uses a validated deterministic triangle index and conservative BVH traversal.
//! BVH parameters and canonical triangle order are part of the reference hash.

use crate::Mesh;
use crate::mesh::features::Hash256;
use energon_core::StorageError;

const HASH_DOMAIN: &[u8] = b"energon.frozen-reference.v1";
const MAX_SAMPLES: u32 = 10_000_000;

pub use crate::mesh::features::Hash256 as ReferenceHash;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tolerance {
    pub position_m: f64,
    pub normal_cos: f64,
}

impl Default for Tolerance {
    fn default() -> Self {
        Self {
            position_m: 1e-6,
            normal_cos: 0.9,
        }
    }
}

impl Tolerance {
    fn validate(self) -> Result<Self, ReferenceError> {
        if !self.position_m.is_finite() || self.position_m < 0.0 {
            return Err(ReferenceError::InvalidInput("position tolerance"));
        }
        if !self.normal_cos.is_finite() || !(-1.0..=1.0).contains(&self.normal_cos) {
            return Err(ReferenceError::InvalidInput("normal cosine tolerance"));
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BvhParameters {
    pub leaf_size: u16,
    pub max_depth: u16,
}

impl Default for BvhParameters {
    fn default() -> Self {
        Self {
            leaf_size: 8,
            max_depth: 32,
        }
    }
}

impl BvhParameters {
    fn validate(self) -> Result<Self, ReferenceError> {
        if self.leaf_size == 0
            || self.leaf_size > 1024
            || self.max_depth == 0
            || self.max_depth > 256
        {
            return Err(ReferenceError::InvalidInput("BVH parameters"));
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplingStrategy {
    pub sample_count: u32,
    pub coverage_target: f64,
    pub checker_version: u32,
}

impl Default for SamplingStrategy {
    fn default() -> Self {
        Self {
            sample_count: 4096,
            coverage_target: 1.0,
            checker_version: 1,
        }
    }
}

impl SamplingStrategy {
    fn validate(self) -> Result<Self, ReferenceError> {
        if self.sample_count == 0 || self.sample_count > MAX_SAMPLES {
            return Err(ReferenceError::InvalidInput("sample count"));
        }
        if !self.coverage_target.is_finite() || !(0.0..=1.0).contains(&self.coverage_target) {
            return Err(ReferenceError::InvalidInput("coverage target"));
        }
        if self.checker_version == 0 {
            return Err(ReferenceError::InvalidInput("checker version"));
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrozenReferenceOptions {
    pub source_asset: u128,
    pub source_revision: u64,
    pub feature_graph_hash: Hash256,
    pub selection_hash: Hash256,
    pub tolerance: Tolerance,
    pub bvh: BvhParameters,
    pub sampling: SamplingStrategy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrozenReference {
    pub source_asset: u128,
    pub source_revision: u64,
    pub topology_revision: u64,
    pub topology_hash: Hash256,
    pub geometry_hash: Hash256,
    pub attribute_hash: Hash256,
    pub feature_graph_hash: Hash256,
    pub selection_hash: Hash256,
    pub source_transform: energon_core::SourceTransform,
    pub tolerance: Tolerance,
    pub bvh: BvhParameters,
    pub sampling: SamplingStrategy,
    pub reference_hash: Hash256,
    triangles: Vec<Triangle>,
    bvh_nodes: Vec<BvhNode>,
    bvh_indices: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Triangle {
    face: u32,
    vertices: [u32; 3],
    points: [[f64; 3]; 3],
    normal: [f64; 3],
    bounds: Bounds,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    lo: [f64; 3],
    hi: [f64; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BvhNode {
    bounds: Bounds,
    min_face: u32,
    start: u32,
    end: u32,
    left: u32,
    right: u32,
}

#[derive(Clone, Debug)]
struct BvhSurface {
    triangles: Vec<Triangle>,
    nodes: Vec<BvhNode>,
    indices: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ProjectionCandidate(f64, u32, [f64; 3], [f64; 3], [f64; 3]);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BvhQueryStats {
    pub nodes_visited: u64,
    pub leaves_visited: u64,
    pub triangles_tested: u64,
    pub nodes_pruned: u64,
}

impl BvhQueryStats {
    fn add(&mut self, other: Self) {
        self.nodes_visited += other.nodes_visited;
        self.leaves_visited += other.leaves_visited;
        self.triangles_tested += other.triangles_tested;
        self.nodes_pruned += other.nodes_pruned;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projection {
    pub reference_hash: Hash256,
    pub face: u32,
    pub barycentric: [f64; 3],
    pub point: [f64; 3],
    pub normal: [f64; 3],
    pub distance_m: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionQuery {
    pub projection: Projection,
    pub stats: BvhQueryStats,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalConsistency {
    pub reference_hash: Hash256,
    pub cosine: f64,
    pub error: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviationStatistics {
    pub reference_hash: Hash256,
    pub coverage: f64,
    pub samples: u32,
    pub minimum_m: f64,
    pub maximum_m: f64,
    pub mean_m: f64,
    pub rms_m: f64,
    pub p95_m: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviationQuery {
    pub statistics: DeviationStatistics,
    pub stats: BvhQueryStats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeatureDeviation {
    pub reference_hash: Hash256,
    pub feature_faces: Vec<u32>,
    pub maximum_m: f64,
    pub mean_m: f64,
    pub coverage: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelfIntersectionReport {
    pub reference_hash: Hash256,
    pub pairs: Vec<[u32; 2]>,
    pub tested_faces: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelfIntersectionQuery {
    pub report: SelfIntersectionReport,
    pub stats: BvhQueryStats,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReferenceError {
    Storage(StorageError),
    InvalidInput(&'static str),
    EmptyReference,
    NoHit,
    ReferenceHashMismatch { expected: Hash256, actual: Hash256 },
    MalformedEncoding,
}

impl From<StorageError> for ReferenceError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

impl FrozenReference {
    pub fn new(mesh: &Mesh, options: FrozenReferenceOptions) -> Result<Self, ReferenceError> {
        Self::from_mesh(mesh, options)
    }

    pub fn from_mesh(mesh: &Mesh, options: FrozenReferenceOptions) -> Result<Self, ReferenceError> {
        mesh.verify_pages()?;
        let tolerance = options.tolerance.validate()?;
        let bvh = options.bvh.validate()?;
        let sampling = options.sampling.validate()?;
        let (_data_revision, topology_revision) = mesh.stamp.revisions();
        let (geometry_hash, attribute_hash, topology_hash) = mesh_hashes(mesh)?;
        let mut triangles = Vec::new();
        for face in mesh.faces().iter()? {
            let vertices = mesh.triangle(face)?;
            let points = [
                point(mesh.position(vertices[0])?),
                point(mesh.position(vertices[1])?),
                point(mesh.position(vertices[2])?),
            ];
            let normal = unit(cross(sub(points[1], points[0]), sub(points[2], points[0])))
                .ok_or(ReferenceError::InvalidInput("degenerate triangle"))?;
            triangles.push(Triangle {
                face,
                vertices,
                points,
                normal,
                bounds: triangle_bounds(points),
            });
        }
        triangles.sort_by_key(|triangle| triangle.face);
        if triangles.is_empty() {
            return Err(ReferenceError::EmptyReference);
        }
        let (bvh_nodes, bvh_indices) = build_bvh(&triangles, bvh);
        let reference_hash = reference_hash(
            options.source_asset,
            options.source_revision,
            topology_revision,
            topology_hash,
            geometry_hash,
            attribute_hash,
            options.feature_graph_hash,
            options.selection_hash,
            mesh.source_transform(),
            tolerance,
            bvh,
            sampling,
        );
        Ok(Self {
            source_asset: options.source_asset,
            source_revision: options.source_revision,
            topology_revision,
            topology_hash,
            geometry_hash,
            attribute_hash,
            feature_graph_hash: options.feature_graph_hash,
            selection_hash: options.selection_hash,
            source_transform: mesh.source_transform().clone(),
            tolerance,
            bvh,
            sampling,
            reference_hash,
            triangles,
            bvh_nodes,
            bvh_indices,
        })
    }

    pub fn geometry_hash(mesh: &Mesh) -> Result<Hash256, ReferenceError> {
        mesh.verify_pages()?;
        Ok(mesh_hashes(mesh)?.0)
    }

    pub fn topology_hash(mesh: &Mesh) -> Result<Hash256, ReferenceError> {
        mesh.verify_pages()?;
        Ok(mesh_hashes(mesh)?.2)
    }

    pub fn attribute_hash(mesh: &Mesh) -> Result<Hash256, ReferenceError> {
        mesh.verify_pages()?;
        Ok(mesh_hashes(mesh)?.1)
    }

    pub const fn hash(&self) -> Hash256 {
        self.reference_hash
    }

    pub(crate) fn face_count(&self) -> usize {
        self.triangles.len()
    }

    pub(crate) fn referenced_vertex_count(&self) -> usize {
        let mut vertices = self
            .triangles
            .iter()
            .flat_map(|triangle| triangle.vertices)
            .collect::<Vec<_>>();
        vertices.sort_unstable();
        vertices.dedup();
        vertices.len()
    }

    pub fn bvh_node_count(&self) -> usize {
        self.bvh_nodes.len()
    }

    pub fn validate(&self) -> Result<(), ReferenceError> {
        if self.reference_hash == [0; 32]
            || self.triangles.is_empty()
            || self.tolerance != self.tolerance.validate()?
            || self.bvh != self.bvh.validate()?
            || self.sampling != self.sampling.validate()?
        {
            return Err(ReferenceError::MalformedEncoding);
        }
        let expected = reference_hash(
            self.source_asset,
            self.source_revision,
            self.topology_revision,
            self.topology_hash,
            self.geometry_hash,
            self.attribute_hash,
            self.feature_graph_hash,
            self.selection_hash,
            &self.source_transform,
            self.tolerance,
            self.bvh,
            self.sampling,
        );
        if expected != self.reference_hash {
            return Err(ReferenceError::MalformedEncoding);
        }
        let (nodes, indices) = build_bvh(&self.triangles, self.bvh);
        if nodes != self.bvh_nodes || indices != self.bvh_indices {
            return Err(ReferenceError::MalformedEncoding);
        }
        Ok(())
    }

    pub fn project(
        &self,
        point: [f64; 3],
        expected_hash: Hash256,
    ) -> Result<Projection, ReferenceError> {
        self.project_with_stats(point, expected_hash)
            .map(|query| query.projection)
    }

    pub fn project_with_stats(
        &self,
        point: [f64; 3],
        expected_hash: Hash256,
    ) -> Result<ProjectionQuery, ReferenceError> {
        self.check_hash(expected_hash)?;
        if !point.iter().all(|value| value.is_finite()) {
            return Err(ReferenceError::InvalidInput("query point"));
        }
        let (candidate, stats) =
            nearest_surface(&self.triangles, &self.bvh_nodes, &self.bvh_indices, point)?;
        Ok(ProjectionQuery {
            projection: Projection {
                reference_hash: self.reference_hash,
                face: candidate.1,
                barycentric: candidate.3,
                point: candidate.2,
                normal: candidate.4,
                distance_m: candidate.0,
            },
            stats,
        })
    }

    pub fn nearest_point(
        &self,
        point: [f64; 3],
        expected_hash: Hash256,
    ) -> Result<Projection, ReferenceError> {
        self.project(point, expected_hash)
    }

    pub fn normal_consistency(
        &self,
        point: [f64; 3],
        normal: [f64; 3],
        expected_hash: Hash256,
    ) -> Result<NormalConsistency, ReferenceError> {
        let projection = self.project(point, expected_hash)?;
        let query_normal = unit(normal).ok_or(ReferenceError::InvalidInput("query normal"))?;
        let cosine = dot(query_normal, projection.normal).clamp(-1.0, 1.0);
        Ok(NormalConsistency {
            reference_hash: self.reference_hash,
            cosine,
            error: 1.0 - cosine,
        })
    }

    pub fn normal_consistency_error(
        &self,
        point: [f64; 3],
        normal: [f64; 3],
        expected_hash: Hash256,
    ) -> Result<NormalConsistency, ReferenceError> {
        self.normal_consistency(point, normal, expected_hash)
    }

    pub fn surface_deviation(
        &self,
        mesh: &Mesh,
        expected_hash: Hash256,
    ) -> Result<DeviationStatistics, ReferenceError> {
        self.surface_deviation_with_stats(mesh, expected_hash)
            .map(|query| query.statistics)
    }

    pub fn surface_deviation_with_stats(
        &self,
        mesh: &Mesh,
        expected_hash: Hash256,
    ) -> Result<DeviationQuery, ReferenceError> {
        self.check_hash(expected_hash)?;
        mesh.verify_pages()?;
        let triangles = read_mesh_triangles(mesh)?;
        let samples = select_samples(&triangles, self.sampling.sample_count);
        if samples.is_empty() {
            return Err(ReferenceError::NoHit);
        }
        let mut distances = Vec::with_capacity(samples.len());
        let mut query_stats = BvhQueryStats::default();
        for triangle in &samples {
            let (candidate, stats) = nearest_surface(
                &self.triangles,
                &self.bvh_nodes,
                &self.bvh_indices,
                centroid(triangle.points),
            )?;
            query_stats.add(stats);
            distances.push(candidate.0);
        }
        Ok(DeviationQuery {
            statistics: statistics(
                self.reference_hash,
                distances,
                samples.len() as u32,
                triangles.len(),
            ),
            stats: query_stats,
        })
    }

    pub fn symmetric_surface_deviation(
        &self,
        mesh: &Mesh,
        expected_hash: Hash256,
    ) -> Result<DeviationStatistics, ReferenceError> {
        self.symmetric_surface_deviation_with_stats(mesh, expected_hash)
            .map(|query| query.statistics)
    }

    pub fn symmetric_surface_deviation_with_stats(
        &self,
        mesh: &Mesh,
        expected_hash: Hash256,
    ) -> Result<DeviationQuery, ReferenceError> {
        self.check_hash(expected_hash)?;
        mesh.verify_pages()?;
        let candidate_triangles = read_mesh_triangles(mesh)?;
        if candidate_triangles.is_empty() {
            return Err(ReferenceError::NoHit);
        }
        let candidate_surface = make_bvh_surface(candidate_triangles, self.bvh);
        let reference_samples = select_samples(&self.triangles, self.sampling.sample_count);
        let candidate_samples =
            select_samples(&candidate_surface.triangles, self.sampling.sample_count);
        if reference_samples.is_empty() || candidate_samples.is_empty() {
            return Err(ReferenceError::NoHit);
        }
        let mut distances = Vec::with_capacity(reference_samples.len() + candidate_samples.len());
        let mut query_stats = BvhQueryStats::default();
        for triangle in &candidate_samples {
            let (candidate, stats) = nearest_surface(
                &self.triangles,
                &self.bvh_nodes,
                &self.bvh_indices,
                centroid(triangle.points),
            )?;
            query_stats.add(stats);
            distances.push(candidate.0);
        }
        for triangle in &reference_samples {
            let (candidate, stats) = nearest_surface(
                &candidate_surface.triangles,
                &candidate_surface.nodes,
                &candidate_surface.indices,
                centroid(triangle.points),
            )?;
            query_stats.add(stats);
            distances.push(candidate.0);
        }
        let sample_count = distances.len() as u32;
        Ok(DeviationQuery {
            statistics: statistics(
                self.reference_hash,
                distances,
                sample_count,
                self.triangles.len() + candidate_surface.triangles.len(),
            ),
            stats: query_stats,
        })
    }

    pub fn one_way_surface_deviation(
        &self,
        mesh: &Mesh,
        expected_hash: Hash256,
    ) -> Result<DeviationStatistics, ReferenceError> {
        self.surface_deviation(mesh, expected_hash)
    }

    pub fn feature_deviation(
        &self,
        mesh: &Mesh,
        feature_faces: &[u32],
        expected_hash: Hash256,
    ) -> Result<FeatureDeviation, ReferenceError> {
        self.check_hash(expected_hash)?;
        mesh.verify_pages()?;
        let mut distances = Vec::new();
        let mut canonical = feature_faces.to_vec();
        canonical.sort_unstable();
        canonical.dedup();
        for &face in &canonical {
            let triangle = mesh_triangle(mesh, face)?;
            let (candidate, _) = nearest_surface(
                &self.triangles,
                &self.bvh_nodes,
                &self.bvh_indices,
                centroid(triangle.points),
            )?;
            distances.push(candidate.0);
        }
        if distances.is_empty() {
            return Err(ReferenceError::NoHit);
        }
        let mean_m = distances.iter().sum::<f64>() / distances.len() as f64;
        Ok(FeatureDeviation {
            reference_hash: self.reference_hash,
            feature_faces: canonical,
            maximum_m: distances.iter().copied().fold(0.0, f64::max),
            mean_m,
            coverage: distances.len() as f64 / feature_faces.len().max(1) as f64,
        })
    }

    pub fn local_self_intersections(
        &self,
        expected_hash: Hash256,
        center: [f64; 3],
        radius_m: f64,
    ) -> Result<SelfIntersectionReport, ReferenceError> {
        self.local_self_intersections_with_stats(expected_hash, center, radius_m)
            .map(|query| query.report)
    }

    pub fn local_self_intersections_with_stats(
        &self,
        expected_hash: Hash256,
        center: [f64; 3],
        radius_m: f64,
    ) -> Result<SelfIntersectionQuery, ReferenceError> {
        self.check_hash(expected_hash)?;
        if !center.iter().all(|value| value.is_finite()) || !radius_m.is_finite() || radius_m < 0.0
        {
            return Err(ReferenceError::InvalidInput("self-intersection query"));
        }
        let radius2 = radius_m * radius_m;
        let (selected, selection_stats) = local_face_indices_bvh(
            &self.triangles,
            &self.bvh_nodes,
            &self.bvh_indices,
            center,
            radius2,
        )?;
        let (pairs, mut stats) = intersection_pairs_bvh(
            &self.triangles,
            &self.bvh_nodes,
            &self.bvh_indices,
            &selected,
        )?;
        stats.add(selection_stats);
        Ok(SelfIntersectionQuery {
            report: SelfIntersectionReport {
                reference_hash: self.reference_hash,
                pairs,
                tested_faces: selected.len() as u32,
            },
            stats,
        })
    }

    pub fn self_intersections(
        &self,
        expected_hash: Hash256,
    ) -> Result<SelfIntersectionReport, ReferenceError> {
        self.self_intersections_with_stats(expected_hash)
            .map(|query| query.report)
    }

    pub fn self_intersections_with_stats(
        &self,
        expected_hash: Hash256,
    ) -> Result<SelfIntersectionQuery, ReferenceError> {
        self.check_hash(expected_hash)?;
        let selected: Vec<_> = (0..self.triangles.len()).collect();
        let (pairs, stats) = intersection_pairs_bvh(
            &self.triangles,
            &self.bvh_nodes,
            &self.bvh_indices,
            &selected,
        )?;
        Ok(SelfIntersectionQuery {
            report: SelfIntersectionReport {
                reference_hash: self.reference_hash,
                pairs,
                tested_faces: selected.len() as u32,
            },
            stats,
        })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, ReferenceError> {
        self.validate()?;
        let mut out = Vec::new();
        out.extend_from_slice(b"EFRF");
        push_u16(&mut out, 1);
        push_u128(&mut out, self.source_asset);
        push_u64(&mut out, self.source_revision);
        push_u64(&mut out, self.topology_revision);
        for hash in [
            self.topology_hash,
            self.geometry_hash,
            self.attribute_hash,
            self.feature_graph_hash,
            self.selection_hash,
            self.reference_hash,
        ] {
            out.extend_from_slice(&hash);
        }
        encode_transform(&mut out, &self.source_transform);
        push_f64(&mut out, self.tolerance.position_m);
        push_f64(&mut out, self.tolerance.normal_cos);
        push_u16(&mut out, self.bvh.leaf_size);
        push_u16(&mut out, self.bvh.max_depth);
        push_u32(&mut out, self.sampling.sample_count);
        push_f64(&mut out, self.sampling.coverage_target);
        push_u32(&mut out, self.sampling.checker_version);
        push_u32(&mut out, self.triangles.len() as u32);
        for triangle in &self.triangles {
            push_u32(&mut out, triangle.face);
            for vertex in triangle.vertices {
                push_u32(&mut out, vertex);
            }
            for point in triangle.points {
                for value in point {
                    push_f64(&mut out, value);
                }
            }
            for value in triangle.normal {
                push_f64(&mut out, value);
            }
        }
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ReferenceError> {
        let mut reader = Reader::new(bytes);
        if reader.take(4)? != b"EFRF" || reader.u16()? != 1 {
            return Err(ReferenceError::MalformedEncoding);
        }
        let source_asset = reader.u128()?;
        let source_revision = reader.u64()?;
        let topology_revision = reader.u64()?;
        let topology_hash = reader.hash()?;
        let geometry_hash = reader.hash()?;
        let attribute_hash = reader.hash()?;
        let feature_graph_hash = reader.hash()?;
        let selection_hash = reader.hash()?;
        let reference_hash = reader.hash()?;
        let source_transform = decode_transform(&mut reader)?;
        let tolerance = Tolerance {
            position_m: reader.f64()?,
            normal_cos: reader.f64()?,
        }
        .validate()?;
        let bvh = BvhParameters {
            leaf_size: reader.u16()?,
            max_depth: reader.u16()?,
        }
        .validate()?;
        let sampling = SamplingStrategy {
            sample_count: reader.u32()?,
            coverage_target: reader.f64()?,
            checker_version: reader.u32()?,
        }
        .validate()?;
        let count = reader.u32()? as usize;
        if count == 0 || count > MAX_SAMPLES as usize {
            return Err(ReferenceError::MalformedEncoding);
        }
        let mut triangles = Vec::with_capacity(count);
        for _ in 0..count {
            let face = reader.u32()?;
            let vertices = [reader.u32()?, reader.u32()?, reader.u32()?];
            let mut points = [[0.0; 3]; 3];
            for point in &mut points {
                for value in point {
                    *value = reader.f64()?;
                }
            }
            let mut normal = [0.0; 3];
            for value in &mut normal {
                *value = reader.f64()?;
            }
            if !points.iter().flatten().all(|value| value.is_finite())
                || !normal.iter().all(|value| value.is_finite())
                || unit(normal).is_none()
            {
                return Err(ReferenceError::MalformedEncoding);
            }
            triangles.push(Triangle {
                face,
                vertices,
                points,
                normal,
                bounds: triangle_bounds(points),
            });
        }
        if !reader.done()
            || triangles
                .windows(2)
                .any(|pair| pair[0].face >= pair[1].face)
        {
            return Err(ReferenceError::MalformedEncoding);
        }
        let (bvh_nodes, bvh_indices) = build_bvh(&triangles, bvh);
        let result = Self {
            source_asset,
            source_revision,
            topology_revision,
            topology_hash,
            geometry_hash,
            attribute_hash,
            feature_graph_hash,
            selection_hash,
            source_transform,
            tolerance,
            bvh,
            sampling,
            reference_hash,
            triangles,
            bvh_nodes,
            bvh_indices,
        };
        result.validate()?;
        Ok(result)
    }

    fn check_hash(&self, expected: Hash256) -> Result<(), ReferenceError> {
        if expected != self.reference_hash {
            return Err(ReferenceError::ReferenceHashMismatch {
                expected,
                actual: self.reference_hash,
            });
        }
        Ok(())
    }
}

fn mesh_hashes(mesh: &Mesh) -> Result<(Hash256, Hash256, Hash256), ReferenceError> {
    let c = mesh.columns();
    let mut geometry = Vec::new();
    geometry.extend_from_slice(b"geometry.v1");
    push_column_f32(&mut geometry, &c.positions[0])?;
    push_column_f32(&mut geometry, &c.positions[1])?;
    push_column_f32(&mut geometry, &c.positions[2])?;
    push_column_u32(&mut geometry, &c.corner_vertices)?;
    push_column_u32(&mut geometry, mesh.vertices().words())?;
    push_column_u32(&mut geometry, mesh.faces().words())?;
    let mut attributes = Vec::new();
    attributes.extend_from_slice(b"attributes.v1");
    encode_optional_f32_3(&mut attributes, &c.vertex_normals)?;
    encode_optional_u32(&mut attributes, &c.vertex_rgb)?;
    for uv in &c.uv_sets {
        push_column_f32(&mut attributes, &uv[0])?;
        push_column_f32(&mut attributes, &uv[1])?;
    }
    encode_optional_f32_3(&mut attributes, &c.corner_normals)?;
    encode_optional_u32(&mut attributes, &c.face_materials)?;
    encode_optional_u32(&mut attributes, &c.face_groups)?;
    let mut topology = geometry.clone();
    topology.extend_from_slice(b"topology.v1");
    push_u64(&mut topology, mesh.stamp.revisions().1);
    Ok((sha256(&geometry), sha256(&attributes), sha256(&topology)))
}

fn encode_optional_f32_3(
    out: &mut Vec<u8>,
    value: &Option<[energon_core::Column<f32>; 3]>,
) -> Result<(), ReferenceError> {
    match value {
        Some(columns) => {
            out.push(1);
            for column in columns {
                push_column_f32(out, column)?;
            }
        }
        None => out.push(0),
    }
    Ok(())
}
fn encode_optional_u32(
    out: &mut Vec<u8>,
    value: &Option<energon_core::Column<u32>>,
) -> Result<(), ReferenceError> {
    match value {
        Some(column) => {
            out.push(1);
            push_column_u32(out, column)?;
        }
        None => out.push(0),
    }
    Ok(())
}
fn push_column_f32(
    out: &mut Vec<u8>,
    column: &energon_core::Column<f32>,
) -> Result<(), ReferenceError> {
    push_u64(out, column.len() as u64);
    for value in column.values() {
        push_f32(out, value?);
    }
    Ok(())
}
fn push_column_u32(
    out: &mut Vec<u8>,
    column: &energon_core::Column<u32>,
) -> Result<(), ReferenceError> {
    push_u64(out, column.len() as u64);
    for value in column.values() {
        push_u32(out, value?);
    }
    Ok(())
}

fn read_mesh_triangles(mesh: &Mesh) -> Result<Vec<Triangle>, ReferenceError> {
    let mut triangles = Vec::new();
    for face in mesh.faces().iter()? {
        let vertices = mesh.triangle(face)?;
        let points = [
            point(mesh.position(vertices[0])?),
            point(mesh.position(vertices[1])?),
            point(mesh.position(vertices[2])?),
        ];
        let Some(normal) = unit(cross(sub(points[1], points[0]), sub(points[2], points[0]))) else {
            continue;
        };
        triangles.push(Triangle {
            face,
            vertices,
            points,
            normal,
            bounds: triangle_bounds(points),
        });
    }
    triangles.sort_by_key(|triangle| triangle.face);
    Ok(triangles)
}
fn mesh_triangle(mesh: &Mesh, face: u32) -> Result<Triangle, ReferenceError> {
    let vertices = mesh.triangle(face)?;
    let points = [
        point(mesh.position(vertices[0])?),
        point(mesh.position(vertices[1])?),
        point(mesh.position(vertices[2])?),
    ];
    let normal = unit(cross(sub(points[1], points[0]), sub(points[2], points[0])))
        .ok_or(ReferenceError::InvalidInput("degenerate feature triangle"))?;
    Ok(Triangle {
        face,
        vertices,
        points,
        normal,
        bounds: triangle_bounds(points),
    })
}

#[allow(clippy::too_many_arguments)]
fn reference_hash(
    source_asset: u128,
    source_revision: u64,
    topology_revision: u64,
    topology_hash: Hash256,
    geometry_hash: Hash256,
    attribute_hash: Hash256,
    feature_graph_hash: Hash256,
    selection_hash: Hash256,
    transform: &energon_core::SourceTransform,
    tolerance: Tolerance,
    bvh: BvhParameters,
    sampling: SamplingStrategy,
) -> Hash256 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(HASH_DOMAIN);
    push_u128(&mut bytes, source_asset);
    push_u64(&mut bytes, source_revision);
    push_u64(&mut bytes, topology_revision);
    for hash in [
        topology_hash,
        geometry_hash,
        attribute_hash,
        feature_graph_hash,
        selection_hash,
    ] {
        bytes.extend_from_slice(&hash);
    }
    encode_transform(&mut bytes, transform);
    push_f64(&mut bytes, tolerance.position_m);
    push_f64(&mut bytes, tolerance.normal_cos);
    push_u16(&mut bytes, bvh.leaf_size);
    push_u16(&mut bytes, bvh.max_depth);
    push_u32(&mut bytes, sampling.sample_count);
    push_f64(&mut bytes, sampling.coverage_target);
    push_u32(&mut bytes, sampling.checker_version);
    sha256(&bytes)
}
fn encode_transform(out: &mut Vec<u8>, transform: &energon_core::SourceTransform) {
    for matrix in [
        transform.source_to_canonical(),
        transform.canonical_to_source(),
    ] {
        for col in matrix.cols {
            for value in col {
                push_f64(out, value);
            }
        }
    }
    for value in transform.origin_shift() {
        push_f64(out, value);
    }
    push_u8(out, transform.unit() as u8);
    push_u8(out, transform.source_up() as u8);
}
fn decode_transform(
    reader: &mut Reader<'_>,
) -> Result<energon_core::SourceTransform, ReferenceError> {
    let mut forward = [[0.0; 4]; 4];
    let mut inverse = [[0.0; 4]; 4];
    for col in &mut forward {
        for value in col {
            *value = reader.f64()?;
        }
    }
    for col in &mut inverse {
        for value in col {
            *value = reader.f64()?;
        }
    }
    let origin = [reader.f64()?, reader.f64()?, reader.f64()?];
    let unit = match reader.u8()? {
        0 => energon_core::LengthUnit::Meter,
        1 => energon_core::LengthUnit::Centimeter,
        2 => energon_core::LengthUnit::Millimeter,
        3 => energon_core::LengthUnit::Micrometer,
        4 => energon_core::LengthUnit::Kilometer,
        5 => energon_core::LengthUnit::Inch,
        6 => energon_core::LengthUnit::Foot,
        _ => return Err(ReferenceError::MalformedEncoding),
    };
    let source_up = match reader.u8()? {
        0 => energon_core::SignedAxis::PosX,
        1 => energon_core::SignedAxis::NegX,
        2 => energon_core::SignedAxis::PosY,
        3 => energon_core::SignedAxis::NegY,
        4 => energon_core::SignedAxis::PosZ,
        5 => energon_core::SignedAxis::NegZ,
        _ => return Err(ReferenceError::MalformedEncoding),
    };
    energon_core::SourceTransform::from_matrix_pair(
        energon_core::Mat4::from_cols(forward),
        energon_core::Mat4::from_cols(inverse),
        unit,
        source_up,
    )
    .map_err(|_| ReferenceError::MalformedEncoding)?
    .with_origin_shift(origin)
    .map_err(|_| ReferenceError::MalformedEncoding)
}

fn build_bvh(triangles: &[Triangle], parameters: BvhParameters) -> (Vec<BvhNode>, Vec<u32>) {
    fn visit(
        triangles: &[Triangle],
        indices: &mut [usize],
        depth: u16,
        params: BvhParameters,
        nodes: &mut Vec<BvhNode>,
        order: &mut Vec<u32>,
    ) -> usize {
        let bounds = indices
            .iter()
            .fold(None, |current, &index| {
                Some(match current {
                    None => triangles[index].bounds,
                    Some(value) => union_bounds(value, triangles[index].bounds),
                })
            })
            .unwrap_or(Bounds {
                lo: [0.0; 3],
                hi: [0.0; 3],
            });
        let min_face = indices.iter().fold(u32::MAX, |current, &index| {
            current.min(triangles[index].face)
        });
        let position = nodes.len();
        nodes.push(BvhNode {
            bounds,
            min_face,
            start: 0,
            end: 0,
            left: u32::MAX,
            right: u32::MAX,
        });
        if indices.len() <= params.leaf_size as usize || depth >= params.max_depth {
            let start = order.len();
            order.extend(indices.iter().map(|index| *index as u32));
            nodes[position].start = start as u32;
            nodes[position].end = order.len() as u32;
            return position;
        }
        let extent = [
            bounds.hi[0] - bounds.lo[0],
            bounds.hi[1] - bounds.lo[1],
            bounds.hi[2] - bounds.lo[2],
        ];
        let axis = (0..3)
            .max_by(|&a, &b| extent[a].total_cmp(&extent[b]))
            .unwrap_or(0);
        indices.sort_by(|&a, &b| {
            centroid(triangles[a].points)[axis]
                .total_cmp(&centroid(triangles[b].points)[axis])
                .then(triangles[a].face.cmp(&triangles[b].face))
        });
        let middle = indices.len() / 2;
        let left = visit(
            triangles,
            &mut indices[..middle],
            depth + 1,
            params,
            nodes,
            order,
        );
        let right = visit(
            triangles,
            &mut indices[middle..],
            depth + 1,
            params,
            nodes,
            order,
        );
        nodes[position].left = left as u32;
        nodes[position].right = right as u32;
        position
    }
    let mut nodes = Vec::new();
    let mut order = Vec::with_capacity(triangles.len());
    let mut indices: Vec<_> = (0..triangles.len()).collect();
    visit(
        triangles,
        &mut indices,
        0,
        parameters,
        &mut nodes,
        &mut order,
    );
    (nodes, order)
}

fn make_bvh_surface(triangles: Vec<Triangle>, parameters: BvhParameters) -> BvhSurface {
    let (nodes, indices) = build_bvh(&triangles, parameters);
    BvhSurface {
        triangles,
        nodes,
        indices,
    }
}

const BVH_SAFETY_ULPS: f64 = 128.0 * f64::EPSILON;
const BVH_ZERO_LINEAR_TOLERANCE_ULPS: f64 = 128.0 * f64::EPSILON;

fn lower_bound_is_prunable(lower: f64, best_sq: f64) -> bool {
    best_sq.is_finite()
        && best_sq > 0.0
        && lower > best_sq
        && lower > best_sq * (1.0 + BVH_SAFETY_ULPS)
}

fn zero_distance_lower_tolerance_squared(point: [f64; 3]) -> f64 {
    let scale = point.into_iter().map(f64::abs).fold(1.0_f64, f64::max);
    let tolerance = scale * BVH_ZERO_LINEAR_TOLERANCE_ULPS;
    tolerance * tolerance
}

fn nearest_surface(
    triangles: &[Triangle],
    nodes: &[BvhNode],
    indices: &[u32],
    point: [f64; 3],
) -> Result<(ProjectionCandidate, BvhQueryStats), ReferenceError> {
    let root = nodes.first().ok_or(ReferenceError::NoHit)?;
    let mut pending = vec![(point_aabb_lower_squared(root.bounds, point), 0_u32)];
    let mut stats = BvhQueryStats::default();
    let mut best: Option<ProjectionCandidate> = None;
    while !pending.is_empty() {
        let next = pending
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(index, _)| index)
            .ok_or(ReferenceError::MalformedEncoding)?;
        let (lower, node_index) = pending.swap_remove(next);
        let node = nodes
            .get(node_index as usize)
            .ok_or(ReferenceError::MalformedEncoding)?;
        if best.is_some_and(|candidate| {
            let best_sq = candidate.0 * candidate.0;
            if best_sq == 0.0 {
                node.min_face > candidate.1 || lower > zero_distance_lower_tolerance_squared(point)
            } else {
                lower_bound_is_prunable(lower, best_sq)
            }
        }) {
            stats.nodes_pruned += 1;
            continue;
        }
        stats.nodes_visited += 1;
        if node.left == u32::MAX && node.right == u32::MAX {
            stats.leaves_visited += 1;
            let range = node.start as usize..node.end as usize;
            let leaf_indices = indices
                .get(range)
                .ok_or(ReferenceError::MalformedEncoding)?;
            for &triangle_index in leaf_indices {
                let triangle = triangles
                    .get(triangle_index as usize)
                    .ok_or(ReferenceError::MalformedEncoding)?;
                stats.triangles_tested += 1;
                let (q, bary) = closest_point(triangle.points, point);
                let distance = length(sub(point, q));
                let replace = best.as_ref().is_none_or(|old| {
                    distance.total_cmp(&old.0).is_lt()
                        || (distance.total_cmp(&old.0).is_eq() && triangle.face < old.1)
                });
                if replace {
                    best = Some(ProjectionCandidate(
                        distance,
                        triangle.face,
                        q,
                        bary,
                        triangle.normal,
                    ));
                }
            }
            continue;
        }
        if node.left == u32::MAX || node.right == u32::MAX {
            return Err(ReferenceError::MalformedEncoding);
        }
        for child_index in [node.left, node.right] {
            let child = nodes
                .get(child_index as usize)
                .ok_or(ReferenceError::MalformedEncoding)?;
            pending.push((point_aabb_lower_squared(child.bounds, point), child_index));
        }
    }
    best.map(|candidate| (candidate, stats))
        .ok_or(ReferenceError::NoHit)
}

fn point_aabb_lower_squared(bounds: Bounds, point: [f64; 3]) -> f64 {
    (0..3)
        .map(|axis| {
            let delta = if point[axis] < bounds.lo[axis] {
                bounds.lo[axis] - point[axis]
            } else if point[axis] > bounds.hi[axis] {
                point[axis] - bounds.hi[axis]
            } else {
                0.0
            };
            delta * delta
        })
        .sum()
}

fn aabb_candidates(
    source: Triangle,
    triangles: &[Triangle],
    nodes: &[BvhNode],
    indices: &[u32],
    stats: &mut BvhQueryStats,
) -> Result<Vec<usize>, ReferenceError> {
    let mut pending = vec![0_u32];
    let mut candidates = Vec::new();
    while let Some(node_index) = pending.pop() {
        let node = nodes
            .get(node_index as usize)
            .ok_or(ReferenceError::MalformedEncoding)?;
        stats.nodes_visited += 1;
        if !aabb_overlap(source.bounds, node.bounds) {
            stats.nodes_pruned += 1;
            continue;
        }
        if node.left == u32::MAX && node.right == u32::MAX {
            stats.leaves_visited += 1;
            let range = node.start as usize..node.end as usize;
            for &triangle_index in indices
                .get(range)
                .ok_or(ReferenceError::MalformedEncoding)?
            {
                let index = triangle_index as usize;
                if index < triangles.len() && aabb_overlap(source.bounds, triangles[index].bounds) {
                    candidates.push(index);
                }
            }
            continue;
        }
        if node.left == u32::MAX || node.right == u32::MAX {
            return Err(ReferenceError::MalformedEncoding);
        }
        pending.push(node.right);
        pending.push(node.left);
    }
    Ok(candidates)
}

fn local_face_indices_bvh(
    triangles: &[Triangle],
    nodes: &[BvhNode],
    indices: &[u32],
    center: [f64; 3],
    radius2: f64,
) -> Result<(Vec<usize>, BvhQueryStats), ReferenceError> {
    nodes.first().ok_or(ReferenceError::NoHit)?;
    let mut pending = vec![0_u32];
    let mut selected = Vec::new();
    let mut stats = BvhQueryStats::default();
    while let Some(node_index) = pending.pop() {
        let node = nodes
            .get(node_index as usize)
            .ok_or(ReferenceError::MalformedEncoding)?;
        stats.nodes_visited += 1;
        if bounds_distance_squared(node.bounds, center) > radius2 {
            stats.nodes_pruned += 1;
            continue;
        }
        if node.left == u32::MAX && node.right == u32::MAX {
            stats.leaves_visited += 1;
            let range = node.start as usize..node.end as usize;
            for &triangle_index in indices
                .get(range)
                .ok_or(ReferenceError::MalformedEncoding)?
            {
                let index = triangle_index as usize;
                let triangle = triangles
                    .get(index)
                    .ok_or(ReferenceError::MalformedEncoding)?;
                if bounds_distance_squared(triangle.bounds, center) <= radius2 {
                    selected.push(index);
                }
            }
            continue;
        }
        if node.left == u32::MAX || node.right == u32::MAX {
            return Err(ReferenceError::MalformedEncoding);
        }
        pending.push(node.right);
        pending.push(node.left);
    }
    selected.sort_unstable();
    selected.dedup();
    Ok((selected, stats))
}

fn intersection_pairs_bvh(
    triangles: &[Triangle],
    nodes: &[BvhNode],
    indices: &[u32],
    sources: &[usize],
) -> Result<(Vec<[u32; 2]>, BvhQueryStats), ReferenceError> {
    let mut pairs = Vec::new();
    let mut stats = BvhQueryStats::default();
    for &source_index in sources {
        let source = *triangles
            .get(source_index)
            .ok_or(ReferenceError::MalformedEncoding)?;
        for candidate_index in aabb_candidates(source, triangles, nodes, indices, &mut stats)? {
            if candidate_index <= source_index {
                continue;
            }
            let candidate = triangles
                .get(candidate_index)
                .ok_or(ReferenceError::MalformedEncoding)?;
            let shared_points: Vec<_> = source
                .vertices
                .iter()
                .enumerate()
                .filter_map(|(index, vertex)| {
                    candidate
                        .vertices
                        .contains(vertex)
                        .then_some(source.points[index])
                })
                .collect();
            if !shared_points.is_empty()
                && !coplanar_substantive_overlap(source.points, candidate.points, &shared_points)
            {
                continue;
            }
            stats.triangles_tested += 1;
            if triangles_intersect(source.points, candidate.points) {
                pairs.push([
                    source.face.min(candidate.face),
                    source.face.max(candidate.face),
                ]);
            }
        }
    }
    pairs.sort_unstable();
    pairs.dedup();
    Ok((pairs, stats))
}

fn closest_point([a, b, c]: [[f64; 3]; 3], p: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (add(a, scale(ab, v)), [1.0 - v, v, 0.0]);
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (add(a, scale(ac, w)), [1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (add(b, scale(sub(c, b), w)), [0.0, 1.0 - w, w]);
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    (add(a, add(scale(ab, v), scale(ac, w))), [1.0 - v - w, v, w])
}
fn statistics(
    hash: Hash256,
    mut distances: Vec<f64>,
    samples: u32,
    total: usize,
) -> DeviationStatistics {
    distances.sort_by(f64::total_cmp);
    let sum = distances.iter().sum::<f64>();
    let mean_m = sum / distances.len() as f64;
    let rms_m = (distances.iter().map(|d| d * d).sum::<f64>() / distances.len() as f64).sqrt();
    let p95_m = distances[((distances.len() - 1) * 95) / 100];
    DeviationStatistics {
        reference_hash: hash,
        coverage: samples as f64 / total.max(1) as f64,
        samples,
        minimum_m: distances[0],
        maximum_m: distances[distances.len() - 1],
        mean_m,
        rms_m,
        p95_m,
    }
}
fn select_samples(triangles: &[Triangle], limit: u32) -> Vec<Triangle> {
    if triangles.len() <= limit as usize {
        return triangles.to_vec();
    }
    let step = triangles.len() as f64 / limit as f64;
    (0..limit)
        .map(|index| triangles[(index as f64 * step).floor() as usize])
        .collect()
}

fn coplanar_substantive_overlap(
    a: [[f64; 3]; 3],
    b: [[f64; 3]; 3],
    shared_points: &[[f64; 3]],
) -> bool {
    let normal = cross(sub(a[1], a[0]), sub(a[2], a[0]));
    let normal_length = length(normal);
    if !normal_length.is_finite() || normal_length <= 1e-15 {
        return false;
    }
    let coordinate_scale = a
        .into_iter()
        .chain(b)
        .flatten()
        .map(f64::abs)
        .fold(1.0_f64, f64::max);
    let plane_tolerance = 1e-10 * normal_length * coordinate_scale;
    if b.iter()
        .any(|point| dot(normal, sub(*point, a[0])).abs() > plane_tolerance)
    {
        return false;
    }
    if shared_points.len() >= 3 {
        return true;
    }

    let drop_axis = dominant_axis(normal);
    let a2 = a.map(|point| project_2d(point, drop_axis));
    let b2 = b.map(|point| project_2d(point, drop_axis));
    let shared2: Vec<_> = shared_points
        .iter()
        .map(|point| project_2d(*point, drop_axis))
        .collect();
    if shared2.len() == 2 {
        let shared_pair = [shared2[0], shared2[1]];
        let side_a = orient_2d(shared2[0], shared2[1], third_point_2d(a2, shared_pair));
        let side_b = orient_2d(shared2[0], shared2[1], third_point_2d(b2, shared_pair));
        if side_a != 0.0 && side_b != 0.0 && side_a * side_b > 0.0 {
            return true;
        }
    }
    if a2.iter().any(|point| point_in_triangle_strict(*point, b2))
        || b2.iter().any(|point| point_in_triangle_strict(*point, a2))
    {
        return true;
    }
    (0..3).any(|i| {
        (0..3).any(|j| segments_cross_interior(a2[i], a2[(i + 1) % 3], b2[j], b2[(j + 1) % 3]))
    })
}

fn dominant_axis(vector: [f64; 3]) -> usize {
    let absolute = vector.map(f64::abs);
    if absolute[0] >= absolute[1] && absolute[0] >= absolute[2] {
        0
    } else if absolute[1] >= absolute[2] {
        1
    } else {
        2
    }
}

fn project_2d(point: [f64; 3], drop_axis: usize) -> [f64; 2] {
    match drop_axis {
        0 => [point[1], point[2]],
        1 => [point[0], point[2]],
        _ => [point[0], point[1]],
    }
}

fn third_point_2d(triangle: [[f64; 2]; 3], shared: [[f64; 2]; 2]) -> [f64; 2] {
    for point in triangle {
        if !same_point_2d(point, shared[0]) && !same_point_2d(point, shared[1]) {
            return point;
        }
    }
    triangle[0]
}

fn same_point_2d(a: [f64; 2], b: [f64; 2]) -> bool {
    a[0].to_bits() == b[0].to_bits() && a[1].to_bits() == b[1].to_bits()
}

fn orient_2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn point_in_triangle_strict(point: [f64; 2], triangle: [[f64; 2]; 3]) -> bool {
    let first = orient_2d(triangle[0], triangle[1], point);
    let second = orient_2d(triangle[1], triangle[2], point);
    let third = orient_2d(triangle[2], triangle[0], point);
    (first > 0.0 && second > 0.0 && third > 0.0) || (first < 0.0 && second < 0.0 && third < 0.0)
}

fn segments_cross_interior(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> bool {
    let first = orient_2d(a0, a1, b0);
    let second = orient_2d(a0, a1, b1);
    let third = orient_2d(b0, b1, a0);
    let fourth = orient_2d(b0, b1, a1);
    ((first > 0.0 && second < 0.0) || (first < 0.0 && second > 0.0))
        && ((third > 0.0 && fourth < 0.0) || (third < 0.0 && fourth > 0.0))
}

fn triangles_intersect(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> bool {
    let edges_a = [sub(a[1], a[0]), sub(a[2], a[1]), sub(a[0], a[2])];
    let edges_b = [sub(b[1], b[0]), sub(b[2], b[1]), sub(b[0], b[2])];
    let normal_a = cross(edges_a[0], sub(a[2], a[0]));
    let normal_b = cross(edges_b[0], sub(b[2], b[0]));
    let mut axes = Vec::with_capacity(17);
    axes.push(normal_a);
    axes.push(normal_b);
    for edge in edges_a {
        axes.push(cross(edge, normal_a));
    }
    for edge in edges_b {
        axes.push(cross(edge, normal_b));
    }
    for edge_a in edges_a {
        for edge_b in edges_b {
            axes.push(cross(edge_a, edge_b));
        }
    }
    for axis in axes {
        let axis_length = length(axis);
        if !axis_length.is_finite() || axis_length <= 1e-15 {
            continue;
        }
        let (a_min, a_max) = projected_interval(a, axis);
        let (b_min, b_max) = projected_interval(b, axis);
        let tolerance = 1e-12 * axis_length.max(1.0);
        if a_max < b_min - tolerance || b_max < a_min - tolerance {
            return false;
        }
    }
    true
}
fn projected_interval(triangle: [[f64; 3]; 3], axis: [f64; 3]) -> (f64, f64) {
    let mut values = triangle.map(|point| dot(point, axis));
    values.sort_by(f64::total_cmp);
    (values[0], values[2])
}
fn point(value: [f32; 3]) -> [f64; 3] {
    value.map(f64::from)
}
fn centroid(points: [[f64; 3]; 3]) -> [f64; 3] {
    scale(add(add(points[0], points[1]), points[2]), 1.0 / 3.0)
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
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
fn length(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let length = length(a);
    (length.is_finite() && length > 1e-15).then(|| scale(a, 1.0 / length))
}
fn triangle_bounds(points: [[f64; 3]; 3]) -> Bounds {
    let mut lo = points[0];
    let mut hi = points[0];
    for point in points.iter().skip(1) {
        for axis in 0..3 {
            lo[axis] = lo[axis].min(point[axis]);
            hi[axis] = hi[axis].max(point[axis]);
        }
    }
    Bounds { lo, hi }
}
fn union_bounds(a: Bounds, b: Bounds) -> Bounds {
    Bounds {
        lo: [
            a.lo[0].min(b.lo[0]),
            a.lo[1].min(b.lo[1]),
            a.lo[2].min(b.lo[2]),
        ],
        hi: [
            a.hi[0].max(b.hi[0]),
            a.hi[1].max(b.hi[1]),
            a.hi[2].max(b.hi[2]),
        ],
    }
}
fn aabb_overlap(a: Bounds, b: Bounds) -> bool {
    (0..3).all(|axis| a.lo[axis] <= b.hi[axis] && b.lo[axis] <= a.hi[axis])
}
fn bounds_distance_squared(bounds: Bounds, point: [f64; 3]) -> f64 {
    (0..3)
        .map(|axis| {
            if point[axis] < bounds.lo[axis] {
                (bounds.lo[axis] - point[axis]).powi(2)
            } else if point[axis] > bounds.hi[axis] {
                (point[axis] - bounds.hi[axis]).powi(2)
            } else {
                0.0
            }
        })
        .sum()
}

fn push_u8(out: &mut Vec<u8>, value: u8) {
    out.push(value);
}
fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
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
fn push_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}
fn push_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn take(&mut self, len: usize) -> Result<&'a [u8], ReferenceError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(ReferenceError::MalformedEncoding)?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or(ReferenceError::MalformedEncoding)?;
        self.offset = end;
        Ok(value)
    }
    fn done(&self) -> bool {
        self.offset == self.bytes.len()
    }
    fn u8(&mut self) -> Result<u8, ReferenceError> {
        Ok(*self
            .take(1)?
            .first()
            .ok_or(ReferenceError::MalformedEncoding)?)
    }
    fn u16(&mut self) -> Result<u16, ReferenceError> {
        Ok(u16::from_le_bytes(
            self.take(2)?
                .try_into()
                .map_err(|_| ReferenceError::MalformedEncoding)?,
        ))
    }
    fn u32(&mut self) -> Result<u32, ReferenceError> {
        Ok(u32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| ReferenceError::MalformedEncoding)?,
        ))
    }
    fn u64(&mut self) -> Result<u64, ReferenceError> {
        Ok(u64::from_le_bytes(
            self.take(8)?
                .try_into()
                .map_err(|_| ReferenceError::MalformedEncoding)?,
        ))
    }
    fn u128(&mut self) -> Result<u128, ReferenceError> {
        Ok(u128::from_le_bytes(
            self.take(16)?
                .try_into()
                .map_err(|_| ReferenceError::MalformedEncoding)?,
        ))
    }
    fn f64(&mut self) -> Result<f64, ReferenceError> {
        let value = f64::from_bits(self.u64()?);
        if value.is_finite() {
            Ok(value)
        } else {
            Err(ReferenceError::MalformedEncoding)
        }
    }
    fn hash(&mut self) -> Result<Hash256, ReferenceError> {
        self.take(32)?
            .try_into()
            .map_err(|_| ReferenceError::MalformedEncoding)
    }
}

pub(crate) fn sha256(bytes: &[u8]) -> Hash256 {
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
    let mut data = bytes.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let mut state = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let (blocks, remainder) = data.as_chunks::<64>();
    debug_assert!(remainder.is_empty());
    for block in blocks {
        let mut w = [0u32; 64];
        for (i, bytes) in block.as_chunks::<4>().0.iter().take(16).enumerate() {
            w[i] = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            [h, g, f, e, d, c, b, a] = [
                g,
                f,
                e,
                d.wrapping_add(temp1),
                c,
                b,
                a,
                temp1.wrapping_add(temp2),
            ];
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (i, value) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshColumns;
    use energon_core::Column;
    fn mesh() -> Mesh {
        Mesh::new(MeshColumns {
            positions: [
                Column::from_slice(&[0.0, 1.0, 0.0]),
                Column::from_slice(&[0.0, 0.0, 1.0]),
                Column::from_slice(&[0.0, 0.0, 0.0]),
            ],
            corner_vertices: Column::from_slice(&[0, 1, 2]),
            ..MeshColumns::default()
        })
        .expect("mesh")
    }
    #[test]
    fn projection_normal_and_round_trip_are_deterministic() {
        let mesh = mesh();
        let reference = FrozenReference::from_mesh(&mesh, FrozenReferenceOptions::default())
            .expect("reference");
        let hit = reference
            .project([0.2, 0.2, 1.0], reference.reference_hash)
            .expect("hit");
        assert_eq!(hit.face, 0);
        assert!((hit.distance_m - 1.0).abs() < 1e-12);
        assert_eq!(
            FrozenReference::from_bytes(&reference.to_bytes().expect("bytes"))
                .expect("decode")
                .reference_hash,
            reference.reference_hash
        );
    }
    #[test]
    fn mismatch_fails_closed() {
        let reference = FrozenReference::from_mesh(&mesh(), FrozenReferenceOptions::default())
            .expect("reference");
        assert!(matches!(
            reference.project([0.0; 3], [1; 32]),
            Err(ReferenceError::ReferenceHashMismatch { .. })
        ));
    }
    #[test]
    fn deviation_normal_and_local_intersection_queries_are_stable() {
        let mesh = mesh();
        let reference = FrozenReference::from_mesh(&mesh, FrozenReferenceOptions::default())
            .expect("reference");
        let deviation_query = reference
            .surface_deviation_with_stats(&mesh, reference.hash())
            .expect("deviation");
        let deviation = &deviation_query.statistics;
        assert_eq!(deviation.samples, 1);
        assert!(deviation.maximum_m < 1e-12);
        assert!(deviation_query.stats.nodes_visited > 0);
        assert!(deviation_query.stats.triangles_tested > 0);
        let symmetric_query = reference
            .symmetric_surface_deviation_with_stats(&mesh, reference.hash())
            .expect("symmetric deviation");
        let symmetric = &symmetric_query.statistics;
        assert_eq!(symmetric.samples, 2);
        assert!(symmetric_query.stats.nodes_visited > 0);
        assert!(symmetric_query.stats.triangles_tested > 0);
        println!(
            "deviation_stats nodes={} leaves={} triangles={} pruned={} symmetric_nodes={} symmetric_triangles={}",
            deviation_query.stats.nodes_visited,
            deviation_query.stats.leaves_visited,
            deviation_query.stats.triangles_tested,
            deviation_query.stats.nodes_pruned,
            symmetric_query.stats.nodes_visited,
            symmetric_query.stats.triangles_tested,
        );
        let normal = reference
            .normal_consistency([0.2, 0.2, 0.0], [0.0, 0.0, 1.0], reference.hash())
            .expect("normal");
        assert_eq!(normal.error, 0.0);
        let feature = reference
            .feature_deviation(&mesh, &[0], reference.hash())
            .expect("feature");
        assert!(feature.maximum_m < 1e-12);

        let crossing = Mesh::new(MeshColumns {
            positions: [
                Column::from_slice(&[0.0, 1.0, 0.0, 0.25, 0.25, 0.25]),
                Column::from_slice(&[0.0, 0.0, 1.0, -0.5, 0.5, 0.5]),
                Column::from_slice(&[0.0, 0.0, 0.0, -1.0, 1.0, -1.0]),
            ],
            corner_vertices: Column::from_slice(&[0, 1, 2, 3, 4, 5]),
            ..MeshColumns::default()
        })
        .expect("crossing mesh");
        let crossing_options = FrozenReferenceOptions {
            bvh: BvhParameters {
                leaf_size: 1,
                max_depth: 16,
            },
            ..FrozenReferenceOptions::default()
        };
        let crossing_reference =
            FrozenReference::from_mesh(&crossing, crossing_options).expect("crossing reference");
        let intersections = crossing_reference
            .self_intersections(crossing_reference.hash())
            .expect("intersections");
        assert_eq!(intersections.pairs, vec![[0, 1]]);
        let intersection_query = crossing_reference
            .self_intersections_with_stats(crossing_reference.hash())
            .expect("intersection stats");
        assert_eq!(intersection_query.report.pairs, vec![[0, 1]]);
        assert!(intersection_query.stats.nodes_visited > 0);
        assert!(intersection_query.stats.triangles_tested > 0);
        println!(
            "intersection_stats nodes={} leaves={} triangles={} pruned={}",
            intersection_query.stats.nodes_visited,
            intersection_query.stats.leaves_visited,
            intersection_query.stats.triangles_tested,
            intersection_query.stats.nodes_pruned,
        );
        let local = crossing_reference
            .local_self_intersections(crossing_reference.hash(), [0.25, 0.0, 0.0], 1.0)
            .expect("local intersections");
        assert_eq!(local.pairs, vec![[0, 1]]);
        let narrow_local = crossing_reference
            .local_self_intersections_with_stats(
                crossing_reference.hash(),
                [0.25, -0.25, 0.0],
                0.01,
            )
            .expect("narrow local intersections");
        assert_eq!(narrow_local.report.tested_faces, 1);
        assert!(narrow_local.stats.nodes_pruned > 0);
    }

    #[test]
    fn repeated_multithreaded_hashes_are_identical() {
        let mesh = mesh();
        let reference = FrozenReference::from_mesh(&mesh, FrozenReferenceOptions::default())
            .expect("reference");
        let expected = reference.hash();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let copy = reference.clone();
                std::thread::spawn(move || {
                    (0..32).map(|_| copy.hash()).all(|hash| hash == expected)
                })
            })
            .collect();
        assert!(
            handles
                .into_iter()
                .all(|handle| handle.join().unwrap_or(false))
        );
    }

    fn synthetic_triangle(face: u32, x: f64, vertices: [u32; 3]) -> Triangle {
        let points = [[x, 0.0, 0.0], [x + 0.5, 0.0, 0.0], [x, 0.5, 0.0]];
        Triangle {
            face,
            vertices,
            points,
            normal: [0.0, 0.0, 1.0],
            bounds: triangle_bounds(points),
        }
    }

    fn planar_triangle(face: u32, xy: [[f64; 2]; 3], vertices: [u32; 3]) -> Triangle {
        let points = xy.map(|[x, y]| [x, y, 0.0]);
        Triangle {
            face,
            vertices,
            points,
            normal: [0.0, 0.0, 1.0],
            bounds: triangle_bounds(points),
        }
    }

    fn brute_force_nearest(triangles: &[Triangle], point: [f64; 3]) -> ProjectionCandidate {
        let mut best = None;
        for triangle in triangles {
            let (projected, barycentric) = closest_point(triangle.points, point);
            let distance = length(sub(point, projected));
            let replace = best.as_ref().is_none_or(|old: &ProjectionCandidate| {
                distance.total_cmp(&old.0).is_lt()
                    || (distance.total_cmp(&old.0).is_eq() && triangle.face < old.1)
            });
            if replace {
                best = Some(ProjectionCandidate(
                    distance,
                    triangle.face,
                    projected,
                    barycentric,
                    triangle.normal,
                ));
            }
        }
        best.expect("synthetic oracle has triangles")
    }

    fn assert_candidate_bits(actual: ProjectionCandidate, expected: ProjectionCandidate) {
        assert_eq!(actual.0.to_bits(), expected.0.to_bits());
        assert_eq!(actual.1, expected.1);
        for (actual, expected) in actual.2.into_iter().zip(expected.2) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
        for (actual, expected) in actual.3.into_iter().zip(expected.3) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
        for (actual, expected) in actual.4.into_iter().zip(expected.4) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }

    #[test]
    fn bvh_nearest_is_bitwise_equal_to_oracle_for_ties_and_degenerate_input() {
        let mut triangles = vec![
            synthetic_triangle(10, 0.0, [0, 1, 2]),
            synthetic_triangle(2, 0.0, [3, 4, 5]),
            synthetic_triangle(20, 100.0, [6, 7, 8]),
        ];
        triangles[2].points = [[100.0, 0.0, 0.0]; 3];
        triangles[2].bounds = triangle_bounds(triangles[2].points);
        triangles.sort_by_key(|triangle| triangle.face);
        let (nodes, indices) = build_bvh(
            &triangles,
            BvhParameters {
                leaf_size: 1,
                max_depth: 16,
            },
        );
        let point = [0.2, 0.2, 1.0];
        let (actual, stats) =
            nearest_surface(&triangles, &nodes, &indices, point).expect("BVH query");
        let expected = brute_force_nearest(&triangles, point);
        assert_candidate_bits(actual, expected);
        assert_eq!(actual.1, 2, "canonical face ID wins the equal-distance tie");
        assert!(stats.triangles_tested <= triangles.len() as u64);
    }

    #[test]
    fn large_bvh_query_reports_real_pruning_and_matches_oracle() {
        let triangles: Vec<_> = (0..10_000)
            .map(|index| {
                synthetic_triangle(
                    index,
                    f64::from(index) * 10.0,
                    [index * 3, index * 3 + 1, index * 3 + 2],
                )
            })
            .collect();
        let (nodes, indices) = build_bvh(&triangles, BvhParameters::default());
        let point = [0.2, 0.2, 1.0];
        let (actual, stats) =
            nearest_surface(&triangles, &nodes, &indices, point).expect("large BVH query");
        assert_candidate_bits(actual, brute_force_nearest(&triangles, point));
        assert!(stats.nodes_pruned > 0);
        assert!(stats.triangles_tested < (triangles.len() / 100) as u64);
        assert!(stats.nodes_visited < nodes.len() as u64);
        println!(
            "large_nearest faces={} nodes={} leaves={} triangles={} pruned={}",
            triangles.len(),
            stats.nodes_visited,
            stats.leaves_visited,
            stats.triangles_tested,
            stats.nodes_pruned,
        );
        let zero_point = [0.2, 0.2, 0.0];
        let (zero_actual, zero_stats) =
            nearest_surface(&triangles, &nodes, &indices, zero_point).expect("zero BVH query");
        assert_candidate_bits(zero_actual, brute_force_nearest(&triangles, zero_point));
        assert_eq!(zero_actual.0.to_bits(), 0.0_f64.to_bits());
        assert!(zero_stats.nodes_pruned > 0);
        assert!(zero_stats.triangles_tested < (triangles.len() / 100) as u64);
        println!(
            "large_zero_nearest faces={} nodes={} leaves={} triangles={} pruned={}",
            triangles.len(),
            zero_stats.nodes_visited,
            zero_stats.leaves_visited,
            zero_stats.triangles_tested,
            zero_stats.nodes_pruned,
        );
    }

    #[test]
    fn bvh_intersection_broad_phase_handles_coplanar_boundaries_without_full_pair_scan() {
        let coplanar_a = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let coplanar_b = [[0.25, 0.25, 0.0], [1.25, 0.25, 0.0], [0.25, 1.25, 0.0]];
        let coplanar_disjoint = [[2.0, 2.0, 0.0], [3.0, 2.0, 0.0], [2.0, 3.0, 0.0]];
        assert!(triangles_intersect(coplanar_a, coplanar_b));
        assert!(!triangles_intersect(coplanar_a, coplanar_disjoint));

        let triangles: Vec<_> = (0..10_000)
            .map(|index| {
                synthetic_triangle(
                    index,
                    f64::from(index) * 10.0,
                    [index * 3, index * 3 + 1, index * 3 + 2],
                )
            })
            .collect();
        let (nodes, indices) = build_bvh(&triangles, BvhParameters::default());
        let sources: Vec<_> = (0..triangles.len()).collect();
        let (pairs, stats) = intersection_pairs_bvh(&triangles, &nodes, &indices, &sources)
            .expect("intersection broad phase");
        assert!(pairs.is_empty());
        assert_eq!(stats.triangles_tested, 0);
        assert!(stats.nodes_pruned > 0);
        println!(
            "large_intersection faces={} nodes={} leaves={} triangles={} pruned={}",
            triangles.len(),
            stats.nodes_visited,
            stats.leaves_visited,
            stats.triangles_tested,
            stats.nodes_pruned,
        );
    }

    fn intersection_pair(a: Triangle, b: Triangle) -> Vec<[u32; 2]> {
        let triangles = vec![a, b];
        let (nodes, indices) = build_bvh(
            &triangles,
            BvhParameters {
                leaf_size: 1,
                max_depth: 8,
            },
        );
        intersection_pairs_bvh(&triangles, &nodes, &indices, &[0, 1])
            .expect("coplanar pair query")
            .0
    }

    #[test]
    fn coplanar_shared_vertex_and_edge_overlap_classification_is_robust() {
        let adjacent_a = planar_triangle(0, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], [0, 1, 2]);
        let adjacent_b = planar_triangle(1, [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], [1, 3, 2]);
        assert!(intersection_pair(adjacent_a, adjacent_b).is_empty());

        let touching_a = planar_triangle(0, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], [0, 1, 2]);
        let touching_b = planar_triangle(1, [[0.0, 0.0], [-2.0, 2.0], [-2.0, 3.0]], [0, 3, 4]);
        assert!(intersection_pair(touching_a, touching_b).is_empty());

        let vertex_overlap_a = planar_triangle(0, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], [0, 1, 2]);
        let vertex_overlap_b = planar_triangle(1, [[0.0, 0.0], [0.2, 0.2], [2.0, 0.0]], [0, 3, 4]);
        assert_eq!(
            intersection_pair(vertex_overlap_a, vertex_overlap_b),
            vec![[0, 1]]
        );

        let folded_a = planar_triangle(0, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], [0, 1, 2]);
        let folded_b = planar_triangle(1, [[1.0, 0.0], [0.25, 0.25], [0.0, 1.0]], [1, 3, 2]);
        assert_eq!(intersection_pair(folded_a, folded_b), vec![[0, 1]]);

        let crossing_a = planar_triangle(0, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], [0, 1, 2]);
        let crossing_b = planar_triangle(1, [[0.0, 0.0], [-0.2, 0.8], [0.8, -0.2]], [0, 3, 4]);
        assert_eq!(intersection_pair(crossing_a, crossing_b), vec![[0, 1]]);

        let nonshared_a = planar_triangle(0, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], [0, 1, 2]);
        let nonshared_b = planar_triangle(1, [[0.25, 0.25], [1.25, 0.25], [0.25, 1.25]], [3, 4, 5]);
        assert_eq!(intersection_pair(nonshared_a, nonshared_b), vec![[0, 1]]);
    }

    #[test]
    fn repeated_multithreaded_bvh_queries_are_bitwise_deterministic() {
        let triangles: Vec<_> = (0..1024)
            .map(|index| {
                synthetic_triangle(
                    index,
                    f64::from(index) * 2.0,
                    [index * 3, index * 3 + 1, index * 3 + 2],
                )
            })
            .collect();
        let (nodes, indices) = build_bvh(&triangles, BvhParameters::default());
        let expected = nearest_surface(&triangles, &nodes, &indices, [12.2, 0.2, 1.0])
            .expect("reference query")
            .0;
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let triangles = triangles.clone();
                let nodes = nodes.clone();
                let indices = indices.clone();
                std::thread::spawn(move || {
                    (0..32)
                        .map(|_| nearest_surface(&triangles, &nodes, &indices, [12.2, 0.2, 1.0]))
                        .collect::<Result<Vec<_>, _>>()
                })
            })
            .collect();
        for handle in handles {
            let results = handle.join().expect("query thread").expect("query result");
            let expected_stats = results[0].1;
            for (candidate, stats) in results {
                assert_candidate_bits(candidate, expected);
                assert_eq!(stats, expected_stats);
            }
        }
    }

    #[test]
    fn reference_encoding_rejects_truncated_bytes() {
        let reference = FrozenReference::from_mesh(&mesh(), FrozenReferenceOptions::default())
            .expect("reference");
        let bytes = reference.to_bytes().expect("encoding");
        for length in 0..bytes.len() {
            assert!(
                FrozenReference::from_bytes(&bytes[..length]).is_err(),
                "truncated encoding at {length} bytes must fail"
            );
        }
    }

    #[test]
    fn sha_known_vector() {
        assert_eq!(
            sha256(b"abc"),
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
    }
}
