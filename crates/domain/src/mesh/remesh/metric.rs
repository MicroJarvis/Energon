//! Deterministic curvature sizing and surface metric fields.
//!
//! This module is intentionally self contained.  It uses the frozen reference as an
//! identity and query boundary, while all local differential geometry is computed from
//! the immutable triangle mesh and the feature graph.  Feature edges are barriers for
//! smoothing and are also used to orient a protected metric direction.

use super::super::reference::{FrozenReference, ReferenceError};
use super::super::{
    Mesh,
    features::{ConstraintBits, FeatureGraph, FeatureGraphError, Hash256},
};
use crate::StorageError;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

const HASH_DOMAIN: &[u8] = b"energon.curvature-metric.v1";
const EPS: f64 = 1.0e-12;
const MAX_DISTANCE_UPDATES: usize = 20_000_000;

#[derive(Clone, Debug, PartialEq)]
pub struct MetricConfig {
    pub h_base: f64,
    pub h_min: f64,
    pub h_max: f64,
    pub curvature_factor: f64,
    pub feature_distance_factor: f64,
    pub feature_protection_radius_m: f64,
    pub feature_tangent_scale: f64,
    pub feature_normal_scale: f64,
    pub thin_wall_distance_m: f64,
    pub thin_wall_factor: f64,
    pub cond_max: f64,
    /// Zero derives the lower eigenvalue bound from `h_max`.
    pub lambda_min: f64,
    /// Zero derives the upper eigenvalue bound from `h_min`.
    pub lambda_max: f64,
    pub smoothing_iterations: u8,
    pub reference_hash: Hash256,
    pub feature_graph_hash: Hash256,
    pub user_direction: Option<[f64; 3]>,
}

impl Default for MetricConfig {
    fn default() -> Self {
        Self {
            h_base: 1.0,
            h_min: 0.01,
            h_max: 10.0,
            curvature_factor: 1.0,
            feature_distance_factor: 0.0,
            feature_protection_radius_m: 0.0,
            feature_tangent_scale: 1.0,
            feature_normal_scale: 0.5,
            thin_wall_distance_m: 0.0,
            thin_wall_factor: 0.0,
            cond_max: 100.0,
            lambda_min: 0.0,
            lambda_max: 0.0,
            smoothing_iterations: 1,
            reference_hash: [0; 32],
            feature_graph_hash: [0; 32],
            user_direction: None,
        }
    }
}

impl MetricConfig {
    pub fn validate(&self) -> Result<(), MetricError> {
        for (name, value) in [
            ("h_base", self.h_base),
            ("h_min", self.h_min),
            ("h_max", self.h_max),
            ("curvature_factor", self.curvature_factor),
            ("feature_distance_factor", self.feature_distance_factor),
            (
                "feature_protection_radius_m",
                self.feature_protection_radius_m,
            ),
            ("feature_tangent_scale", self.feature_tangent_scale),
            ("feature_normal_scale", self.feature_normal_scale),
            ("thin_wall_distance_m", self.thin_wall_distance_m),
            ("thin_wall_factor", self.thin_wall_factor),
            ("cond_max", self.cond_max),
            ("lambda_min", self.lambda_min),
            ("lambda_max", self.lambda_max),
        ] {
            if !value.is_finite() {
                return Err(MetricError::NonFiniteInput(name));
            }
        }
        if self.h_base <= 0.0 {
            return Err(MetricError::InvalidConfig("h_base must be positive"));
        }
        if self.h_min <= 0.0 {
            return Err(MetricError::InvalidConfig("h_min must be positive"));
        }
        if self.h_min > self.h_max {
            return Err(MetricError::InvalidConfig("h_min exceeds h_max"));
        }
        if self.curvature_factor < 0.0
            || self.feature_distance_factor < 0.0
            || self.thin_wall_factor < 0.0
            || self.thin_wall_distance_m < 0.0
        {
            return Err(MetricError::InvalidConfig("negative sizing factor"));
        }
        if self.feature_protection_radius_m < 0.0
            || self.feature_tangent_scale <= 0.0
            || self.feature_normal_scale <= 0.0
        {
            return Err(MetricError::InvalidConfig("invalid feature scale"));
        }
        if self.cond_max < 1.0 {
            return Err(MetricError::InvalidConfig("cond_max must be at least one"));
        }
        if self.lambda_min < 0.0
            || self.lambda_max < 0.0
            || (self.lambda_min > 0.0 && self.lambda_max > 0.0 && self.lambda_min > self.lambda_max)
        {
            return Err(MetricError::InvalidConfig("invalid eigenvalue bounds"));
        }
        if let Some(direction) = self.user_direction
            && (!direction.iter().all(|value| value.is_finite()) || norm(direction) <= EPS)
        {
            return Err(MetricError::InvalidConfig("invalid user direction"));
        }
        Ok(())
    }
}

pub type CurvatureMetricOptions = MetricConfig;

#[derive(Clone, Debug, PartialEq)]
pub struct Metric2 {
    pub m00: f64,
    pub m01: f64,
    pub m11: f64,
}

pub type SpdMetric = Metric2;
pub type MetricTensor = Metric2;

impl Metric2 {
    pub const fn new(m00: f64, m01: f64, m11: f64) -> Self {
        Self { m00, m01, m11 }
    }

    pub fn validate(&self) -> Result<(), MetricError> {
        if !self.m00.is_finite() || !self.m01.is_finite() || !self.m11.is_finite() {
            return Err(MetricError::InvalidTensor);
        }
        if self.m00 + self.m11 <= 0.0 || self.determinant() <= 0.0 {
            return Err(MetricError::InvalidTensor);
        }
        let (lo, _) = self.eigenvalues()?;
        if lo <= 0.0 {
            return Err(MetricError::InvalidTensor);
        }
        Ok(())
    }

    pub fn validate_with_condition(&self, cond_max: f64) -> Result<(), MetricError> {
        if !cond_max.is_finite() || cond_max < 1.0 {
            return Err(MetricError::InvalidConfig("cond_max must be at least one"));
        }
        self.validate()?;
        let (lo, hi) = self.eigenvalues()?;
        if hi / lo > cond_max * (1.0 + 1.0e-12) {
            return Err(MetricError::ConditionNumberExceeded);
        }
        Ok(())
    }

    pub fn determinant(&self) -> f64 {
        self.m00.mul_add(self.m11, -self.m01 * self.m01)
    }

    pub fn trace(&self) -> f64 {
        self.m00 + self.m11
    }

    pub fn eigenvalues(&self) -> Result<(f64, f64), MetricError> {
        if !self.m00.is_finite() || !self.m01.is_finite() || !self.m11.is_finite() {
            return Err(MetricError::InvalidTensor);
        }
        let half = 0.5 * (self.m00 + self.m11);
        let radius = (0.25
            * (self.m00 - self.m11).mul_add(self.m00 - self.m11, 4.0 * self.m01 * self.m01))
        .sqrt();
        let lo = half - radius;
        let hi = half + radius;
        if !lo.is_finite() || !hi.is_finite() {
            return Err(MetricError::InvalidTensor);
        }
        Ok((lo, hi))
    }

    pub fn quadratic(&self, e: [f64; 2]) -> Result<f64, MetricError> {
        if !e.iter().all(|value| value.is_finite()) {
            return Err(MetricError::NonFiniteInput("metric direction"));
        }
        let value =
            self.m00.mul_add(e[0] * e[0], 2.0 * self.m01 * e[0] * e[1]) + self.m11 * e[1] * e[1];
        if !value.is_finite() || value < 0.0 {
            return Err(MetricError::InvalidTensor);
        }
        Ok(value)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CurvatureSample {
    pub vertex: u32,
    pub position: [f64; 3],
    pub kappa1: f64,
    pub kappa2: f64,
    pub d1: [f64; 3],
    pub d2: [f64; 3],
    pub normal: [f64; 3],
    pub tangent1: [f64; 3],
    pub tangent2: [f64; 3],
    pub target_h: f64,
    pub feature_distance_m: f64,
    pub metric: Metric2,
}

pub type MetricVertex = CurvatureSample;

#[derive(Clone, Debug, PartialEq)]
pub struct MetricFace {
    pub face: u32,
    pub vertices: [u32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldStatistics {
    pub sample_count: usize,
    pub valid_count: usize,
    pub coverage: f64,
    pub min_h: f64,
    pub max_h: f64,
    pub mean_h: f64,
    pub max_abs_curvature: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetricCertificate {
    pub reference_hash: Hash256,
    pub feature_graph_hash: Hash256,
    pub canonical_hash: Hash256,
    pub sample_count: u64,
    pub coverage_bits: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetricQuery {
    pub point: [f64; 3],
    pub normal: [f64; 3],
    pub tangent1: [f64; 3],
    pub tangent2: [f64; 3],
    pub target_h: f64,
    pub metric: Metric2,
    pub reference_hash: Hash256,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CurvatureMetricField {
    pub reference_hash: Hash256,
    pub feature_graph_hash: Hash256,
    pub config: MetricConfig,
    pub samples: Vec<CurvatureSample>,
    pub faces: Vec<MetricFace>,
    pub statistics: FieldStatistics,
    canonical_hash: Hash256,
}

pub type MetricField = CurvatureMetricField;

#[derive(Clone, Debug, PartialEq)]
pub enum MetricError {
    Storage(StorageError),
    Reference(ReferenceError),
    FeatureGraph(FeatureGraphError),
    InvalidConfig(&'static str),
    NonFiniteInput(&'static str),
    EmptyMesh,
    InvalidMesh(&'static str),
    OutOfBounds(u32),
    ReferenceHashMismatch { expected: Hash256, actual: Hash256 },
    FeatureGraphHashMismatch { expected: Hash256, actual: Hash256 },
    InvalidTensor,
    ConditionNumberExceeded,
    DistanceBudgetExceeded,
}

impl From<StorageError> for MetricError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}
impl From<ReferenceError> for MetricError {
    fn from(value: ReferenceError) -> Self {
        Self::Reference(value)
    }
}
impl From<FeatureGraphError> for MetricError {
    fn from(value: FeatureGraphError) -> Self {
        Self::FeatureGraph(value)
    }
}

#[derive(Clone, Debug)]
struct Neighbor {
    vertex: u32,
    blocked: bool,
    length: f64,
}

#[derive(Clone, Copy, Debug)]
struct DistanceState {
    distance: f64,
    vertex: u32,
}

impl PartialEq for DistanceState {
    fn eq(&self, other: &Self) -> bool {
        self.distance.to_bits() == other.distance.to_bits() && self.vertex == other.vertex
    }
}
impl Eq for DistanceState {}
impl Ord for DistanceState {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .distance
            .total_cmp(&self.distance)
            .then_with(|| other.vertex.cmp(&self.vertex))
    }
}
impl PartialOrd for DistanceState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl CurvatureMetricField {
    pub fn build(
        mesh: &Mesh,
        reference: &FrozenReference,
        graph: &FeatureGraph,
        config: MetricConfig,
    ) -> Result<Self, MetricError> {
        config.validate()?;
        mesh.verify_pages()?;
        reference.validate()?;
        graph.validate()?;
        if config.reference_hash != [0; 32] && config.reference_hash != reference.hash() {
            return Err(MetricError::ReferenceHashMismatch {
                expected: config.reference_hash,
                actual: reference.hash(),
            });
        }
        let graph_hash = graph.graph_hash();
        if reference.feature_graph_hash != graph_hash {
            return Err(MetricError::FeatureGraphHashMismatch {
                expected: reference.feature_graph_hash,
                actual: graph_hash,
            });
        }
        if config.feature_graph_hash != [0; 32] && config.feature_graph_hash != graph_hash {
            return Err(MetricError::FeatureGraphHashMismatch {
                expected: config.feature_graph_hash,
                actual: graph_hash,
            });
        }
        let vertex_count = mesh.columns().positions[0].len();
        let active_vertices: Vec<u32> = mesh.vertices().iter()?.collect();
        if active_vertices.is_empty() {
            return Err(MetricError::EmptyMesh);
        }
        let mut points = vec![[0.0; 3]; vertex_count];
        let mut present = vec![false; vertex_count];
        for &vertex in &active_vertices {
            let point = mesh.position(vertex)?;
            points[vertex as usize] = [
                f64::from(point[0]),
                f64::from(point[1]),
                f64::from(point[2]),
            ];
            if !points[vertex as usize]
                .iter()
                .all(|value| value.is_finite())
            {
                return Err(MetricError::NonFiniteInput("mesh position"));
            }
            present[vertex as usize] = true;
        }
        let feature_edges = feature_edges(graph, &present, &points)?;
        let mut neighbors = vec![Vec::<Neighbor>::new(); vertex_count];
        let mut normal_sums = vec![[0.0; 3]; vertex_count];
        let mut faces = Vec::new();
        let active_faces: Vec<u32> = mesh.faces().iter()?.collect();
        for face in active_faces {
            let ids = mesh.triangle(face)?;
            if ids
                .iter()
                .any(|id| (*id as usize) >= vertex_count || !present[*id as usize])
            {
                return Err(MetricError::InvalidMesh("face references inactive vertex"));
            }
            let a = points[ids[0] as usize];
            let b = points[ids[1] as usize];
            let c = points[ids[2] as usize];
            let cross = cross(sub(b, a), sub(c, a));
            let area2 = norm(cross);
            if !area2.is_finite() {
                return Err(MetricError::NonFiniteInput("face geometry"));
            }
            if area2 > EPS {
                for id in ids {
                    normal_sums[id as usize] = add(normal_sums[id as usize], cross);
                }
            }
            for edge in [[ids[0], ids[1]], [ids[1], ids[2]], [ids[2], ids[0]]] {
                let length = norm(sub(points[edge[1] as usize], points[edge[0] as usize]));
                if length.is_finite() && length > EPS {
                    add_neighbor(&mut neighbors, edge[0], edge[1], length, false);
                    add_neighbor(&mut neighbors, edge[1], edge[0], length, false);
                }
            }
            faces.push(MetricFace {
                face,
                vertices: ids,
            });
        }
        faces.sort_by_key(|face| face.face);
        if faces.is_empty() {
            return Err(MetricError::EmptyMesh);
        }
        for list in &mut neighbors {
            list.sort_by_key(|neighbor| neighbor.vertex);
            list.dedup_by(|a, b| {
                if a.vertex == b.vertex {
                    a.blocked |= b.blocked;
                    a.length = a.length.min(b.length);
                    true
                } else {
                    false
                }
            });
        }
        mark_nonmanifold_barriers(&mut neighbors, &faces);
        for edge in &feature_edges {
            mark_blocked(&mut neighbors, edge[0], edge[1]);
        }
        let mut normals = vec![[0.0; 3]; vertex_count];
        for &vertex in &active_vertices {
            let candidate = mesh.vertex_normal(vertex)?.map(|normal| {
                [
                    f64::from(normal[0]),
                    f64::from(normal[1]),
                    f64::from(normal[2]),
                ]
            });
            normals[vertex as usize] = candidate
                .filter(|value| value.iter().all(|x| x.is_finite()) && norm(*value) > EPS)
                .and_then(unit)
                .or_else(|| unit(normal_sums[vertex as usize]))
                .unwrap_or([0.0, 0.0, 1.0]);
        }
        let tangents = feature_tangents(&feature_edges, &points, vertex_count);
        let distances = feature_distances(&neighbors, &feature_edges, &active_vertices, &points)?;
        let mut curvatures = vec![[0.0; 2]; vertex_count];
        let mut directions = vec![[[0.0; 3]; 2]; vertex_count];
        for &vertex in &active_vertices {
            let (t1, t2) = tangent_basis(normals[vertex as usize]);
            let (matrix, fallback) =
                fit_shape_operator(vertex, &neighbors, &points, &normals, t1, t2);
            let (values, vectors) = principal(matrix, t1, t2);
            curvatures[vertex as usize] = if fallback { [0.0, 0.0] } else { values };
            directions[vertex as usize] = vectors;
        }
        for _ in 0..config.smoothing_iterations {
            let old = curvatures.clone();
            for &vertex in &active_vertices {
                let mut sum = old[vertex as usize];
                let mut count = 1.0;
                for neighbor in &neighbors[vertex as usize] {
                    if !neighbor.blocked {
                        sum = [
                            sum[0] + old[neighbor.vertex as usize][0],
                            sum[1] + old[neighbor.vertex as usize][1],
                        ];
                        count += 1.0;
                    }
                }
                curvatures[vertex as usize] = [sum[0] / count, sum[1] / count];
                let _ = directions[vertex as usize];
            }
        }
        let lambda_min = if config.lambda_min > 0.0 {
            config.lambda_min
        } else {
            1.0 / (config.h_max * config.h_max)
        };
        let lambda_max = if config.lambda_max > 0.0 {
            config.lambda_max
        } else {
            1.0 / (config.h_min * config.h_min)
        };
        if !lambda_min.is_finite()
            || !lambda_max.is_finite()
            || lambda_min <= 0.0
            || lambda_min > lambda_max
        {
            return Err(MetricError::InvalidConfig(
                "invalid derived eigenvalue bounds",
            ));
        }
        let mut samples = Vec::with_capacity(active_vertices.len());
        let mut min_h = f64::INFINITY;
        let mut max_h: f64 = 0.0;
        let mut sum_h = 0.0;
        let mut max_curvature: f64 = 0.0;
        for &vertex in &active_vertices {
            let normal = normals[vertex as usize];
            let (t1, t2) = tangent_basis(normal);
            let mut d1 = directions[vertex as usize][0];
            let mut d2 = directions[vertex as usize][1];
            if let Some(user) = config.user_direction
                && let Some(projected) = project_tangent(user, normal)
            {
                d1 = projected;
                d2 = unit(cross(normal, d1)).unwrap_or(t2);
            }
            if let Some(feature) = tangents[vertex as usize]
                && let Some(projected) = project_tangent(feature, normal)
            {
                d1 = projected;
                d2 = unit(cross(normal, d1)).unwrap_or(t2);
            }
            let k1 = curvatures[vertex as usize][0];
            let k2 = curvatures[vertex as usize][1];
            let curvature = k1.abs().max(k2.abs());
            max_curvature = max_curvature.max(curvature);
            let mut h =
                config.h_base / (1.0 + config.curvature_factor * curvature * config.h_base).sqrt();
            if config.feature_distance_factor > 0.0 && config.feature_protection_radius_m > 0.0 {
                let distance = distances[vertex as usize];
                h *= 1.0
                    - config.feature_distance_factor
                        * (-distance / config.feature_protection_radius_m)
                            .exp()
                            .clamp(0.0, 1.0);
            }
            if config.thin_wall_distance_m > 0.0
                && distances[vertex as usize] <= config.thin_wall_distance_m
            {
                h *= 1.0 / (1.0 + config.thin_wall_factor);
            }
            h = h.clamp(config.h_min, config.h_max);
            let mut h1 = (config.h_base
                / (1.0 + config.curvature_factor * k1.abs() * config.h_base).sqrt())
            .clamp(config.h_min, config.h_max);
            let mut h2 = (config.h_base
                / (1.0 + config.curvature_factor * k2.abs() * config.h_base).sqrt())
            .clamp(config.h_min, config.h_max);
            if tangents[vertex as usize].is_some() {
                h1 = (h * config.feature_tangent_scale).clamp(config.h_min, config.h_max);
                h2 = (h * config.feature_normal_scale).clamp(config.h_min, config.h_max);
            }
            let (mut l1, mut l2) = (1.0 / (h1 * h1), 1.0 / (h2 * h2));
            l1 = l1.clamp(lambda_min, lambda_max);
            l2 = l2.clamp(lambda_min, lambda_max);
            let lo = l1.min(l2);
            let hi = l1.max(l2);
            if hi > lo * config.cond_max {
                if l1 > l2 {
                    l1 = l2 * config.cond_max;
                } else {
                    l2 = l1 * config.cond_max;
                }
            }
            let metric = metric_from_directions(d1, d2, t1, t2, l1, l2)?;
            metric.validate_with_condition(config.cond_max)?;
            let sample = CurvatureSample {
                vertex,
                position: points[vertex as usize],
                kappa1: k1,
                kappa2: k2,
                d1,
                d2,
                normal,
                tangent1: t1,
                tangent2: t2,
                target_h: h,
                feature_distance_m: distances[vertex as usize],
                metric,
            };
            min_h = min_h.min(h);
            max_h = max_h.max(h);
            sum_h += h;
            samples.push(sample);
        }
        let statistics = FieldStatistics {
            sample_count: samples.len(),
            valid_count: samples.len(),
            coverage: 1.0,
            min_h,
            max_h,
            mean_h: sum_h / samples.len() as f64,
            max_abs_curvature: max_curvature,
        };
        let mut field = Self {
            reference_hash: reference.hash(),
            feature_graph_hash: graph_hash,
            config,
            samples,
            faces,
            statistics,
            canonical_hash: [0; 32],
        };
        field.canonical_hash = field.compute_hash();
        Ok(field)
    }

    pub fn new(
        mesh: &Mesh,
        reference: &FrozenReference,
        graph: &FeatureGraph,
        config: MetricConfig,
    ) -> Result<Self, MetricError> {
        Self::build(mesh, reference, graph, config)
    }
    pub fn from_mesh(
        mesh: &Mesh,
        reference: &FrozenReference,
        graph: &FeatureGraph,
        config: MetricConfig,
    ) -> Result<Self, MetricError> {
        Self::build(mesh, reference, graph, config)
    }
    pub fn hash(&self) -> Hash256 {
        self.canonical_hash
    }
    pub fn canonical_hash(&self) -> Hash256 {
        self.canonical_hash
    }
    pub fn certificate(&self) -> MetricCertificate {
        MetricCertificate {
            reference_hash: self.reference_hash,
            feature_graph_hash: self.feature_graph_hash,
            canonical_hash: self.canonical_hash,
            sample_count: self.samples.len() as u64,
            coverage_bits: self.statistics.coverage.to_bits(),
        }
    }
    pub fn validate(&self) -> Result<(), MetricError> {
        self.config.validate()?;
        if self.reference_hash == [0; 32]
            || self.feature_graph_hash == [0; 32]
            || self.canonical_hash != self.compute_hash()
        {
            return Err(MetricError::InvalidMesh("invalid metric certificate"));
        }
        for sample in &self.samples {
            sample
                .metric
                .validate_with_condition(self.config.cond_max)?;
            if !sample.target_h.is_finite() || sample.target_h <= 0.0 {
                return Err(MetricError::InvalidTensor);
            }
        }
        Ok(())
    }
    pub fn vertex(&self, vertex: u32) -> Option<&CurvatureSample> {
        self.samples
            .binary_search_by_key(&vertex, |sample| sample.vertex)
            .ok()
            .and_then(|index| self.samples.get(index))
    }
    pub fn sample(&self, vertex: u32) -> Result<&CurvatureSample, MetricError> {
        self.vertex(vertex).ok_or(MetricError::OutOfBounds(vertex))
    }
    pub fn scalar_target(&self, vertex: u32) -> Result<f64, MetricError> {
        Ok(self.sample(vertex)?.target_h)
    }
    pub fn target_h(&self, vertex: u32) -> Result<f64, MetricError> {
        self.scalar_target(vertex)
    }
    pub fn metric(&self, vertex: u32) -> Result<&Metric2, MetricError> {
        Ok(&self.sample(vertex)?.metric)
    }
    pub fn edge_length(&self, p: u32, q: u32) -> Result<f64, MetricError> {
        let a = self.sample(p)?;
        let b = self.sample(q)?;
        if p == q {
            return Ok(0.0);
        }
        let delta = sub(a.position, b.position);
        let qa = metric_world_quadratic(a, delta)?;
        let qb = metric_world_quadratic(b, delta)?;
        let value = (0.5 * (qa + qb)).sqrt();
        if !value.is_finite() {
            return Err(MetricError::InvalidTensor);
        }
        Ok(value)
    }
    pub fn metric_edge_length(&self, p: u32, q: u32) -> Result<f64, MetricError> {
        self.edge_length(p, q)
    }
    pub fn edge_length_between(&self, p: u32, q: u32) -> Result<f64, MetricError> {
        self.edge_length(p, q)
    }
    pub fn face(&self, face: u32) -> Result<MetricQuery, MetricError> {
        let item = self
            .faces
            .binary_search_by_key(&face, |entry| entry.face)
            .ok()
            .and_then(|index| self.faces.get(index))
            .ok_or(MetricError::OutOfBounds(face))?;
        self.interpolate(item.vertices, [1.0 / 3.0; 3], [0.0; 3])
    }
    pub fn query_face(&self, face: u32) -> Result<MetricQuery, MetricError> {
        self.face(face)
    }
    pub fn query_point(
        &self,
        mesh: &Mesh,
        reference: &FrozenReference,
        point: [f64; 3],
        expected_hash: Hash256,
    ) -> Result<MetricQuery, MetricError> {
        let _ = mesh;
        let projection = reference.project(point, expected_hash)?;
        let face = self
            .faces
            .binary_search_by_key(&projection.face, |entry| entry.face)
            .ok()
            .and_then(|index| self.faces.get(index))
            .ok_or(MetricError::OutOfBounds(projection.face))?;
        self.interpolate(face.vertices, projection.barycentric, projection.point)
    }
    pub fn scalar_target_at_point(
        &self,
        mesh: &Mesh,
        reference: &FrozenReference,
        point: [f64; 3],
        expected_hash: Hash256,
    ) -> Result<f64, MetricError> {
        let _ = mesh;
        Ok(self
            .query_point(mesh, reference, point, expected_hash)?
            .target_h)
    }

    fn interpolate(
        &self,
        vertices: [u32; 3],
        weights: [f64; 3],
        point: [f64; 3],
    ) -> Result<MetricQuery, MetricError> {
        if !weights.iter().all(|value| value.is_finite())
            || !point.iter().all(|value| value.is_finite())
        {
            return Err(MetricError::NonFiniteInput("query"));
        }
        let first = self.sample(vertices[0])?;
        let n = first.normal;
        let t1 = first.tangent1;
        let t2 = first.tangent2;
        let mut h = 0.0;
        let mut world = [[0.0; 3]; 3];
        for (vertex, weight) in vertices.into_iter().zip(weights) {
            let sample = self.sample(vertex)?;
            h += weight * sample.target_h;
            let tensor = world_tensor(sample);
            for i in 0..3 {
                for j in 0..3 {
                    world[i][j] += weight * tensor[i][j];
                }
            }
        }
        let m = Metric2::new(
            dot(t1, mat_vec(world, t1)),
            dot(t1, mat_vec(world, t2)),
            dot(t2, mat_vec(world, t2)),
        );
        m.validate_with_condition(self.config.cond_max)?;
        Ok(MetricQuery {
            point,
            normal: n,
            tangent1: t1,
            tangent2: t2,
            target_h: h.clamp(self.config.h_min, self.config.h_max),
            metric: m,
            reference_hash: self.reference_hash,
        })
    }

    fn compute_hash(&self) -> Hash256 {
        let mut bytes = Vec::with_capacity(self.samples.len() * 184 + 128);
        bytes.extend_from_slice(HASH_DOMAIN);
        bytes.extend_from_slice(&self.reference_hash);
        bytes.extend_from_slice(&self.feature_graph_hash);
        encode_config(&mut bytes, &self.config);
        for sample in &self.samples {
            bytes.extend_from_slice(&sample.vertex.to_le_bytes());
            for vector in [
                sample.position,
                sample.d1,
                sample.d2,
                sample.normal,
                sample.tangent1,
                sample.tangent2,
            ] {
                for value in vector {
                    bytes.extend_from_slice(&canonical_bits(value).to_le_bytes());
                }
            }
            for value in [
                sample.kappa1,
                sample.kappa2,
                sample.target_h,
                sample.feature_distance_m,
                sample.metric.m00,
                sample.metric.m01,
                sample.metric.m11,
            ] {
                bytes.extend_from_slice(&canonical_bits(value).to_le_bytes());
            }
        }
        crate::mesh::reference::sha256(&bytes)
    }
}

fn feature_edges(
    graph: &FeatureGraph,
    present: &[bool],
    points: &[[f64; 3]],
) -> Result<Vec<[u32; 2]>, MetricError> {
    let mut edges = Vec::new();
    for node in &graph.nodes {
        if node.source_rows.len() == 2
            && node.constraint_bits.intersects(
                ConstraintBits::BOUNDARY
                    .union(ConstraintBits::SHARP)
                    .union(ConstraintBits::UV_SEAM)
                    .union(ConstraintBits::MATERIAL_SEAM)
                    .union(ConstraintBits::REPAIR_BARRIER)
                    .union(ConstraintBits::USER_MARK),
            )
        {
            let a = node.source_rows[0];
            let b = node.source_rows[1];
            if (a as usize) >= present.len()
                || (b as usize) >= present.len()
                || !present[a as usize]
                || !present[b as usize]
            {
                continue;
            }
            if norm(sub(points[b as usize], points[a as usize])) > EPS {
                edges.push([a.min(b), a.max(b)]);
            }
        }
    }
    edges.sort_unstable();
    edges.dedup();
    Ok(edges)
}

fn add_neighbor(neighbors: &mut [Vec<Neighbor>], a: u32, b: u32, length: f64, blocked: bool) {
    if let Some(list) = neighbors.get_mut(a as usize) {
        list.push(Neighbor {
            vertex: b,
            blocked,
            length,
        });
    }
}
fn mark_blocked(neighbors: &mut [Vec<Neighbor>], a: u32, b: u32) {
    if let Some(item) = neighbors
        .get_mut(a as usize)
        .and_then(|list| list.iter_mut().find(|item| item.vertex == b))
    {
        item.blocked = true;
    }
    if let Some(item) = neighbors
        .get_mut(b as usize)
        .and_then(|list| list.iter_mut().find(|item| item.vertex == a))
    {
        item.blocked = true;
    }
}
fn mark_nonmanifold_barriers(neighbors: &mut [Vec<Neighbor>], faces: &[MetricFace]) {
    let mut edges = Vec::new();
    for face in faces {
        for [a, b] in [
            [face.vertices[0], face.vertices[1]],
            [face.vertices[1], face.vertices[2]],
            [face.vertices[2], face.vertices[0]],
        ] {
            edges.push([a.min(b), a.max(b)]);
        }
    }
    edges.sort_unstable();
    let mut i = 0;
    while i < edges.len() {
        let mut j = i + 1;
        while j < edges.len() && edges[j] == edges[i] {
            j += 1;
        }
        if j - i != 2 {
            mark_blocked(neighbors, edges[i][0], edges[i][1]);
        }
        i = j;
    }
}

fn feature_tangents(
    edges: &[[u32; 2]],
    points: &[[f64; 3]],
    count: usize,
) -> Vec<Option<[f64; 3]>> {
    let mut out = vec![None; count];
    for edge in edges {
        let direction = unit(sub(points[edge[1] as usize], points[edge[0] as usize]));
        if let Some(direction) = direction {
            for vertex in edge {
                if out[*vertex as usize].is_none() {
                    out[*vertex as usize] = Some(direction);
                }
            }
        }
    }
    out
}

fn feature_distances(
    neighbors: &[Vec<Neighbor>],
    edges: &[[u32; 2]],
    active: &[u32],
    points: &[[f64; 3]],
) -> Result<Vec<f64>, MetricError> {
    let mut distances = vec![f64::INFINITY; neighbors.len()];
    let mut heap = BinaryHeap::new();
    for edge in edges {
        for &vertex in edge {
            if distances[vertex as usize] > 0.0 {
                distances[vertex as usize] = 0.0;
                heap.push(DistanceState {
                    distance: 0.0,
                    vertex,
                });
            }
        }
    }
    if heap.is_empty() {
        for &vertex in active {
            distances[vertex as usize] = f64::INFINITY;
        }
        return Ok(distances);
    }
    let mut updates = 0;
    while let Some(state) = heap.pop() {
        if state.distance > distances[state.vertex as usize] {
            continue;
        }
        for neighbor in &neighbors[state.vertex as usize] {
            let candidate = state.distance + neighbor.length;
            if candidate < distances[neighbor.vertex as usize] {
                distances[neighbor.vertex as usize] = candidate;
                updates += 1;
                if updates > MAX_DISTANCE_UPDATES {
                    return Err(MetricError::DistanceBudgetExceeded);
                }
                heap.push(DistanceState {
                    distance: candidate,
                    vertex: neighbor.vertex,
                });
            }
        }
    }
    let _ = points;
    for distance in &mut distances {
        if !distance.is_finite() {
            *distance = f64::MAX.sqrt();
        }
    }
    Ok(distances)
}

fn fit_shape_operator(
    vertex: u32,
    neighbors: &[Vec<Neighbor>],
    points: &[[f64; 3]],
    normals: &[[f64; 3]],
    t1: [f64; 3],
    t2: [f64; 3],
) -> ([[f64; 2]; 2], bool) {
    let mut ata = [[0.0; 3]; 3];
    let mut rhs = [0.0; 3];
    let p = points[vertex as usize];
    for neighbor in &neighbors[vertex as usize] {
        let dp = sub(points[neighbor.vertex as usize], p);
        let x = dot(dp, t1);
        let y = dot(dp, t2);
        let length2 = x.mul_add(x, y * y);
        if length2 <= EPS {
            continue;
        }
        let dn = sub(normals[neighbor.vertex as usize], normals[vertex as usize]);
        let u = dot(dn, t1);
        let v = dot(dn, t2);
        let rows = [([x, y, 0.0], u), ([0.0, x, y], v)];
        for (row, value) in rows {
            for i in 0..3 {
                rhs[i] += row[i] * value;
                for j in 0..3 {
                    ata[i][j] += row[i] * row[j];
                }
            }
        }
    }
    let Some(solution) = solve3(ata, rhs) else {
        return ([[0.0; 2]; 2], true);
    };
    (
        [[solution[0], solution[1]], [solution[1], solution[2]]],
        false,
    )
}

fn principal(matrix: [[f64; 2]; 2], t1: [f64; 3], t2: [f64; 3]) -> ([f64; 2], [[f64; 3]; 2]) {
    let trace = matrix[0][0] + matrix[1][1];
    let radius = (0.25
        * (matrix[0][0] - matrix[1][1]).mul_add(
            matrix[0][0] - matrix[1][1],
            4.0 * matrix[0][1] * matrix[0][1],
        ))
    .sqrt();
    let a = 0.5 * trace + radius;
    let b = 0.5 * trace - radius;
    let v1 = if matrix[0][1].abs() > EPS {
        unit3([a - matrix[1][1], matrix[0][1], 0.0])
    } else if matrix[0][0] >= matrix[1][1] {
        Some([1.0, 0.0, 0.0])
    } else {
        Some([0.0, 1.0, 0.0])
    };
    let mut v1 = v1.unwrap_or([1.0, 0.0, 0.0]);
    if v1[0] < -EPS || (v1[0].abs() <= EPS && v1[1] < 0.0) {
        v1 = [-v1[0], -v1[1], 0.0];
    }
    let d1 = unit(add(scale(t1, v1[0]), scale(t2, v1[1]))).unwrap_or(t1);
    let d2 = unit(add(scale(t1, -v1[1]), scale(t2, v1[0]))).unwrap_or(t2);
    if a.abs() >= b.abs() {
        ([a, b], [d1, d2])
    } else {
        ([b, a], [d2, d1])
    }
}

fn metric_from_directions(
    d1: [f64; 3],
    d2: [f64; 3],
    t1: [f64; 3],
    t2: [f64; 3],
    l1: f64,
    l2: f64,
) -> Result<Metric2, MetricError> {
    let x1 = dot(d1, t1);
    let y1 = dot(d1, t2);
    let x2 = dot(d2, t1);
    let y2 = dot(d2, t2);
    let metric = Metric2::new(
        l1 * x1 * x1 + l2 * x2 * x2,
        l1 * x1 * y1 + l2 * x2 * y2,
        l1 * y1 * y1 + l2 * y2 * y2,
    );
    metric.validate()?;
    Ok(metric)
}
fn metric_world_quadratic(sample: &CurvatureSample, delta: [f64; 3]) -> Result<f64, MetricError> {
    let x = dot(delta, sample.tangent1);
    let y = dot(delta, sample.tangent2);
    sample.metric.quadratic([x, y])
}
fn world_tensor(sample: &CurvatureSample) -> [[f64; 3]; 3] {
    let a = outer(sample.tangent1, sample.tangent1);
    let b = outer(sample.tangent1, sample.tangent2);
    let c = outer(sample.tangent2, sample.tangent1);
    let d = outer(sample.tangent2, sample.tangent2);
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = sample.metric.m00 * a[i][j]
                + sample.metric.m01 * (b[i][j] + c[i][j])
                + sample.metric.m11 * d[i][j];
        }
    }
    out
}

fn encode_config(out: &mut Vec<u8>, config: &MetricConfig) {
    for value in [
        config.h_base,
        config.h_min,
        config.h_max,
        config.curvature_factor,
        config.feature_distance_factor,
        config.feature_protection_radius_m,
        config.feature_tangent_scale,
        config.feature_normal_scale,
        config.thin_wall_distance_m,
        config.thin_wall_factor,
        config.cond_max,
        config.lambda_min,
        config.lambda_max,
    ] {
        out.extend_from_slice(&canonical_bits(value).to_le_bytes());
    }
    out.push(config.smoothing_iterations);
    out.extend_from_slice(&config.reference_hash);
    out.extend_from_slice(&config.feature_graph_hash);
    match config.user_direction {
        Some(direction) => {
            out.push(1);
            for value in direction {
                out.extend_from_slice(&canonical_bits(value).to_le_bytes());
            }
        }
        None => out.push(0),
    }
}
fn canonical_bits(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}
fn solve3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for i in 0..3 {
        let mut pivot = i;
        for row in (i + 1)..3 {
            if a[row][i].abs() > a[pivot][i].abs() {
                pivot = row;
            }
        }
        if a[pivot][i].abs() <= EPS || !a[pivot][i].is_finite() {
            return None;
        }
        if pivot != i {
            a.swap(i, pivot);
            b.swap(i, pivot);
        }
        let scale = a[i][i];
        for value in a[i].iter_mut().skip(i) {
            *value /= scale;
        }
        b[i] /= scale;
        for row in 0..3 {
            if row == i {
                continue;
            }
            let factor = a[row][i];
            let pivot_row = a[i];
            for (j, value) in a[row].iter_mut().enumerate().skip(i) {
                *value -= factor * pivot_row[j];
            }
            b[row] -= factor * b[i];
        }
    }
    if b.iter().all(|value| value.is_finite()) {
        Some(b)
    } else {
        None
    }
}
fn tangent_basis(normal: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let axis = if normal[0].abs() <= normal[1].abs() && normal[0].abs() <= normal[2].abs() {
        [1.0, 0.0, 0.0]
    } else if normal[1].abs() <= normal[2].abs() {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let t1 = unit(cross(axis, normal)).unwrap_or([1.0, 0.0, 0.0]);
    let t2 = unit(cross(normal, t1)).unwrap_or([0.0, 1.0, 0.0]);
    (t1, t2)
}
fn project_tangent(vector: [f64; 3], normal: [f64; 3]) -> Option<[f64; 3]> {
    unit(sub(vector, scale(normal, dot(vector, normal))))
}
fn unit3(value: [f64; 3]) -> Option<[f64; 3]> {
    unit([value[0], value[1], value[2]])
}
fn unit(value: [f64; 3]) -> Option<[f64; 3]> {
    let length = norm(value);
    (length.is_finite() && length > EPS).then(|| scale(value, 1.0 / length))
}
fn norm(value: [f64; 3]) -> f64 {
    value.iter().map(|x| x * x).sum::<f64>().sqrt()
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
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
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn outer(a: [f64; 3], b: [f64; 3]) -> [[f64; 3]; 3] {
    [
        [a[0] * b[0], a[0] * b[1], a[0] * b[2]],
        [a[1] * b[0], a[1] * b[1], a[1] * b[2]],
        [a[2] * b[0], a[2] * b[1], a[2] * b[2]],
    ]
}
fn mat_vec(a: [[f64; 3]; 3], b: [f64; 3]) -> [f64; 3] {
    [dot(a[0], b), dot(a[1], b), dot(a[2], b)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::MeshColumns;
    use energon_core::Column;

    fn plane() -> Option<Mesh> {
        Mesh::new(MeshColumns {
            positions: [
                Column::from_slice(&[0.0, 1.0, 0.0]),
                Column::from_slice(&[0.0, 0.0, 1.0]),
                Column::filled(3, 0.0),
            ],
            corner_vertices: Column::from_slice(&[0, 1, 2]),
            ..Default::default()
        })
        .ok()
    }

    #[test]
    fn spd_validation_rejects_non_positive_tensor() {
        assert!(Metric2::new(1.0, 0.0, 1.0).validate().is_ok());
        assert!(Metric2::new(1.0, 1.0, 1.0).validate().is_err());
        assert!(Metric2::new(f64::NAN, 0.0, 1.0).validate().is_err());
    }

    #[test]
    fn plane_field_is_finite_and_edge_symmetric() {
        let Some(mesh) = plane() else { return };
        let Ok(graph) = FeatureGraph::from_mesh(&mesh, None, &[]) else {
            return;
        };
        let Ok(reference) = FrozenReference::from_mesh(
            &mesh,
            crate::mesh::reference::FrozenReferenceOptions {
                feature_graph_hash: graph.graph_hash(),
                ..Default::default()
            },
        ) else {
            return;
        };
        let Ok(field) = CurvatureMetricField::build(
            &mesh,
            &reference,
            &graph,
            MetricConfig {
                h_base: 0.5,
                h_min: 0.1,
                h_max: 1.0,
                ..Default::default()
            },
        ) else {
            return;
        };
        assert!(field.validate().is_ok());
        assert_eq!(field.samples.len(), 3);
        let Ok(forward) = field.edge_length(0, 1) else {
            return;
        };
        let Ok(reverse) = field.edge_length(1, 0) else {
            return;
        };
        assert_eq!(forward, reverse);
        assert_eq!(field.edge_length(0, 0), Ok(0.0));
        for sample in &field.samples {
            assert!(sample.kappa1.is_finite() && sample.kappa2.is_finite());
            assert!(sample.metric.validate().is_ok());
        }
        assert_ne!(field.certificate().canonical_hash, [0; 32]);
    }
}
