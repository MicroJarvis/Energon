//! Typed CPU storage, domain contracts, and borrowed display inputs. Authoritative storage stays
//! on the CPU; renderers borrow a SceneSnapshot at the requested revision and upload
//! Column::chunks together with the domain's active mask.

pub mod arap;
pub mod deform;
mod expansion;
pub mod gaussian;
pub mod gaussian_diagnostics;
pub mod gaussian_floater_cleanup;
pub mod gaussian_local_tint;
pub mod gaussian_ply;
mod gaussians;
pub mod glb;
pub mod mesh;
pub mod mesh_diagnostics;
pub mod obj;
#[cfg(unix)]
pub mod output;
pub mod ply;
pub mod proxy;
pub mod rbf;
pub mod selection;
pub mod soft_clip;
pub mod spz;
pub mod weight_field;

pub use energon_core::StorageError;
use energon_core::{ActiveRows, Column, ObjectTable};

pub use energon_core::idempotency::{CanonicalPlan, Interrupt, Status};
pub use energon_core::transaction::{
    Direction, Editor, Failure, Fault, Metadata, Options, Outcome, Root, Step, TxId,
};
pub use energon_core::{
    Axis, AxisConvention, CANONICAL_FORWARD, CANONICAL_HANDEDNESS, CANONICAL_UNIT, CANONICAL_UP,
    ContractError, ContractStage, FrameMetadata, Handedness, LengthUnit, Mat3, Mat4, Object,
    SignedAxis, Snapshot, SourceTransform, coord, error,
};
pub use gaussian::{
    GaussianSample, LogScale, OpacityLogit, QUATERNION_MIN_NORM, QuaternionWxyz, SH_C0,
    SH0_REST_PER_CHANNEL, SH1_REST_PER_CHANNEL, SH2_REST_PER_CHANNEL, SH3_REST_PER_CHANNEL,
    SH3_REST_TOTAL_RGB, ShDegree, ShRotation, dc_from_linear_base_color, eval_sh_basis,
    eval_sh_channel, eval_sh_raw_channel, eval_sh_rgb, linear_base_color_from_dc, logit, sigmoid,
};
pub use gaussian_floater_cleanup::{
    FloaterCleanupConfig, FloaterCommit, FloaterError, FloaterPreview, FloaterRowClass,
    FloaterStatistics, commit_floating_cleanup, preview_floating_cleanup,
    preview_floating_cleanup_at,
};
pub use gaussian_local_tint::{
    LocalTintCommit, LocalTintConfig, LocalTintEdit, LocalTintError, LocalTintPreview,
    LocalTintStats, commit_local_tint, preview_local_tint,
};
pub use gaussian_ply::{
    GaussianPlyDocument, GaussianPlyExportOptions, GaussianPlyImportOptions, GaussianPlyIoError,
    GaussianPlyWriteSummary, MAX_PLY_HEADER_BYTES, STREAM_READ_BUFFER_MAX_BYTES, WorldCropError,
    format_ply_frame_comments, parse_ply_frame_comments, read_gaussian_ply_bytes,
    read_gaussian_ply_path, read_gaussian_ply_reader, write_gaussian_ply_bytes,
    write_gaussian_ply_document_bytes, write_gaussian_ply_document_path,
    write_gaussian_ply_document_writer, write_gaussian_ply_path, write_gaussian_ply_writer,
};
pub use gaussians::{GaussianColumns, Gaussians};
pub use glb::{
    GlbIoError, read_mesh_glb_bytes, read_mesh_glb_reader, write_mesh_glb_bytes,
    write_mesh_glb_writer,
};
pub use mesh::features::{
    ConstraintBits, FeatureChain, FeatureComponent, FeatureEdge, FeatureGraph,
    FeatureGraphBuildOptions, FeatureGraphBuilder, FeatureGraphError, FeatureKind, FeatureNode,
    FeatureRelation, Hash256, MeshUserMark, Revision, StableId, UserMark,
};
pub use mesh::quad::{
    AbortReceipt, AssetRevision, BoundaryEdge, CommitReceipt, DefaultTriangleQuadSelector,
    ExportSchema, GlbDiagonalPolicy, HalfEdge, MeshAsset, MeshAssetHistory, MeshAssetTxn,
    MeshGeometry, QuadAdjacency, QuadAttributes, QuadExportMetadata, QuadFace, QuadLineage,
    QuadMesh, QuadQuality, QuadSelection, QuadSelectionError, QuadTopology, QualityExportSummary,
    RejectedTriangle, RejectionReason, Scalar2, Scalar3, SourceFormat, TopologyError,
    TransactionDelta, TriangleQuadSelector, TxError, VertexId,
};
pub use mesh::quality::{
    BudgetMeasure, BudgetReason, BudgetReceipt, CompareOp, MetricBounds, MetricState, MetricUnit,
    MetricValue, QUALITY_ASSERT_FAILED, QualityAssert, QualityCertificate, QualityError,
    QualityReason, QualityState, ResourceState, Threshold,
};
pub use mesh::reference::{
    BvhParameters, BvhQueryStats, DeviationQuery, DeviationStatistics, FeatureDeviation,
    FrozenReference, FrozenReferenceOptions, NormalConsistency, Projection, ProjectionQuery,
    ReferenceError, SamplingStrategy, SelfIntersectionQuery, SelfIntersectionReport, Tolerance,
};
pub use mesh::remesh::metric::{
    CurvatureMetricField, CurvatureMetricOptions, CurvatureSample, FieldStatistics, Metric2,
    MetricCertificate, MetricConfig, MetricError, MetricFace, MetricField, MetricQuery,
    MetricTensor, MetricVertex, SpdMetric,
};
pub use mesh::remesh::{
    CandidateKey, EdgeColoringInterface, MetricRemeshOptions, OperationCandidate, OperationKind,
    canonical_candidates, remesh_with_field, remesh_with_metric,
};
pub use mesh::{
    Material, MaterialLibrary, Mesh, MeshColumns, MeshNode, MeshNodes, NO_MATERIAL, TextureRef,
    WeldBlock, WeldIndex, clip as mesh_clip, remesh as mesh_remesh, repair as mesh_repair,
    simplify as mesh_simplify,
};
pub use obj::{
    MeshObjError, ObjNames, ObjProblem, read_mesh_obj_bytes, read_mesh_obj_reader,
    write_mesh_obj_bytes, write_mesh_obj_writer,
};
pub use ply::mesh_io::{
    MeshPlyError, read_mesh_ply_bytes, read_mesh_ply_reader, write_mesh_ply_bytes,
    write_mesh_ply_writer,
};
pub use ply::{
    FrameRequirement, ObjValidationSummary, PlyAssetKind, PlyElement, PlyFormat, PlyHeader,
    PlyProperty, PlyScalarType, PlyShPolicy, PlyValidationSummary, classify_ply_header,
    parse_ply_header, validate_header_uniqueness, validate_obj_indices, validate_ply_bytes,
};
pub use soft_clip::{
    SoftClipClass, SoftClipError, SoftClipExternalRelation, SoftClipHistory, SoftClipParams,
    SoftClipPlan, SoftClipReport, SoftClipRow,
};
pub use spz::{
    SPZ_COLOR_SCALE, SPZ_FRACTIONAL_BITS, SPZ_MAGIC, SPZ_MAX_POINTS, SPZ_VERSION, SpzError,
    SpzHeader, SpzWriteSummary, read_spz_bytes, read_spz_header, read_spz_path, read_spz_reader,
    write_spz_bytes, write_spz_path, write_spz_writer,
};

pub type Scene = ObjectTable<Mesh, Gaussians>;
pub type SceneSnapshot = Snapshot<Scene>;
pub type SceneStore = energon_core::transaction::Store<Mesh, Gaussians>;

/// Fixed-topology scalar targets. Position addresses a vertex or a splat center.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Position(Axis),
    /// Log standard deviation for one Gaussian axis.
    LogScale(Axis),
    /// Zeroth-order spherical-harmonic coefficient for one RGB channel.
    ShDc(Axis),
    OpacityLogit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    Storage(energon_core::StorageError),
    TooManyRows,
    LengthMismatch,
    InvalidTriangle,
    InvalidVertexColor,
    InvalidShDegree,
    InvalidShCount,
}

fn row_count(len: usize) -> Result<u32, LayoutError> {
    len.try_into().map_err(|_| LayoutError::TooManyRows)
}

fn validate_lengths<'a>(
    columns: impl IntoIterator<Item = &'a Column<f32>>,
    len: usize,
) -> Result<(), LayoutError> {
    if columns.into_iter().any(|c| c.len() != len) {
        return Err(LayoutError::LengthMismatch);
    }
    Ok(())
}

// Constructors check that every component covers exactly the same rows.
fn set_components<const N: usize>(
    active: &ActiveRows,
    columns: &mut [Column<f32>; N],
    row: u32,
    values: [f32; N],
) -> Result<(), StorageError> {
    active.require_active(row)?;
    for (column, value) in columns.iter_mut().zip(values) {
        column.set(row as usize, value)?;
    }
    Ok(())
}

fn xyz(
    active: &ActiveRows,
    columns: &[Column<f32>; 3],
    row: u32,
) -> Result<[f32; 3], StorageError> {
    active.require_active(row)?;
    let row = row as usize;
    Ok([
        columns[0].get(row)?,
        columns[1].get(row)?,
        columns[2].get(row)?,
    ])
}

/// Compact interleaved input used by the standalone startup probes.
pub type DisplaySnapshot<'a> = Snapshot<DisplayColumns<'a>>;

#[derive(Default)]
pub struct DisplayColumns<'a> {
    pub mesh_positions: &'a [[f32; 3]],
    pub gs_centers: &'a [[f32; 3]],
}

impl DisplayColumns<'_> {
    pub fn counts(&self) -> (usize, usize) {
        (self.mesh_positions.len(), self.gs_centers.len())
    }
}

impl From<energon_core::StorageError> for LayoutError {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Storage(error)
    }
}

/// Resolve a triangle's three fallible reads without losing the first error.
fn try_three<T, U, E>(
    [a, b, c]: [T; 3],
    mut read: impl FnMut(T) -> Result<U, E>,
) -> Result<[U; 3], E> {
    Ok([read(a)?, read(b)?, read(c)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_mesh_and_gaussians_separately() {
        let columns = DisplayColumns {
            mesh_positions: &[[0.0; 3]; 3],
            gs_centers: &[[1.0; 3]],
        };
        assert_eq!(columns.counts(), (3, 1));
    }
}
