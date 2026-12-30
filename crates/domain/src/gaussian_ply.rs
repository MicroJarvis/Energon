//! Streaming-safe bidirectional binary little-endian 3DGS PLY import and export.
//!
//! Enforces Energon's M0-C1 coordinate, unit, SH planar RGB, and refuse-to-guess contracts while
//! streaming directly into and out of B1's 16 KiB paged columnar [`Gaussians`] storage.

use crate::gaussian::{LogScale, QuaternionWxyz, SH3_REST_TOTAL_RGB, ShDegree, ShRotation};
use crate::gaussians::{GaussianColumns, Gaussians, ImportedCenters};
use crate::ply::{
    FrameRequirement, PlyAssetKind, PlyElement, PlyHeader, PlyProperty, PlyScalarType, PlyShPolicy,
    classify_ply_header, parse_ply_header,
};
use energon_core::coord::{
    CANONICAL_UP, FrameMetadata, LengthUnit, Mat3, Mat4, SignedAxis, SourceTransform, cross3, dot3,
    normalize3,
};
use energon_core::error::ContractError;
use energon_core::{Column, PAGE_LEN, StorageError};
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;

/// Maximum PLY header byte budget accepted when reading from a stream (1 MiB).
pub const MAX_PLY_HEADER_BYTES: usize = 1024 * 1024;

/// Maximum per-chunk read/write buffer size when streaming binary PLY payloads (64 KiB).
/// Even single rows wider than 64 KiB are streamed in chunks strictly bounded by this limit.
pub const STREAM_READ_BUFFER_MAX_BYTES: usize = 64 * 1024;

/// Pairwise relative singular-value tolerance used to detect 2-fold or 3-fold degenerate
/// eigenspaces during general affine (shear) SVD frame alignment.
const SVD_DEGENERACY_REL_TOL: f64 = 1e-6;

const ENERGON_COMMENT_PREFIX: &str = "comment energon.";
const ENERGON_FRAME_VERSION: &str = "energon.frame.v1";

/// Error returned by streaming or filesystem 3DGS PLY I/O operations.
#[derive(Debug)]
pub enum GaussianPlyIoError {
    /// Deterministic domain/format/coordinate contract violation.
    Contract(ContractError),
    /// Underlying OS or stream I/O failure.
    Io(io::Error),
}

impl GaussianPlyIoError {
    pub fn contract_error(&self) -> Option<&ContractError> {
        match self {
            Self::Contract(err) => Some(err),
            Self::Io(_) => None,
        }
    }

    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Contract(_) => None,
            Self::Io(err) => Some(err),
        }
    }
}

impl fmt::Display for GaussianPlyIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contract(err) => write!(f, "{err}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl std::error::Error for GaussianPlyIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Contract(err) => Some(err),
            Self::Io(err) => Some(err),
        }
    }
}

impl From<ContractError> for GaussianPlyIoError {
    fn from(err: ContractError) -> Self {
        Self::Contract(err)
    }
}

impl From<io::Error> for GaussianPlyIoError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Options controlling 3DGS PLY import validation and coordinate transformation.
#[derive(Debug, Clone, PartialEq)]
pub struct GaussianPlyImportOptions {
    /// Optional explicit frame metadata overriding header comments (e.g. from manifest/caller).
    /// When `None`, frame metadata is parsed from `comment energon.*` header lines if present.
    pub frame: Option<FrameMetadata>,
    /// Required frame completeness (default: [`FrameRequirement::WorldSpaceOperation`]).
    pub requirement: FrameRequirement,
    /// Policy controlling accepted complete SH degrees (default: [`PlyShPolicy::M0Strict`]).
    pub sh_policy: PlyShPolicy,
}

impl Default for GaussianPlyImportOptions {
    fn default() -> Self {
        Self {
            frame: None,
            requirement: FrameRequirement::WorldSpaceOperation,
            sh_policy: PlyShPolicy::M0Strict,
        }
    }
}

impl GaussianPlyImportOptions {
    pub fn with_frame(mut self, frame: FrameMetadata) -> Self {
        self.frame = Some(frame);
        self
    }

    pub fn with_requirement(mut self, requirement: FrameRequirement) -> Self {
        self.requirement = requirement;
        self
    }

    pub fn with_sh_policy(mut self, sh_policy: PlyShPolicy) -> Self {
        self.sh_policy = sh_policy;
        self
    }
}

/// Options controlling 3DGS PLY export format, SH policy, and self-describing comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GaussianPlyExportOptions {
    /// Policy controlling permitted SH degrees on export (default: [`PlyShPolicy::M0Strict`]).
    pub sh_policy: PlyShPolicy,
    /// Emit `comment energon.*` lines encoding unit, up axis, forward/inverse transform, and
    /// `origin_shift` so independent re-import recovers the exact frame without guessing.
    pub emit_frame_comments: bool,
}

impl Default for GaussianPlyExportOptions {
    fn default() -> Self {
        Self {
            sh_policy: PlyShPolicy::M0Strict,
            emit_frame_comments: true,
        }
    }
}

impl GaussianPlyExportOptions {
    pub fn with_sh_policy(mut self, sh_policy: PlyShPolicy) -> Self {
        self.sh_policy = sh_policy;
        self
    }

    pub fn with_frame_comments(mut self, emit: bool) -> Self {
        self.emit_frame_comments = emit;
        self
    }
}

#[inline]
fn canonical_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0_f32.to_bits()
    } else {
        v.to_bits()
    }
}

/// Preserve source scale and orientation across non-identity linear transforms.
/// Even a similarity can lose bits when rounding canonical log scales to f32.
#[derive(Clone)]
struct AffineSourceCache {
    source_linear: Mat3,
    src_log_scales: Vec<[f32; 3]>,
    src_rotations_wxyz: Vec<[f32; 4]>,
    can_log_scales: Vec<[f32; 3]>,
    can_rotations_wxyz: Vec<[f32; 4]>,
}

impl AffineSourceCache {
    fn new(source_linear: Mat3) -> Self {
        Self {
            source_linear,
            src_log_scales: Vec::new(),
            src_rotations_wxyz: Vec::new(),
            can_log_scales: Vec::new(),
            can_rotations_wxyz: Vec::new(),
        }
    }

    fn push(
        &mut self,
        src_log_scale: [f32; 3],
        src_rot_wxyz: [f32; 4],
        can_log_scale: [f32; 3],
        can_rot_wxyz: [f32; 4],
    ) {
        self.src_log_scales.push(src_log_scale);
        self.src_rotations_wxyz.push(src_rot_wxyz);
        self.can_log_scales.push(can_log_scale);
        self.can_rotations_wxyz.push(can_rot_wxyz);
    }

    fn unedited_source_geometry(
        &self,
        row_idx: usize,
        can_log_scale: [f32; 3],
        can_rot_wxyz: [f32; 4],
    ) -> Option<([f32; 3], [f32; 4])> {
        let cached_scale = *self.can_log_scales.get(row_idx)?;
        let cached_rot = *self.can_rotations_wxyz.get(row_idx)?;
        let scale_match = cached_scale
            .iter()
            .zip(can_log_scale)
            .all(|(&a, b)| canonical_f32_bits(a) == canonical_f32_bits(b));
        let rot_same_sign = cached_rot
            .iter()
            .zip(can_rot_wxyz)
            .all(|(&a, b)| canonical_f32_bits(a) == canonical_f32_bits(b));
        let rot_neg_sign = cached_rot
            .iter()
            .zip(can_rot_wxyz)
            .all(|(&a, b)| canonical_f32_bits(a) == canonical_f32_bits(-b));
        if scale_match && (rot_same_sign || rot_neg_sign) {
            Some((
                self.src_log_scales[row_idx],
                self.src_rotations_wxyz[row_idx],
            ))
        } else {
            None
        }
    }
}

/// Created once per successful import, even for identity frames. The
/// document and every descendant scene object share this exact allocation.
pub(crate) struct GaussianImport {
    frame: FrameMetadata,
    pub(crate) transform: Option<SourceTransform>,
    pub(crate) header: PlyHeader,
    pub(crate) diagonal_m: f64,
    affine_source_cache: Option<AffineSourceCache>,
}

/// Imported 3DGS PLY document holding canonical columnar [`Gaussians`] storage alongside its
/// preserved source [`FrameMetadata`], validated [`SourceTransform`] (when available), and
/// parsed [`PlyHeader`]. Cloning preserves the immutable import identity.
/// Crop and document export reject reassigned metadata or foreign rows.
#[derive(Clone)]
pub struct GaussianPlyDocument {
    pub gaussians: Gaussians,
    pub frame: FrameMetadata,
    pub source_transform: Option<SourceTransform>,
    pub header: PlyHeader,
    import: Arc<GaussianImport>,
}

impl fmt::Debug for GaussianPlyDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GaussianPlyDocument")
            .field("active_count", &self.active_count())
            .field("total_rows", &self.gaussians.columns().opacity_logits.len())
            .field("sh_degree", &self.sh_degree())
            .field("frame", &self.frame)
            .field("source_transform", &self.source_transform)
            .field("header", &self.header)
            .finish()
    }
}

impl GaussianPlyDocument {
    pub(crate) fn diagonal_m(&self) -> f64 {
        self.import.diagonal_m
    }

    // Public document fields are retained for C4 callers. Never treat even a
    // self-consistent replacement frame or header as proof of provenance.
    pub(crate) fn import_for(&self, rows: &Gaussians) -> Option<&GaussianImport> {
        let tx = self.import.transform.as_ref();
        let belongs = |g: &Gaussians| {
            g.import
                .as_ref()
                .is_some_and(|i| Arc::ptr_eq(i, &self.import))
                && g.origin_shift() == tx.map(SourceTransform::origin_shift)
                && g.imported_centers
                    .as_ref()
                    .is_none_or(|c| Some(&c.transform) == tx)
        };
        (belongs(rows)
            && belongs(&self.gaussians)
            && self.frame == self.import.frame
            && self.source_transform == self.import.transform
            && self.header == self.import.header)
            .then_some(&self.import)
    }

    /// Keep live Gaussian centres inside a closed world-space box in metres.
    /// Returns the count removed. Export with [`write_gaussian_ply_document_writer`]
    /// to preserve the source frame and original row correspondence.
    pub fn crop_world_box(
        &mut self,
        min_m: [f64; 3],
        max_m: [f64; 3],
    ) -> Result<usize, WorldCropError> {
        let tx = self
            .frame
            .require_source_transform("world_crop")
            .map_err(WorldCropError::Frame)?;
        if self.source_transform() != Some(&tx) || self.import_for(&self.gaussians).is_none() {
            return Err(WorldCropError::InconsistentFrame);
        }
        self.gaussians
            .crop_world_box(min_m, max_m)
            .map_err(WorldCropError::Selection)
    }

    /// Complete SH degree of the stored Gaussians.
    pub fn sh_degree(&self) -> ShDegree {
        ShDegree::from_rest_total_rgb(self.gaussians.columns().sh_rest.len())
            .expect("imported Gaussians have validated SH layout")
    }

    /// Number of currently active (non-deleted) Gaussian rows.
    pub fn active_count(&self) -> Result<usize, StorageError> {
        self.gaussians.active_count()
    }

    /// Canonical world metres, before local f32 rounding on unedited axes.
    pub fn world_center(&self, row: u32) -> Result<[f64; 3], StorageError> {
        let (point, shift) = self.gaussians.world_parts(row)?;
        Ok(std::array::from_fn(|i| point[i] + shift[i]))
    }

    /// Validated source-to-canonical transform if present.
    pub fn source_transform(&self) -> Option<&SourceTransform> {
        self.source_transform.as_ref()
    }

    /// Require a complete validated [`SourceTransform`] for world-space operations or export.
    pub fn require_source_transform(
        &self,
        operation: &'static str,
    ) -> Result<SourceTransform, ContractError> {
        let import =
            self.import_for(&self.gaussians)
                .ok_or_else(|| ContractError::MalformedHeader {
                    detail: "Gaussian document no longer matches its import".into(),
                })?;
        if let Some(tx) = &import.transform {
            return Ok(tx.clone());
        }
        import.frame.require_source_transform(operation)
    }
}

/// A missing or inconsistent import frame cannot authorize a world-space crop.
#[derive(Debug, Clone, PartialEq)]
pub enum WorldCropError {
    Frame(ContractError),
    InconsistentFrame,
    Selection(crate::selection::SelectionError),
}

/// Summary returned when exporting a 3DGS PLY asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GaussianPlyWriteSummary {
    pub vertex_count: usize,
    pub sh_degree: ShDegree,
    pub bytes_written: usize,
}

/// Format self-describing Energon PLY header comment lines for a [`SourceTransform`].
pub fn format_ply_frame_comments(tx: &SourceTransform) -> String {
    let mut out = String::with_capacity(512);
    out.push_str("comment ");
    out.push_str(ENERGON_FRAME_VERSION);
    out.push('\n');
    out.push_str("comment energon.unit ");
    out.push_str(tx.unit().as_str());
    out.push('\n');
    out.push_str("comment energon.up ");
    out.push_str(tx.source_up().as_str());
    out.push('\n');

    out.push_str("comment energon.source_to_canonical");
    write_mat4_tokens(&mut out, &tx.source_to_canonical());
    out.push('\n');

    out.push_str("comment energon.canonical_to_source");
    write_mat4_tokens(&mut out, &tx.canonical_to_source());
    out.push('\n');

    out.push_str("comment energon.origin_shift");
    for v in tx.origin_shift() {
        out.push(' ');
        push_clean_f64(&mut out, v);
    }
    out.push('\n');
    out
}

/// Parse Energon `comment energon.*` frame metadata lines from a PLY header slice.
///
/// Ordinary non-Energon comments are ignored. If no Energon frame comments are present, returns
/// an empty [`FrameMetadata`] with `unit: None`, `source_up: None`, and `source_to_canonical: None`
/// (refusing to guess). Malformed or duplicate `comment energon.*` lines are rejected strictly.
pub fn parse_ply_frame_comments(header_bytes: &[u8]) -> Result<FrameMetadata, ContractError> {
    parse_ply_frame_comments_with_flags(header_bytes).map(|(frame, _)| frame)
}

fn parse_ply_frame_comments_with_flags(
    header_bytes: &[u8],
) -> Result<(FrameMetadata, bool), ContractError> {
    let header_str =
        std::str::from_utf8(header_bytes).map_err(|_| ContractError::MalformedHeader {
            detail: "PLY header is not valid ASCII/UTF-8".to_string(),
        })?;

    let mut seen_version = false;
    let mut unit: Option<LengthUnit> = None;
    let mut source_up: Option<SignedAxis> = None;
    let mut source_to_canonical: Option<Mat4> = None;
    let mut canonical_to_source: Option<Mat4> = None;
    let mut origin_shift: Option<[f64; 3]> = None;

    for raw_line in header_str.lines() {
        let line = raw_line.trim();
        if line == "end_header" {
            break;
        }
        if !line.starts_with(ENERGON_COMMENT_PREFIX) {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        match tokens.as_slice() {
            ["comment", tag] if *tag == ENERGON_FRAME_VERSION => {
                if seen_version {
                    return Err(ContractError::MalformedHeader {
                        detail: "duplicate energon.frame.v1 comment".to_string(),
                    });
                }
                seen_version = true;
            }
            ["comment", "energon.unit", u] => {
                if unit.is_some() {
                    return Err(ContractError::MalformedHeader {
                        detail: "duplicate energon.unit comment".to_string(),
                    });
                }
                unit = Some(LengthUnit::from_str_strict(u)?);
            }
            ["comment", "energon.up", axis] => {
                if source_up.is_some() {
                    return Err(ContractError::MalformedHeader {
                        detail: "duplicate energon.up comment".to_string(),
                    });
                }
                source_up = Some(SignedAxis::from_str_strict(axis)?);
            }
            ["comment", "energon.source_to_canonical", rest @ ..] => {
                if source_to_canonical.is_some() {
                    return Err(ContractError::MalformedHeader {
                        detail: "duplicate energon.source_to_canonical comment".to_string(),
                    });
                }
                source_to_canonical = Some(parse_mat4_tokens(rest, "source_to_canonical")?);
            }
            ["comment", "energon.canonical_to_source", rest @ ..] => {
                if canonical_to_source.is_some() {
                    return Err(ContractError::MalformedHeader {
                        detail: "duplicate energon.canonical_to_source comment".to_string(),
                    });
                }
                canonical_to_source = Some(parse_mat4_tokens(rest, "canonical_to_source")?);
            }
            ["comment", "energon.origin_shift", x, y, z] => {
                if origin_shift.is_some() {
                    return Err(ContractError::MalformedHeader {
                        detail: "duplicate energon.origin_shift comment".to_string(),
                    });
                }
                origin_shift = Some([
                    parse_finite_f64(x, "origin_shift")?,
                    parse_finite_f64(y, "origin_shift")?,
                    parse_finite_f64(z, "origin_shift")?,
                ]);
            }
            _ => {
                return Err(ContractError::MalformedHeader {
                    detail: format!("malformed Energon frame comment `{line}`"),
                });
            }
        }
    }

    if canonical_to_source.is_some() && source_to_canonical.is_none() {
        return Err(ContractError::MalformedHeader {
            detail: "energon.canonical_to_source requires energon.source_to_canonical".to_string(),
        });
    }

    let origin_shift_explicit = origin_shift.is_some();
    Ok((
        FrameMetadata {
            unit,
            source_up,
            source_to_canonical,
            canonical_to_source,
            origin_shift: origin_shift.unwrap_or([0.0; 3]),
        },
        origin_shift_explicit,
    ))
}

/// Import a binary little-endian 3DGS PLY from an in-memory byte slice.
pub fn read_gaussian_ply_bytes(
    bytes: &[u8],
    options: &GaussianPlyImportOptions,
) -> Result<GaussianPlyDocument, ContractError> {
    let header = parse_ply_header(bytes)?;
    let (header_frame, header_origin_explicit) =
        parse_ply_frame_comments_with_flags(&bytes[..header.payload_offset])?;
    let payload = &bytes[header.payload_offset..];

    let mut plan =
        prepare_gaussian_import(&header, &header_frame, header_origin_explicit, options)?;
    if payload.len() != plan.expected_bytes {
        return Err(ContractError::TruncatedPayload {
            expected_bytes: plan.expected_bytes,
            actual_bytes: payload.len(),
        });
    }

    let mut builder = if plan.frame_resolution.is_ok() {
        Some(ColumnBatchBuilder::new(&plan))
    } else {
        None
    };
    let mut affine_cache = init_affine_source_cache(&plan);

    let mut scratch = RecordScratch::default();
    let mut anchored_origin_shift: Option<[f64; 3]> = None;
    for idx in 0..plan.vertex_count {
        let base = idx * plan.layout.stride;
        let record_bytes = &payload[base..base + plan.layout.stride];
        process_gaussian_record(
            record_bytes,
            idx,
            &plan.layout,
            plan.sh_degree,
            plan.transform.as_mut(),
            plan.auto_anchor_origin,
            &mut anchored_origin_shift,
            builder.as_mut(),
            affine_cache.as_mut(),
            &mut scratch,
        )?;
    }

    finalize_imported_document(plan, anchored_origin_shift, builder, affine_cache, header)
}

/// Import a binary little-endian 3DGS PLY from an arbitrary streaming [`Read`] source.
///
/// Header size and read chunks are strictly bounded (at most [`STREAM_READ_BUFFER_MAX_BYTES`] =
/// 64 KiB, even for single rows wider than 64 KiB) so crafted headers claiming huge vertex counts
/// or wide rows on short streams fail deterministically with [`ContractError::TruncatedPayload`]
/// or [`ContractError::MalformedHeader`] without OOM.
pub fn read_gaussian_ply_reader<R: Read>(
    reader: R,
    options: &GaussianPlyImportOptions,
) -> Result<GaussianPlyDocument, GaussianPlyIoError> {
    let mut buf_reader = BufReader::with_capacity(8 * 1024, reader);
    let header_bytes = read_ply_header_bytes_streaming(&mut buf_reader)?;
    let header = parse_ply_header(&header_bytes)?;
    let (header_frame, header_origin_explicit) =
        parse_ply_frame_comments_with_flags(&header_bytes)?;

    let mut plan =
        prepare_gaussian_import(&header, &header_frame, header_origin_explicit, options)?;

    let mut builder = if plan.frame_resolution.is_ok() {
        Some(ColumnBatchBuilder::new(&plan))
    } else {
        None
    };
    let mut affine_cache = init_affine_source_cache(&plan);

    let stride = plan.layout.stride;
    let mut scratch = RecordScratch::default();
    let mut anchored_origin_shift: Option<[f64; 3]> = None;

    if stride <= STREAM_READ_BUFFER_MAX_BYTES {
        let max_chunk_rows = (STREAM_READ_BUFFER_MAX_BYTES / stride.max(1)).clamp(1, PAGE_LEN);
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut rows_read = 0usize;
        let mut bytes_read = 0usize;

        while rows_read < plan.vertex_count {
            let chunk_rows = (plan.vertex_count - rows_read).min(max_chunk_rows);
            let chunk_bytes = chunk_rows * stride;
            raw_buf.resize(chunk_bytes, 0);

            let filled = read_exact_or_eof(&mut buf_reader, &mut raw_buf)?;
            if filled < chunk_bytes {
                return Err(GaussianPlyIoError::Contract(
                    ContractError::TruncatedPayload {
                        expected_bytes: plan.expected_bytes,
                        actual_bytes: bytes_read.saturating_add(filled),
                    },
                ));
            }
            bytes_read += filled;

            for local_i in 0..chunk_rows {
                let base = local_i * stride;
                let record_bytes = &raw_buf[base..base + stride];
                process_gaussian_record(
                    record_bytes,
                    rows_read + local_i,
                    &plan.layout,
                    plan.sh_degree,
                    plan.transform.as_mut(),
                    plan.auto_anchor_origin,
                    &mut anchored_origin_shift,
                    builder.as_mut(),
                    affine_cache.as_mut(),
                    &mut scratch,
                )?;
            }
            rows_read += chunk_rows;
        }
    } else {
        let vertex = header.element("vertex").expect("validated vertex element");
        let wide_specs = build_wide_prop_specs(vertex, plan.sh_degree)?;
        let mut chunk_buf = vec![0u8; STREAM_READ_BUFFER_MAX_BYTES];
        let mut bytes_read = 0usize;

        for idx in 0..plan.vertex_count {
            let values = read_wide_gaussian_row_streaming(
                &mut buf_reader,
                &wide_specs,
                stride,
                idx,
                plan.expected_bytes,
                &mut bytes_read,
                &mut chunk_buf,
                &mut scratch,
            )?;
            commit_gaussian_values(
                values,
                idx,
                plan.sh_degree,
                plan.transform.as_mut(),
                plan.auto_anchor_origin,
                &mut anchored_origin_shift,
                builder.as_mut(),
                affine_cache.as_mut(),
                &mut scratch,
            )?;
        }
    }

    // Deterministically reject trailing unexpected bytes past the declared vertex payload.
    let mut trailing = [0u8; 64];
    let extra = read_some_retry(&mut buf_reader, &mut trailing)?;
    if extra > 0 {
        return Err(GaussianPlyIoError::Contract(
            ContractError::TruncatedPayload {
                expected_bytes: plan.expected_bytes,
                actual_bytes: plan.expected_bytes.saturating_add(extra),
            },
        ));
    }

    Ok(finalize_imported_document(
        plan,
        anchored_origin_shift,
        builder,
        affine_cache,
        header,
    )?)
}

/// Import a binary little-endian 3DGS PLY from a filesystem path.
pub fn read_gaussian_ply_path(
    path: &Path,
    options: &GaussianPlyImportOptions,
) -> Result<GaussianPlyDocument, GaussianPlyIoError> {
    let file = File::open(path)?;
    read_gaussian_ply_reader(file, options)
}

fn source_geometry<'a>(g: &'a Gaussians, tx: &SourceTransform) -> Option<&'a AffineSourceCache> {
    g.import
        .as_ref()?
        .affine_source_cache
        .as_ref()
        .filter(|cache| cache.source_linear == tx.linear())
}

/// Export active rows of [`Gaussians`] to an in-memory binary little-endian PLY byte buffer,
/// transforming from shifted canonical space back into the source frame of `source_transform`.
pub fn write_gaussian_ply_bytes(
    gaussians: &Gaussians,
    source_transform: &SourceTransform,
    options: &GaussianPlyExportOptions,
) -> Result<Vec<u8>, ContractError> {
    write_gaussian_ply_bytes_with_cache(
        gaussians,
        source_transform,
        options,
        source_geometry(gaussians, source_transform),
    )
}

fn write_gaussian_ply_bytes_with_cache(
    gaussians: &Gaussians,
    source_transform: &SourceTransform,
    options: &GaussianPlyExportOptions,
    affine_cache: Option<&AffineSourceCache>,
) -> Result<Vec<u8>, ContractError> {
    let plan = build_gaussian_export_plan(gaussians, source_transform, options)?;
    let header_str = build_export_header(
        plan.active_count,
        plan.sh_degree,
        source_transform,
        options.emit_frame_comments,
    );
    let payload_bytes = plan
        .active_count
        .checked_mul(plan.record_stride)
        .ok_or_else(|| ContractError::MalformedHeader {
            detail: "exported PLY payload byte size overflow".to_string(),
        })?;
    let total_bytes = header_str.len().checked_add(payload_bytes).ok_or_else(|| {
        ContractError::MalformedHeader {
            detail: "exported PLY total byte size overflow".to_string(),
        }
    })?;

    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(header_str.as_bytes());
    emit_active_gaussian_records(gaussians, &plan, affine_cache, |record_bytes| {
        out.extend_from_slice(record_bytes);
        Ok::<(), ContractError>(())
    })?;
    Ok(out)
}

/// Export active rows of [`Gaussians`] to a streaming [`Write`] sink.
///
/// All active rows are validated before a single byte is written to `writer`.
pub fn write_gaussian_ply_writer<W: Write>(
    writer: W,
    gaussians: &Gaussians,
    source_transform: &SourceTransform,
    options: &GaussianPlyExportOptions,
) -> Result<GaussianPlyWriteSummary, GaussianPlyIoError> {
    write_gaussian_ply_writer_with_cache(
        writer,
        gaussians,
        source_transform,
        options,
        source_geometry(gaussians, source_transform),
    )
}

fn write_gaussian_ply_writer_with_cache<W: Write>(
    writer: W,
    gaussians: &Gaussians,
    source_transform: &SourceTransform,
    options: &GaussianPlyExportOptions,
    affine_cache: Option<&AffineSourceCache>,
) -> Result<GaussianPlyWriteSummary, GaussianPlyIoError> {
    let plan = build_gaussian_export_plan(gaussians, source_transform, options)?;
    validate_active_gaussian_records(gaussians, &plan, affine_cache)?;
    let header_str = build_export_header(
        plan.active_count,
        plan.sh_degree,
        source_transform,
        options.emit_frame_comments,
    );
    let payload_bytes = plan
        .active_count
        .checked_mul(plan.record_stride)
        .ok_or_else(|| ContractError::MalformedHeader {
            detail: "exported PLY payload byte size overflow".to_string(),
        })?;
    let total_bytes = header_str.len().checked_add(payload_bytes).ok_or_else(|| {
        ContractError::MalformedHeader {
            detail: "exported PLY total byte size overflow".to_string(),
        }
    })?;

    let mut buf_writer = BufWriter::with_capacity(STREAM_READ_BUFFER_MAX_BYTES, writer);
    buf_writer.write_all(header_str.as_bytes())?;
    emit_active_gaussian_records(gaussians, &plan, affine_cache, |record_bytes| {
        buf_writer.write_all(record_bytes)?;
        Ok::<(), GaussianPlyIoError>(())
    })?;
    buf_writer.flush()?;

    Ok(GaussianPlyWriteSummary {
        vertex_count: plan.active_count,
        sh_degree: plan.sh_degree,
        bytes_written: total_bytes,
    })
}

/// Export active rows of [`Gaussians`] to a filesystem path.
///
/// Validates all active rows before creating or truncating `path`.
pub fn write_gaussian_ply_path(
    path: &Path,
    gaussians: &Gaussians,
    source_transform: &SourceTransform,
    options: &GaussianPlyExportOptions,
) -> Result<GaussianPlyWriteSummary, GaussianPlyIoError> {
    write_gaussian_ply_path_with_cache(
        path,
        gaussians,
        source_transform,
        options,
        source_geometry(gaussians, source_transform),
    )
}

fn write_gaussian_ply_path_with_cache(
    path: &Path,
    gaussians: &Gaussians,
    source_transform: &SourceTransform,
    options: &GaussianPlyExportOptions,
    affine_cache: Option<&AffineSourceCache>,
) -> Result<GaussianPlyWriteSummary, GaussianPlyIoError> {
    // Pre-validate before opening/truncating the destination file.
    let plan = build_gaussian_export_plan(gaussians, source_transform, options)?;
    validate_active_gaussian_records(gaussians, &plan, affine_cache)?;
    let header_str = build_export_header(
        plan.active_count,
        plan.sh_degree,
        source_transform,
        options.emit_frame_comments,
    );
    let payload_bytes = plan
        .active_count
        .checked_mul(plan.record_stride)
        .ok_or_else(|| ContractError::MalformedHeader {
            detail: "exported PLY payload byte size overflow".to_string(),
        })?;
    let total_bytes = header_str.len().checked_add(payload_bytes).ok_or_else(|| {
        ContractError::MalformedHeader {
            detail: "exported PLY total byte size overflow".to_string(),
        }
    })?;

    let file = File::create(path)?;
    let mut buf_writer = BufWriter::with_capacity(STREAM_READ_BUFFER_MAX_BYTES, file);
    buf_writer.write_all(header_str.as_bytes())?;
    emit_active_gaussian_records(gaussians, &plan, affine_cache, |record_bytes| {
        buf_writer.write_all(record_bytes)?;
        Ok::<(), GaussianPlyIoError>(())
    })?;
    buf_writer.flush()?;

    Ok(GaussianPlyWriteSummary {
        vertex_count: plan.active_count,
        sh_degree: plan.sh_degree,
        bytes_written: total_bytes,
    })
}

/// Export a [`GaussianPlyDocument`] back to an in-memory binary PLY using its preserved
/// [`SourceTransform`]. Rejects documents lacking an explicit unit or transform.
pub fn write_gaussian_ply_document_bytes(
    doc: &GaussianPlyDocument,
    options: &GaussianPlyExportOptions,
) -> Result<Vec<u8>, ContractError> {
    let tx = doc.require_source_transform("export_gaussian_ply")?;
    let cache = doc
        .import
        .affine_source_cache
        .as_ref()
        .filter(|c| c.source_linear == tx.linear());
    write_gaussian_ply_bytes_with_cache(&doc.gaussians, &tx, options, cache)
}

/// Export a [`GaussianPlyDocument`] back to a [`Write`] sink using its preserved
/// [`SourceTransform`].
pub fn write_gaussian_ply_document_writer<W: Write>(
    writer: W,
    doc: &GaussianPlyDocument,
    options: &GaussianPlyExportOptions,
) -> Result<GaussianPlyWriteSummary, GaussianPlyIoError> {
    let tx = doc.require_source_transform("export_gaussian_ply")?;
    let cache = doc
        .import
        .affine_source_cache
        .as_ref()
        .filter(|c| c.source_linear == tx.linear());
    write_gaussian_ply_writer_with_cache(writer, &doc.gaussians, &tx, options, cache)
}

/// Export a [`GaussianPlyDocument`] back to a filesystem path using its preserved
/// [`SourceTransform`].
pub fn write_gaussian_ply_document_path(
    path: &Path,
    doc: &GaussianPlyDocument,
    options: &GaussianPlyExportOptions,
) -> Result<GaussianPlyWriteSummary, GaussianPlyIoError> {
    let tx = doc.require_source_transform("export_gaussian_ply")?;
    let cache = doc
        .import
        .affine_source_cache
        .as_ref()
        .filter(|c| c.source_linear == tx.linear());
    write_gaussian_ply_path_with_cache(path, &doc.gaussians, &tx, options, cache)
}

// ---------------------------------------------------------------------------
// Internal import/export planning, streaming helpers, and transforms
// ---------------------------------------------------------------------------

struct GaussianRecordLayout {
    stride: usize,
    x: usize,
    y: usize,
    z: usize,
    f_dc: [usize; 3],
    f_rest: Vec<usize>,
    opacity: usize,
    scale: [usize; 3],
    rot: [usize; 4],
    float_checks: Vec<(usize, &'static str)>,
    double_checks: Vec<(usize, &'static str)>,
}

struct GaussianImportPlan {
    vertex_count: usize,
    expected_bytes: usize,
    sh_degree: ShDegree,
    layout: GaussianRecordLayout,
    frame_resolution: Result<(FrameMetadata, Option<SourceTransform>), ContractError>,
    transform: Option<PreparedGaussianTransform>,
    auto_anchor_origin: bool,
}

struct GaussianExportPlan {
    active_count: usize,
    sh_degree: ShDegree,
    record_stride: usize,
    transform: PreparedGaussianTransform,
    imported: Option<std::sync::Arc<ImportedCenters>>,
}

struct RecordScratch {
    rest_in: [f64; SH3_REST_TOTAL_RGB],
    rest_out: [f64; SH3_REST_TOTAL_RGB],
    rest_f32: [f32; SH3_REST_TOTAL_RGB],
}

impl Default for RecordScratch {
    fn default() -> Self {
        Self {
            rest_in: [0.0; SH3_REST_TOTAL_RGB],
            rest_out: [0.0; SH3_REST_TOTAL_RGB],
            rest_f32: [0.0; SH3_REST_TOTAL_RGB],
        }
    }
}

fn prepare_gaussian_import(
    header: &PlyHeader,
    header_frame: &FrameMetadata,
    header_origin_explicit: bool,
    options: &GaussianPlyImportOptions,
) -> Result<GaussianImportPlan, ContractError> {
    let vertex = header
        .element("vertex")
        .ok_or_else(|| ContractError::AmbiguousPlyKind {
            vertex_properties: Vec::new(),
            has_faces: header.element("face").is_some(),
        })?;

    let stride = vertex
        .fixed_stride()
        .ok_or_else(|| ContractError::MalformedHeader {
            detail: "vertex element must consist of fixed-size scalar properties".to_string(),
        })?;

    if u32::try_from(vertex.count).is_err() {
        return Err(ContractError::MalformedHeader {
            detail: format!("vertex count {} exceeds u32::MAX", vertex.count),
        });
    }

    let expected_bytes =
        vertex
            .count
            .checked_mul(stride)
            .ok_or_else(|| ContractError::MalformedHeader {
                detail: "vertex payload byte size overflow".to_string(),
            })?;

    let kind = classify_ply_header(header, options.sh_policy)?;
    let sh_degree = match kind {
        PlyAssetKind::Gaussian { sh_degree } => sh_degree,
        PlyAssetKind::Mesh => {
            return Err(ContractError::AmbiguousPlyKind {
                vertex_properties: vertex
                    .properties
                    .iter()
                    .map(|p| p.name().to_string())
                    .collect(),
                has_faces: true,
            });
        }
    };

    for elem in &header.elements {
        if elem.name != "vertex" {
            return Err(ContractError::MalformedHeader {
                detail: format!("unsupported non-vertex element `{}` in 3DGS PLY", elem.name),
            });
        }
    }

    let layout = build_record_layout(vertex, stride, sh_degree)?;

    let (effective_frame, origin_shift_explicit) = match options.frame.as_ref() {
        Some(f) => (f, f.origin_shift != [0.0; 3]),
        None => (
            header_frame,
            header_origin_explicit || header_frame.origin_shift != [0.0; 3],
        ),
    };
    let frame_resolution = resolve_frame_and_transform(effective_frame, options.requirement);
    let (transform, auto_anchor_origin) = match &frame_resolution {
        Ok((_, Some(tx))) => {
            let auto_anchor = !origin_shift_explicit && tx.source_to_canonical() != Mat4::IDENTITY;
            (Some(PreparedGaussianTransform::forward(tx)?), auto_anchor)
        }
        _ => (None, false),
    };

    Ok(GaussianImportPlan {
        vertex_count: vertex.count,
        expected_bytes,
        sh_degree,
        layout,
        frame_resolution,
        transform,
        auto_anchor_origin,
    })
}

fn init_affine_source_cache(plan: &GaussianImportPlan) -> Option<AffineSourceCache> {
    let (_, Some(tx)) = plan.frame_resolution.as_ref().ok()? else {
        return None;
    };
    (tx.linear() != Mat3::IDENTITY).then(|| AffineSourceCache::new(tx.linear()))
}

fn finalize_imported_document(
    plan: GaussianImportPlan,
    anchored_origin_shift: Option<[f64; 3]>,
    builder: Option<ColumnBatchBuilder>,
    affine_source_cache: Option<AffineSourceCache>,
    header: PlyHeader,
) -> Result<GaussianPlyDocument, ContractError> {
    let (mut resolved_frame, mut source_transform) = plan.frame_resolution?;
    if let Some(shift) = anchored_origin_shift {
        resolved_frame.origin_shift = shift;
        if let Some(tx) = source_transform.take() {
            source_transform = Some(tx.with_origin_shift(shift)?);
        }
    }
    let builder = builder.expect("builder created when frame resolution succeeded");
    let diagonal_m = if plan.vertex_count == 0 {
        0.
    } else {
        crate::mesh::frame::length(std::array::from_fn(|i| builder.hi[i] - builder.lo[i]))
    };
    let mut gaussians = builder.finish(source_transform.as_ref())?;
    let import = Arc::new(GaussianImport {
        frame: resolved_frame.clone(),
        transform: source_transform.clone(),
        header: header.clone(),
        diagonal_m,
        affine_source_cache,
    });
    gaussians.import = Some(import.clone());
    gaussians.origin_shift = source_transform.as_ref().map(SourceTransform::origin_shift);

    Ok(GaussianPlyDocument {
        gaussians,
        frame: resolved_frame,
        source_transform,
        header,
        import,
    })
}

fn build_record_layout(
    vertex: &PlyElement,
    stride: usize,
    sh_degree: ShDegree,
) -> Result<GaussianRecordLayout, ContractError> {
    let mut x = None;
    let mut y = None;
    let mut z = None;
    let mut f_dc = [None; 3];
    let mut f_rest = vec![0usize; sh_degree.rest_total_rgb()];
    let mut opacity = None;
    let mut scale = [None; 3];
    let mut rot = [None; 4];
    let mut float_checks = Vec::new();
    let mut double_checks = Vec::new();

    let mut offset = 0usize;
    for prop in &vertex.properties {
        let PlyProperty::Scalar { ty, name } = prop else {
            return Err(ContractError::MalformedHeader {
                detail: "vertex element must consist of fixed-size scalar properties".to_string(),
            });
        };
        let label = canonical_field_label(name);
        match *ty {
            PlyScalarType::Float => float_checks.push((offset, label)),
            PlyScalarType::Double => double_checks.push((offset, label)),
            _ => {}
        }

        match name.as_str() {
            "x" => x = Some(offset),
            "y" => y = Some(offset),
            "z" => z = Some(offset),
            "f_dc_0" => f_dc[0] = Some(offset),
            "f_dc_1" => f_dc[1] = Some(offset),
            "f_dc_2" => f_dc[2] = Some(offset),
            "opacity" => opacity = Some(offset),
            "scale_0" => scale[0] = Some(offset),
            "scale_1" => scale[1] = Some(offset),
            "scale_2" => scale[2] = Some(offset),
            "rot_0" => rot[0] = Some(offset),
            "rot_1" => rot[1] = Some(offset),
            "rot_2" => rot[2] = Some(offset),
            "rot_3" => rot[3] = Some(offset),
            other => {
                if let Some(suffix) = other.strip_prefix("f_rest_")
                    && let Ok(rest_idx) = suffix.parse::<usize>()
                    && rest_idx < f_rest.len()
                {
                    f_rest[rest_idx] = offset;
                }
            }
        }

        offset =
            offset
                .checked_add(ty.byte_size())
                .ok_or_else(|| ContractError::MalformedHeader {
                    detail: "vertex property byte offset overflow".to_string(),
                })?;
    }

    let missing = |field: &str| ContractError::MalformedHeader {
        detail: format!("missing vertex property `{field}`"),
    };

    Ok(GaussianRecordLayout {
        stride,
        x: x.ok_or_else(|| missing("x"))?,
        y: y.ok_or_else(|| missing("y"))?,
        z: z.ok_or_else(|| missing("z"))?,
        f_dc: [
            f_dc[0].ok_or_else(|| missing("f_dc_0"))?,
            f_dc[1].ok_or_else(|| missing("f_dc_1"))?,
            f_dc[2].ok_or_else(|| missing("f_dc_2"))?,
        ],
        f_rest,
        opacity: opacity.ok_or_else(|| missing("opacity"))?,
        scale: [
            scale[0].ok_or_else(|| missing("scale_0"))?,
            scale[1].ok_or_else(|| missing("scale_1"))?,
            scale[2].ok_or_else(|| missing("scale_2"))?,
        ],
        rot: [
            rot[0].ok_or_else(|| missing("rot_0"))?,
            rot[1].ok_or_else(|| missing("rot_1"))?,
            rot[2].ok_or_else(|| missing("rot_2"))?,
            rot[3].ok_or_else(|| missing("rot_3"))?,
        ],
        float_checks,
        double_checks,
    })
}

fn resolve_frame_and_transform(
    frame: &FrameMetadata,
    requirement: FrameRequirement,
) -> Result<(FrameMetadata, Option<SourceTransform>), ContractError> {
    if !frame.origin_shift.iter().all(|v| v.is_finite()) {
        return Err(ContractError::NonFiniteValue {
            field: "origin_shift",
            index: None,
        });
    }

    match (frame.unit, frame.source_to_canonical) {
        (Some(unit), Some(forward)) => {
            let up = frame.source_up.unwrap_or(CANONICAL_UP);
            let tx = match frame.canonical_to_source {
                Some(inverse) => SourceTransform::from_matrix_pair(forward, inverse, unit, up)?,
                None => SourceTransform::from_matrix(forward, unit, up)?,
            }
            .with_origin_shift(frame.origin_shift)?;
            let normalized = FrameMetadata {
                unit: Some(tx.unit()),
                source_up: Some(tx.source_up()),
                source_to_canonical: Some(tx.source_to_canonical()),
                canonical_to_source: Some(tx.canonical_to_source()),
                origin_shift: tx.origin_shift(),
            };
            Ok((normalized, Some(tx)))
        }
        (None, Some(forward)) => match requirement {
            FrameRequirement::AbsoluteEdit => Err(ContractError::UnknownUnits {
                operation: "absolute_edit",
            }),
            FrameRequirement::WorldSpaceOperation => Err(ContractError::UnknownUnits {
                operation: "world_crop",
            }),
            FrameRequirement::ImportOnly => {
                // Still validate matrix invertibility/pair consistency without guessing a unit.
                match frame.canonical_to_source {
                    Some(inverse) => {
                        let _ = SourceTransform::from_matrix_pair(
                            forward,
                            inverse,
                            LengthUnit::Meter,
                            frame.source_up.unwrap_or(CANONICAL_UP),
                        )?;
                    }
                    None => {
                        let _ = forward.try_inverse_affine()?;
                    }
                }
                Ok((frame.clone(), None))
            }
        },
        (_, None) => match requirement {
            FrameRequirement::WorldSpaceOperation => {
                let tx = frame.require_source_transform("world_crop")?;
                unreachable!("require_source_transform succeeded with None matrix: {tx:?}");
            }
            FrameRequirement::AbsoluteEdit => {
                frame.require_unit("absolute_edit")?;
                if frame.canonical_to_source.is_some() {
                    return Err(ContractError::MissingTransform {
                        operation: "absolute_edit",
                    });
                }
                Ok((frame.clone(), None))
            }
            FrameRequirement::ImportOnly => {
                if frame.canonical_to_source.is_some() {
                    return Err(ContractError::MissingTransform {
                        operation: "import_gaussian_ply",
                    });
                }
                Ok((frame.clone(), None))
            }
        },
    }
}

struct RawRecordValues {
    pos: [f64; 3],
    sh_dc: [f32; 3],
    opacity: f32,
    scales: [f64; 3],
    rot: [f64; 4],
}

#[derive(Clone, Copy)]
enum WidePropTarget {
    X,
    Y,
    Z,
    FDc(u8),
    FRest(u8),
    Opacity,
    Scale(u8),
    Rot(u8),
    Skip,
}

struct WidePropSpec {
    size: u8,
    ty: PlyScalarType,
    label: &'static str,
    target: WidePropTarget,
}

fn build_wide_prop_specs(
    vertex: &PlyElement,
    sh_degree: ShDegree,
) -> Result<Vec<WidePropSpec>, ContractError> {
    let rest_len = sh_degree.rest_total_rgb();
    let mut specs = Vec::with_capacity(vertex.properties.len());
    for prop in &vertex.properties {
        let PlyProperty::Scalar { ty, name } = prop else {
            return Err(ContractError::MalformedHeader {
                detail: "vertex element must consist of fixed-size scalar properties".to_string(),
            });
        };
        let target = match name.as_str() {
            "x" => WidePropTarget::X,
            "y" => WidePropTarget::Y,
            "z" => WidePropTarget::Z,
            "f_dc_0" => WidePropTarget::FDc(0),
            "f_dc_1" => WidePropTarget::FDc(1),
            "f_dc_2" => WidePropTarget::FDc(2),
            "opacity" => WidePropTarget::Opacity,
            "scale_0" => WidePropTarget::Scale(0),
            "scale_1" => WidePropTarget::Scale(1),
            "scale_2" => WidePropTarget::Scale(2),
            "rot_0" => WidePropTarget::Rot(0),
            "rot_1" => WidePropTarget::Rot(1),
            "rot_2" => WidePropTarget::Rot(2),
            "rot_3" => WidePropTarget::Rot(3),
            other => {
                if let Some(suffix) = other.strip_prefix("f_rest_")
                    && let Ok(rest_idx) = suffix.parse::<usize>()
                    && rest_idx < rest_len
                {
                    WidePropTarget::FRest(rest_idx as u8)
                } else {
                    WidePropTarget::Skip
                }
            }
        };
        specs.push(WidePropSpec {
            size: ty.byte_size() as u8,
            ty: *ty,
            label: canonical_field_label(name),
            target,
        });
    }
    Ok(specs)
}

#[allow(clippy::too_many_arguments)]
fn read_wide_gaussian_row_streaming<R: Read>(
    reader: &mut R,
    specs: &[WidePropSpec],
    stride: usize,
    idx: usize,
    expected_bytes: usize,
    bytes_read: &mut usize,
    chunk_buf: &mut [u8],
    scratch: &mut RecordScratch,
) -> Result<RawRecordValues, GaussianPlyIoError> {
    let mut values = RawRecordValues {
        pos: [0.0; 3],
        sh_dc: [0.0; 3],
        opacity: 0.0,
        scales: [0.0; 3],
        rot: [0.0; 4],
    };

    let mut row_remaining = stride;
    let mut prop_i = 0usize;
    let mut carry = [0u8; 8];
    let mut carry_len = 0usize;

    while row_remaining > 0 {
        let to_read = row_remaining.min(chunk_buf.len());
        let filled = read_exact_or_eof(reader, &mut chunk_buf[..to_read])?;
        if filled < to_read {
            return Err(GaussianPlyIoError::Contract(
                ContractError::TruncatedPayload {
                    expected_bytes,
                    actual_bytes: bytes_read.saturating_add(filled),
                },
            ));
        }
        *bytes_read += filled;
        row_remaining -= filled;

        let mut pos = 0usize;
        while prop_i < specs.len() && pos < filled {
            let spec = &specs[prop_i];
            let sz = usize::from(spec.size);
            let needed = sz - carry_len;
            if filled - pos < needed {
                let avail = filled - pos;
                carry[carry_len..carry_len + avail].copy_from_slice(&chunk_buf[pos..filled]);
                carry_len += avail;
                break;
            }
            let raw = if carry_len == 0 {
                let slice = &chunk_buf[pos..pos + sz];
                pos += sz;
                slice
            } else {
                carry[carry_len..sz].copy_from_slice(&chunk_buf[pos..pos + needed]);
                pos += needed;
                carry_len = 0;
                &carry[..sz]
            };

            match spec.ty {
                PlyScalarType::Float => {
                    let v = f32::from_le_bytes(raw.try_into().expect("4-byte float"));
                    if !v.is_finite() {
                        return Err(GaussianPlyIoError::Contract(
                            ContractError::NonFiniteValue {
                                field: spec.label,
                                index: Some(idx),
                            },
                        ));
                    }
                    match spec.target {
                        WidePropTarget::X => values.pos[0] = f64::from(v),
                        WidePropTarget::Y => values.pos[1] = f64::from(v),
                        WidePropTarget::Z => values.pos[2] = f64::from(v),
                        WidePropTarget::FDc(c) => values.sh_dc[usize::from(c)] = v,
                        WidePropTarget::FRest(k) => scratch.rest_in[usize::from(k)] = f64::from(v),
                        WidePropTarget::Opacity => values.opacity = v,
                        WidePropTarget::Scale(a) => values.scales[usize::from(a)] = f64::from(v),
                        WidePropTarget::Rot(c) => values.rot[usize::from(c)] = f64::from(v),
                        WidePropTarget::Skip => {}
                    }
                }
                PlyScalarType::Double => {
                    let v = f64::from_le_bytes(raw.try_into().expect("8-byte double"));
                    if !v.is_finite() {
                        return Err(GaussianPlyIoError::Contract(
                            ContractError::NonFiniteValue {
                                field: spec.label,
                                index: Some(idx),
                            },
                        ));
                    }
                }
                _ => {}
            }
            prop_i += 1;
        }
    }

    debug_assert_eq!(prop_i, specs.len());
    debug_assert_eq!(carry_len, 0);
    Ok(values)
}

#[allow(clippy::too_many_arguments)]
fn process_gaussian_record(
    record_bytes: &[u8],
    idx: usize,
    layout: &GaussianRecordLayout,
    sh_degree: ShDegree,
    transform: Option<&mut PreparedGaussianTransform>,
    auto_anchor_origin: bool,
    anchored_origin_shift: &mut Option<[f64; 3]>,
    builder: Option<&mut ColumnBatchBuilder>,
    affine_cache: Option<&mut AffineSourceCache>,
    scratch: &mut RecordScratch,
) -> Result<(), ContractError> {
    for &(offset, field_name) in &layout.float_checks {
        if !read_f32_le(record_bytes, offset).is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: field_name,
                index: Some(idx),
            });
        }
    }
    for &(offset, field_name) in &layout.double_checks {
        if !read_f64_le(record_bytes, offset).is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: field_name,
                index: Some(idx),
            });
        }
    }

    let values = RawRecordValues {
        pos: [
            f64::from(read_f32_le(record_bytes, layout.x)),
            f64::from(read_f32_le(record_bytes, layout.y)),
            f64::from(read_f32_le(record_bytes, layout.z)),
        ],
        sh_dc: [
            read_f32_le(record_bytes, layout.f_dc[0]),
            read_f32_le(record_bytes, layout.f_dc[1]),
            read_f32_le(record_bytes, layout.f_dc[2]),
        ],
        opacity: read_f32_le(record_bytes, layout.opacity),
        scales: [
            f64::from(read_f32_le(record_bytes, layout.scale[0])),
            f64::from(read_f32_le(record_bytes, layout.scale[1])),
            f64::from(read_f32_le(record_bytes, layout.scale[2])),
        ],
        rot: [
            f64::from(read_f32_le(record_bytes, layout.rot[0])),
            f64::from(read_f32_le(record_bytes, layout.rot[1])),
            f64::from(read_f32_le(record_bytes, layout.rot[2])),
            f64::from(read_f32_le(record_bytes, layout.rot[3])),
        ],
    };
    for (k, &off) in layout.f_rest.iter().enumerate() {
        scratch.rest_in[k] = f64::from(read_f32_le(record_bytes, off));
    }

    commit_gaussian_values(
        values,
        idx,
        sh_degree,
        transform,
        auto_anchor_origin,
        anchored_origin_shift,
        builder,
        affine_cache,
        scratch,
    )
}

#[allow(clippy::too_many_arguments)]
fn commit_gaussian_values(
    values: RawRecordValues,
    idx: usize,
    sh_degree: ShDegree,
    transform: Option<&mut PreparedGaussianTransform>,
    auto_anchor_origin: bool,
    anchored_origin_shift: &mut Option<[f64; 3]>,
    builder: Option<&mut ColumnBatchBuilder>,
    affine_cache: Option<&mut AffineSourceCache>,
    scratch: &mut RecordScratch,
) -> Result<(), ContractError> {
    let log_scale = LogScale::new_indexed(values.scales, Some(idx))?;
    let rotation =
        QuaternionWxyz::from_raw_preserve_sign_indexed(values.rot, Some(idx))?.canonicalize();

    let Some(builder) = builder else {
        return Ok(());
    };

    let rest_len = sh_degree.rest_total_rgb();

    // Freeze the pre-edit extent before origin subtraction and f32 rounding.
    // Neither an edited document clone nor a crop can change this budget.
    let world = transform
        .as_deref()
        .filter(|tx| !tx.is_identity_full)
        .map_or(values.pos, |tx| tx.matrix.mul_point3(values.pos));
    for (i, value) in world.into_iter().enumerate() {
        builder.lo[i] = builder.lo[i].min(value);
        builder.hi[i] = builder.hi[i].max(value);
    }

    let (pos_out, scale_out, rot_out) = match transform {
        Some(tx) => {
            if auto_anchor_origin && anchored_origin_shift.is_none() {
                let p_world_0 = world;
                for (axis, field) in ["x", "y", "z"].into_iter().enumerate() {
                    if !p_world_0[axis].is_finite() {
                        return Err(ContractError::NonFiniteValue {
                            field,
                            index: Some(idx),
                        });
                    }
                }
                tx.set_origin_shift(p_world_0);
                *anchored_origin_shift = Some(p_world_0);
            }
            tx.apply(
                values.pos,
                log_scale,
                rotation,
                sh_degree,
                &scratch.rest_in[..rest_len],
                &mut scratch.rest_out[..rest_len],
                idx,
            )?
        }
        None => {
            scratch.rest_out[..rest_len].copy_from_slice(&scratch.rest_in[..rest_len]);
            (values.pos, log_scale, rotation)
        }
    };

    let center_f32 = checked_vec3_f32(pos_out, ["x", "y", "z"], idx)?;
    let scale_f32 = checked_log_scale_f32(scale_out.as_log_array(), idx)?;
    let rot_arr = rot_out.as_array();
    let rot_f32 = [
        rot_arr[0] as f32,
        rot_arr[1] as f32,
        rot_arr[2] as f32,
        rot_arr[3] as f32,
    ];
    for (dst, &src) in scratch.rest_f32[..rest_len]
        .iter_mut()
        .zip(&scratch.rest_out[..rest_len])
    {
        let v = src as f32;
        if !v.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "f_rest",
                index: Some(idx),
            });
        }
        *dst = v;
    }

    if let Some(cache) = affine_cache {
        let src_scale_f32 = [
            values.scales[0] as f32,
            values.scales[1] as f32,
            values.scales[2] as f32,
        ];
        let src_rot_arr = rotation.as_array();
        let src_rot_f32 = [
            src_rot_arr[0] as f32,
            src_rot_arr[1] as f32,
            src_rot_arr[2] as f32,
            src_rot_arr[3] as f32,
        ];
        cache.push(src_scale_f32, src_rot_f32, scale_f32, rot_f32);
    }

    if let Some(source) = &mut builder.source_centers {
        for (column, value) in source.staging.iter_mut().zip(values.pos) {
            column.push(value as f32);
        }
    }
    builder.push(
        center_f32,
        scale_f32,
        rot_f32,
        values.opacity,
        values.sh_dc,
        &scratch.rest_f32[..rest_len],
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
enum TransformDirection {
    SourceToShiftedCanonical,
    ShiftedCanonicalToSource,
}

enum LinearAction {
    Identity,
    Similarity {
        log_scale_delta: f64,
        q_rot: QuaternionWxyz,
        sh_rot: Option<ShRotation>,
    },
    Affine {
        linear: Mat3,
        polar_so3: Mat3,
        sh_rot: ShRotation,
    },
}

struct PreparedGaussianTransform {
    action: LinearAction,
    is_identity_full: bool,
    matrix: Mat4,
    origin_shift: [f64; 3],
    direction: TransformDirection,
}

impl PreparedGaussianTransform {
    fn forward(tx: &SourceTransform) -> Result<Self, ContractError> {
        Self::new(
            tx.linear(),
            tx.source_to_canonical(),
            tx.origin_shift(),
            TransformDirection::SourceToShiftedCanonical,
        )
    }

    fn inverse(tx: &SourceTransform) -> Result<Self, ContractError> {
        Self::new(
            tx.linear_inv(),
            tx.canonical_to_source(),
            tx.origin_shift(),
            TransformDirection::ShiftedCanonicalToSource,
        )
    }

    fn new(
        linear: Mat3,
        matrix: Mat4,
        origin_shift: [f64; 3],
        direction: TransformDirection,
    ) -> Result<Self, ContractError> {
        let is_identity_full = matrix == Mat4::IDENTITY && origin_shift == [0.0; 3];
        let action = if linear == Mat3::IDENTITY {
            LinearAction::Identity
        } else if let Some((scale, q)) = linear.extract_similarity(1e-9) {
            let r_so3 = if q.determinant() < 0.0 { q.negate() } else { q };
            let q_rot = QuaternionWxyz::from_rotation_matrix(r_so3)?;
            let log_scale_delta = scale.ln();
            let sh_rot = if q == Mat3::IDENTITY {
                None
            } else {
                Some(ShRotation::from_orthogonal(q)?)
            };
            LinearAction::Similarity {
                log_scale_delta,
                q_rot,
                sh_rot,
            }
        } else {
            let (q_polar, _sym) = linear.polar_decomposition()?;
            let polar_so3 = if q_polar.determinant() < 0.0 {
                q_polar.negate()
            } else {
                q_polar
            };
            let sh_rot = ShRotation::from_orthogonal(q_polar)?;
            LinearAction::Affine {
                linear,
                polar_so3,
                sh_rot,
            }
        };
        Ok(Self {
            action,
            is_identity_full,
            matrix,
            origin_shift,
            direction,
        })
    }

    fn set_origin_shift(&mut self, origin_shift: [f64; 3]) {
        self.origin_shift = origin_shift;
        self.is_identity_full = self.matrix == Mat4::IDENTITY && origin_shift == [0.0; 3];
    }

    fn apply_position_and_sh(
        &self,
        pos: [f64; 3],
        sh_degree: ShDegree,
        rest_in: &[f64],
        rest_out: &mut [f64],
    ) -> [f64; 3] {
        let new_pos = self.transform_position(pos);
        match &self.action {
            LinearAction::Identity => rest_out.copy_from_slice(rest_in),
            LinearAction::Similarity { sh_rot, .. } => {
                if let Some(sh) = sh_rot {
                    rotate_rest_planar_into(sh, sh_degree, rest_in, rest_out);
                } else {
                    rest_out.copy_from_slice(rest_in);
                }
            }
            LinearAction::Affine { sh_rot, .. } => {
                rotate_rest_planar_into(sh_rot, sh_degree, rest_in, rest_out);
            }
        }
        new_pos
    }

    fn transform_position(&self, pos: [f64; 3]) -> [f64; 3] {
        if self.is_identity_full {
            pos
        } else {
            match self.direction {
                TransformDirection::SourceToShiftedCanonical => {
                    let w = self.matrix.mul_point3(pos);
                    [
                        w[0] - self.origin_shift[0],
                        w[1] - self.origin_shift[1],
                        w[2] - self.origin_shift[2],
                    ]
                }
                TransformDirection::ShiftedCanonicalToSource => {
                    let w = [
                        pos[0] + self.origin_shift[0],
                        pos[1] + self.origin_shift[1],
                        pos[2] + self.origin_shift[2],
                    ];
                    self.matrix.mul_point3(w)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(
        &self,
        pos: [f64; 3],
        log_scale: LogScale,
        rotation: QuaternionWxyz,
        sh_degree: ShDegree,
        rest_in: &[f64],
        rest_out: &mut [f64],
        idx: usize,
    ) -> Result<([f64; 3], LogScale, QuaternionWxyz), ContractError> {
        let new_pos = self.transform_position(pos);

        match &self.action {
            LinearAction::Identity => {
                rest_out.copy_from_slice(rest_in);
                Ok((new_pos, log_scale, rotation))
            }
            LinearAction::Similarity {
                log_scale_delta,
                q_rot,
                sh_rot,
            } => {
                let ls = log_scale.as_log_array();
                let new_scale = LogScale::new_indexed(
                    [
                        ls[0] + log_scale_delta,
                        ls[1] + log_scale_delta,
                        ls[2] + log_scale_delta,
                    ],
                    Some(idx),
                )?;
                let new_rot = q_rot.compose(rotation);
                if let Some(sh) = sh_rot {
                    rotate_rest_planar_into(sh, sh_degree, rest_in, rest_out);
                } else {
                    rest_out.copy_from_slice(rest_in);
                }
                Ok((new_pos, new_scale, new_rot))
            }
            LinearAction::Affine {
                linear,
                polar_so3,
                sh_rot,
            } => {
                let r = rotation.to_rotation_matrix();
                let s = log_scale.to_linear();
                let m = linear.mul_mat(&r).mul_mat(&Mat3::from_diagonal(s));
                let (mut u, sigma, _v) = m.svd_3x3()?;
                if u.determinant() < 0.0 {
                    let c2 = u.col(2);
                    u.cols[2] = [-c2[0], -c2[1], -c2[2]];
                }
                let r_ref = polar_so3.mul_mat(&r);
                let (u_aligned, sigma_aligned) = align_svd_frame(u, sigma, r_ref)?;
                let new_rot = QuaternionWxyz::from_rotation_matrix(u_aligned)?;
                let mut log_sigma = [0.0; 3];
                for (axis, &sv) in sigma_aligned.iter().enumerate() {
                    if !sv.is_finite() {
                        return Err(ContractError::NonFiniteValue {
                            field: "scale",
                            index: Some(idx),
                        });
                    }
                    if sv <= 0.0 {
                        return Err(ContractError::InvalidScale {
                            value: sv,
                            detail: "linear scale must be strictly positive",
                            index: Some(idx),
                        });
                    }
                    log_sigma[axis] = sv.ln();
                }
                let new_scale = LogScale::new_indexed(log_sigma, Some(idx))?;
                rotate_rest_planar_into(sh_rot, sh_degree, rest_in, rest_out);
                Ok((new_pos, new_scale, new_rot))
            }
        }
    }
}

/// Align an `SO(3)` SVD frame `(u_raw, sigma_raw)` (with `sigma_raw[0] >= sigma_raw[1] >= sigma_raw[2]`)
/// to a reference proper rotation `r_ref` while preserving `U * diag(sigma)^2 * U^T` identically:
/// - 3-fold degenerate (sphere): returns `r_ref` directly.
/// - 2-fold degenerate (disk/spheroid): locks the unique principal axis and solves exact 2D polar
///   alignment inside the degenerate eigenspace.
/// - Non-degenerate: maximizes `tr(r_ref^T * u_raw * P)` over all 24 proper signed permutations
///   `P` of the octahedral group `O+ subset SO(3)`, applying the exact same column permutation to `sigma_raw`.
fn singular_pair_degenerate(a: f64, b: f64) -> bool {
    let denom = a.abs().max(b.abs());
    denom == 0.0 || (a - b).abs() <= SVD_DEGENERACY_REL_TOL * denom
}

fn align_svd_frame(
    u_raw: Mat3,
    sigma_raw: [f64; 3],
    r_ref: Mat3,
) -> Result<(Mat3, [f64; 3]), ContractError> {
    let s_max = sigma_raw[0];
    if s_max <= 0.0 || !s_max.is_finite() {
        return Ok((u_raw, sigma_raw));
    }
    let eq01 = singular_pair_degenerate(sigma_raw[0], sigma_raw[1]);
    let eq12 = singular_pair_degenerate(sigma_raw[1], sigma_raw[2]);
    let eq02 = singular_pair_degenerate(sigma_raw[0], sigma_raw[2]);

    if eq01 && eq12 && eq02 {
        return Ok((r_ref, sigma_raw));
    }
    if eq01 {
        let s_deg = 0.5 * (sigma_raw[0] + sigma_raw[1]);
        return align_2fold_degenerate(u_raw.col(2), u_raw.col(0), sigma_raw[2], s_deg, r_ref);
    }
    if eq12 {
        let s_deg = 0.5 * (sigma_raw[1] + sigma_raw[2]);
        return align_2fold_degenerate(u_raw.col(0), u_raw.col(1), sigma_raw[0], s_deg, r_ref);
    }

    // All 3 singular values are distinct: search the 24 proper signed permutations of O+ subset SO(3).
    const PERMS: [([usize; 3], f64); 6] = [
        ([0, 1, 2], 1.0),
        ([1, 2, 0], 1.0),
        ([2, 0, 1], 1.0),
        ([0, 2, 1], -1.0),
        ([2, 1, 0], -1.0),
        ([1, 0, 2], -1.0),
    ];

    let mut dots = [[0.0; 3]; 3];
    for (col_ref, row_dots) in dots.iter_mut().enumerate() {
        let rc = r_ref.col(col_ref);
        for (col_u, slot) in row_dots.iter_mut().enumerate() {
            *slot = dot3(rc, u_raw.col(col_u));
        }
    }

    let mut best_trace = f64::NEG_INFINITY;
    let mut best_perm = [0usize, 1, 2];
    let mut best_signs = [1.0f64; 3];

    for (perm, parity) in PERMS {
        for s0 in [-1.0_f64, 1.0_f64] {
            for s1 in [-1.0_f64, 1.0_f64] {
                let s2 = parity * s0 * s1;
                let trace = s0 * dots[0][perm[0]] + s1 * dots[1][perm[1]] + s2 * dots[2][perm[2]];
                if trace > best_trace {
                    best_trace = trace;
                    best_perm = perm;
                    best_signs = [s0, s1, s2];
                }
            }
        }
    }

    let u_cols = [
        scale_vec3(u_raw.col(best_perm[0]), best_signs[0]),
        scale_vec3(u_raw.col(best_perm[1]), best_signs[1]),
        scale_vec3(u_raw.col(best_perm[2]), best_signs[2]),
    ];
    let sigma_aligned = [
        sigma_raw[best_perm[0]],
        sigma_raw[best_perm[1]],
        sigma_raw[best_perm[2]],
    ];
    Ok((Mat3::from_cols(u_cols), sigma_aligned))
}

fn align_2fold_degenerate(
    u_unique: [f64; 3],
    u_deg: [f64; 3],
    s_unique: f64,
    s_deg: f64,
    r_ref: Mat3,
) -> Result<(Mat3, [f64; 3]), ContractError> {
    // Pick the reference axis most aligned with the unique principal eigenvector.
    let mut best_k = 0usize;
    let mut best_abs = -1.0_f64;
    let mut best_dot = 1.0_f64;
    for k in 0..3 {
        let d = dot3(r_ref.col(k), u_unique);
        if d.abs() > best_abs {
            best_abs = d.abs();
            best_dot = d;
            best_k = k;
        }
    }
    let sgn = if best_dot < 0.0 { -1.0 } else { 1.0 };
    let e_k = normalize3(scale_vec3(u_unique, sgn))?;

    let (i, j) = match best_k {
        0 => (1, 2),
        1 => (2, 0),
        _ => (0, 1),
    };

    // Orthonormal basis (b1, b2) of e_k^perp with b1 x b2 = e_k.
    let proj = dot3(u_deg, e_k);
    let orth = [
        u_deg[0] - proj * e_k[0],
        u_deg[1] - proj * e_k[1],
        u_deg[2] - proj * e_k[2],
    ];
    let b1 = normalize3(orth)?;
    let b2 = normalize3(cross3(e_k, b1))?;

    // Exact 2D Procrustes rotation maximizing dot(e_i, r_i) + dot(e_j, r_j).
    let r_i = r_ref.col(i);
    let r_j = r_ref.col(j);
    let c = dot3(b1, r_i) + dot3(b2, r_j);
    let s = dot3(b2, r_i) - dot3(b1, r_j);
    let h = c.hypot(s);
    let (cos_t, sin_t) = if h > 1e-12 {
        (c / h, s / h)
    } else {
        (1.0, 0.0)
    };

    let e_i = [
        cos_t * b1[0] + sin_t * b2[0],
        cos_t * b1[1] + sin_t * b2[1],
        cos_t * b1[2] + sin_t * b2[2],
    ];
    let e_j = [
        -sin_t * b1[0] + cos_t * b2[0],
        -sin_t * b1[1] + cos_t * b2[1],
        -sin_t * b1[2] + cos_t * b2[2],
    ];

    let mut cols = [[0.0; 3]; 3];
    cols[best_k] = e_k;
    cols[i] = e_i;
    cols[j] = e_j;

    let mut sigmas = [0.0; 3];
    sigmas[best_k] = s_unique;
    sigmas[i] = s_deg;
    sigmas[j] = s_deg;

    Ok((Mat3::from_cols(cols), sigmas))
}

fn scale_vec3(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn rotate_rest_planar_into(
    sh_rot: &ShRotation,
    degree: ShDegree,
    input: &[f64],
    output: &mut [f64],
) {
    let stride = degree.rest_per_channel();
    if stride == 0 {
        return;
    }
    for ch in 0..3 {
        let src = &input[ch * stride..(ch + 1) * stride];
        let dst = &mut output[ch * stride..(ch + 1) * stride];
        if degree >= ShDegree::Sh1 {
            mul_band_into(sh_rot.d1(), &src[0..3], &mut dst[0..3]);
        }
        if degree >= ShDegree::Sh2 {
            mul_band_into(sh_rot.d2(), &src[3..8], &mut dst[3..8]);
        }
        if degree >= ShDegree::Sh3 {
            mul_band_into(sh_rot.d3(), &src[8..15], &mut dst[8..15]);
        }
    }
}

fn mul_band_into<const N: usize>(mat: &[[f64; N]; N], input: &[f64], output: &mut [f64]) {
    for row in 0..N {
        let mut acc = 0.0;
        for col in 0..N {
            acc += mat[row][col] * input[col];
        }
        output[row] = acc;
    }
}

#[derive(Default)]
struct SourceCenterBatch {
    columns: [Column<f32>; 3],
    staging: [Vec<f32>; 3],
}

/// Paged column batch builder that stages at most `PAGE_LEN` (4096) rows at a time,
/// flushing directly into 16 KiB `Column<f32>` pages without upfront allocation from untrusted counts.
struct ColumnBatchBuilder {
    lo: [f64; 3],
    hi: [f64; 3],
    sh_degree: ShDegree,
    columns: GaussianColumns,
    source_centers: Option<SourceCenterBatch>,
    centers: [Vec<f32>; 3],
    log_scales: [Vec<f32>; 3],
    rotations_wxyz: [Vec<f32>; 4],
    opacity_logits: Vec<f32>,
    sh_dc: [Vec<f32>; 3],
    sh_rest: Vec<Vec<f32>>,
}

impl ColumnBatchBuilder {
    fn new(plan: &GaussianImportPlan) -> Self {
        let sh_degree = plan.sh_degree;
        let rest_count = sh_degree.rest_total_rgb();
        let columns = GaussianColumns {
            centers: std::array::from_fn(|_| Column::default()),
            log_scales: std::array::from_fn(|_| Column::default()),
            rotations_wxyz: std::array::from_fn(|_| Column::default()),
            opacity_logits: Column::default(),
            sh_dc: std::array::from_fn(|_| Column::default()),
            sh_rest: (0..rest_count).map(|_| Column::default()).collect(),
        };
        Self {
            lo: [f64::INFINITY; 3],
            hi: [f64::NEG_INFINITY; 3],
            sh_degree,
            columns,
            source_centers: plan
                .transform
                .as_ref()
                .filter(|tx| !tx.is_identity_full)
                .map(|_| Default::default()),
            centers: std::array::from_fn(|_| Vec::new()),
            log_scales: std::array::from_fn(|_| Vec::new()),
            rotations_wxyz: std::array::from_fn(|_| Vec::new()),
            opacity_logits: Vec::new(),
            sh_dc: std::array::from_fn(|_| Vec::new()),
            sh_rest: (0..rest_count).map(|_| Vec::new()).collect(),
        }
    }

    fn push(
        &mut self,
        center: [f32; 3],
        log_scale: [f32; 3],
        rotation_wxyz: [f32; 4],
        opacity_logit: f32,
        sh_dc: [f32; 3],
        sh_rest: &[f32],
    ) -> Result<(), StorageError> {
        for i in 0..3 {
            self.centers[i].push(center[i]);
            self.log_scales[i].push(log_scale[i]);
            self.sh_dc[i].push(sh_dc[i]);
        }
        for (dst, val) in self.rotations_wxyz.iter_mut().zip(rotation_wxyz) {
            dst.push(val);
        }
        self.opacity_logits.push(opacity_logit);
        for (dst, &val) in self.sh_rest.iter_mut().zip(sh_rest) {
            dst.push(val);
        }
        if self.opacity_logits.len() == PAGE_LEN {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        if self.opacity_logits.is_empty() {
            return Ok(());
        }
        if let Some(source) = &mut self.source_centers {
            for (column, values) in source.columns.iter_mut().zip(&mut source.staging) {
                column.extend_from_slice(values)?;
                values.clear();
            }
        }
        for i in 0..3 {
            self.columns.centers[i].extend_from_slice(&self.centers[i])?;
            self.centers[i].clear();
            self.columns.log_scales[i].extend_from_slice(&self.log_scales[i])?;
            self.log_scales[i].clear();
            self.columns.sh_dc[i].extend_from_slice(&self.sh_dc[i])?;
            self.sh_dc[i].clear();
        }
        for i in 0..4 {
            self.columns.rotations_wxyz[i].extend_from_slice(&self.rotations_wxyz[i])?;
            self.rotations_wxyz[i].clear();
        }
        self.columns
            .opacity_logits
            .extend_from_slice(&self.opacity_logits)?;
        self.opacity_logits.clear();
        for (col, buf) in self.columns.sh_rest.iter_mut().zip(&mut self.sh_rest) {
            col.extend_from_slice(buf)?;
            buf.clear();
        }
        Ok(())
    }

    fn finish(mut self, transform: Option<&SourceTransform>) -> Result<Gaussians, ContractError> {
        self.flush()?;
        let mut gaussians =
            Gaussians::new(self.sh_degree.degree() as u8, self.columns).map_err(|_| {
                ContractError::MalformedHeader {
                    detail: "failed to construct canonical Gaussians columnar storage".to_string(),
                }
            })?;
        if let (Some(batch), Some(tx)) = (self.source_centers, transform) {
            gaussians.imported_centers = Some(std::sync::Arc::new(ImportedCenters {
                source: batch.columns,
                transform: tx.clone(),
            }));
        }
        Ok(gaussians)
    }
}

fn build_gaussian_export_plan(
    gaussians: &Gaussians,
    source_transform: &SourceTransform,
    options: &GaussianPlyExportOptions,
) -> Result<GaussianExportPlan, ContractError> {
    let sh_degree = ShDegree::from_rest_total_rgb(gaussians.columns().sh_rest.len())?;
    if usize::from(gaussians.sh_degree()) != sh_degree.degree() {
        return Err(ContractError::InvalidShLayout {
            rest_property_count: gaussians.columns().sh_rest.len(),
            detail: "Gaussians sh_degree does not match sh_rest column count",
        });
    }
    if options.sh_policy == PlyShPolicy::M0Strict
        && !matches!(sh_degree, ShDegree::Sh0 | ShDegree::Sh3)
    {
        return Err(ContractError::InvalidShLayout {
            rest_property_count: sh_degree.rest_total_rgb(),
            detail: "M0 strict profile permits only SH0 (0 rest) or SH3 (45 rest)",
        });
    }

    let transform = PreparedGaussianTransform::inverse(source_transform)?;
    let float_count = 14usize
        .checked_add(sh_degree.rest_total_rgb())
        .ok_or_else(|| ContractError::MalformedHeader {
            detail: "export record float count overflow".to_string(),
        })?;
    let record_stride =
        float_count
            .checked_mul(4)
            .ok_or_else(|| ContractError::MalformedHeader {
                detail: "export record byte stride overflow".to_string(),
            })?;

    energon_core::transaction::Asset::verify_pages(gaussians).map_err(ContractError::Storage)?;
    let active_count = gaussians.active_count()?;
    Ok(GaussianExportPlan {
        active_count,
        sh_degree,
        record_stride,
        transform,
        imported: gaussians
            .imported_centers
            .as_ref()
            .filter(|c| &c.transform == source_transform)
            .cloned(),
    })
}

fn validate_active_gaussian_records(
    gaussians: &Gaussians,
    plan: &GaussianExportPlan,
    affine_cache: Option<&AffineSourceCache>,
) -> Result<(), ContractError> {
    let mut scratch = RecordScratch::default();
    let mut record_buf = [0u8; (14 + SH3_REST_TOTAL_RGB) * 4];
    for_each_active_row(gaussians, |row_idx, row| {
        encode_gaussian_row(
            row_idx,
            row,
            plan,
            affine_cache,
            &mut scratch,
            &mut record_buf[..plan.record_stride],
        )
    })
}

fn emit_active_gaussian_records<E, F>(
    gaussians: &Gaussians,
    plan: &GaussianExportPlan,
    affine_cache: Option<&AffineSourceCache>,
    mut sink: F,
) -> Result<(), E>
where
    E: From<ContractError>,
    F: FnMut(&[u8]) -> Result<(), E>,
{
    let mut scratch = RecordScratch::default();
    let mut record_buf = [0u8; (14 + SH3_REST_TOTAL_RGB) * 4];
    for_each_active_row(gaussians, |row_idx, row| {
        encode_gaussian_row(
            row_idx,
            row,
            plan,
            affine_cache,
            &mut scratch,
            &mut record_buf[..plan.record_stride],
        )?;
        sink(&record_buf[..plan.record_stride])
    })
}

struct ActiveRowView<'a> {
    center: [f32; 3],
    log_scale: [f32; 3],
    rotation_wxyz: [f32; 4],
    opacity_logit: f32,
    sh_dc: [f32; 3],
    sh_rest_pages: &'a [Vec<f32>],
    local: usize,
}

fn for_each_active_row<E, F>(gaussians: &Gaussians, mut f: F) -> Result<(), E>
where
    E: From<ContractError>,
    F: FnMut(usize, ActiveRowView<'_>) -> Result<(), E>,
{
    let cols = gaussians.columns();
    let active_words = gaussians.active().words();
    let total_words = active_words.len();
    let words_per_page = PAGE_LEN / 32;

    let mut cx_pages = cols.centers[0].chunks();
    let mut cy_pages = cols.centers[1].chunks();
    let mut cz_pages = cols.centers[2].chunks();
    let mut sx_pages = cols.log_scales[0].chunks();
    let mut sy_pages = cols.log_scales[1].chunks();
    let mut sz_pages = cols.log_scales[2].chunks();
    let mut rw_pages = cols.rotations_wxyz[0].chunks();
    let mut rx_pages = cols.rotations_wxyz[1].chunks();
    let mut ry_pages = cols.rotations_wxyz[2].chunks();
    let mut rz_pages = cols.rotations_wxyz[3].chunks();
    let mut op_pages = cols.opacity_logits.chunks();
    let mut dc0_pages = cols.sh_dc[0].chunks();
    let mut dc1_pages = cols.sh_dc[1].chunks();
    let mut dc2_pages = cols.sh_dc[2].chunks();
    let mut rest_iters: Vec<_> = cols.sh_rest.iter().map(Column::chunks).collect();
    let mut rest_page_slices: Vec<Vec<f32>> = Vec::with_capacity(cols.sh_rest.len());

    fn next_chunk(
        iter: &mut impl Iterator<Item = Result<Vec<f32>, StorageError>>,
    ) -> Result<Vec<f32>, ContractError> {
        iter.next()
            .ok_or(StorageError::OutOfBounds)?
            .map_err(ContractError::Storage)
    }
    let num_pages = op_pages.len();
    for page_idx in 0..num_pages {
        let cx = next_chunk(&mut cx_pages)?;
        let cy = next_chunk(&mut cy_pages)?;
        let cz = next_chunk(&mut cz_pages)?;
        let sx = next_chunk(&mut sx_pages)?;
        let sy = next_chunk(&mut sy_pages)?;
        let sz = next_chunk(&mut sz_pages)?;
        let rw = next_chunk(&mut rw_pages)?;
        let rx = next_chunk(&mut rx_pages)?;
        let ry = next_chunk(&mut ry_pages)?;
        let rz = next_chunk(&mut rz_pages)?;
        let op = next_chunk(&mut op_pages)?;
        let dc0 = next_chunk(&mut dc0_pages)?;
        let dc1 = next_chunk(&mut dc1_pages)?;
        let dc2 = next_chunk(&mut dc2_pages)?;
        rest_page_slices.clear();
        for iter in &mut rest_iters {
            rest_page_slices.push(next_chunk(iter)?);
        }
        let word_start = page_idx * words_per_page;
        let word_end = (word_start + words_per_page).min(total_words);
        for word_idx in word_start..word_end {
            let mut bits = active_words.get(word_idx).map_err(ContractError::Storage)?;
            let local_base = (word_idx - word_start) * 32;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let local = local_base + bit;
                let global_row = page_idx * PAGE_LEN + local;
                f(
                    global_row,
                    ActiveRowView {
                        center: [cx[local], cy[local], cz[local]],
                        log_scale: [sx[local], sy[local], sz[local]],
                        rotation_wxyz: [rw[local], rx[local], ry[local], rz[local]],
                        opacity_logit: op[local],
                        sh_dc: [dc0[local], dc1[local], dc2[local]],
                        sh_rest_pages: &rest_page_slices,
                        local,
                    },
                )?;
            }
        }
    }

    Ok(())
}

fn encode_gaussian_row(
    row_idx: usize,
    row: ActiveRowView<'_>,
    plan: &GaussianExportPlan,
    affine_cache: Option<&AffineSourceCache>,
    scratch: &mut RecordScratch,
    out_bytes: &mut [u8],
) -> Result<(), ContractError> {
    let sh_degree = plan.sh_degree;
    let transform = &plan.transform;
    for (axis, field) in ["x", "y", "z"].into_iter().enumerate() {
        if !row.center[axis].is_finite() {
            return Err(ContractError::NonFiniteValue {
                field,
                index: Some(row_idx),
            });
        }
    }
    for &dc in &row.sh_dc {
        if !dc.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "f_dc",
                index: Some(row_idx),
            });
        }
    }
    let rest_len = sh_degree.rest_total_rgb();
    for (k, slice) in row.sh_rest_pages.iter().enumerate() {
        let v = slice[row.local];
        if !v.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "f_rest",
                index: Some(row_idx),
            });
        }
        scratch.rest_in[k] = f64::from(v);
    }
    if !row.opacity_logit.is_finite() {
        return Err(ContractError::NonFiniteValue {
            field: "opacity",
            index: Some(row_idx),
        });
    }

    let log_scale = LogScale::new_indexed(
        [
            f64::from(row.log_scale[0]),
            f64::from(row.log_scale[1]),
            f64::from(row.log_scale[2]),
        ],
        Some(row_idx),
    )?;
    let rotation = QuaternionWxyz::from_raw_preserve_sign_indexed(
        [
            f64::from(row.rotation_wxyz[0]),
            f64::from(row.rotation_wxyz[1]),
            f64::from(row.rotation_wxyz[2]),
            f64::from(row.rotation_wxyz[3]),
        ],
        Some(row_idx),
    )?
    .canonicalize();

    let pos_in = [
        f64::from(row.center[0]),
        f64::from(row.center[1]),
        f64::from(row.center[2]),
    ];

    let (pos_out, scale_f32, rot_f32) = if let Some((src_scale_f32, src_rot_f32)) = affine_cache
        .and_then(|c| c.unedited_source_geometry(row_idx, row.log_scale, row.rotation_wxyz))
    {
        let pos_out = transform.apply_position_and_sh(
            pos_in,
            sh_degree,
            &scratch.rest_in[..rest_len],
            &mut scratch.rest_out[..rest_len],
        );
        (pos_out, src_scale_f32, src_rot_f32)
    } else {
        let (pos_out, scale_out, rot_out) = transform.apply(
            pos_in,
            log_scale,
            rotation,
            sh_degree,
            &scratch.rest_in[..rest_len],
            &mut scratch.rest_out[..rest_len],
            row_idx,
        )?;
        let scale_f32 = checked_log_scale_f32(scale_out.as_log_array(), row_idx)?;
        let rot_arr = rot_out.as_array();
        let rot_f32 = [
            rot_arr[0] as f32,
            rot_arr[1] as f32,
            rot_arr[2] as f32,
            rot_arr[3] as f32,
        ];
        (pos_out, scale_f32, rot_f32)
    };

    // A similarity, unlike a shear, does not couple orientation to scale.
    // A soft clip can edit scales while retaining the source quaternion.
    let rot_f32 = if matches!(transform.action, LinearAction::Similarity { .. })
        && let Some(cache) = affine_cache
        && cache.can_rotations_wxyz.get(row_idx) == Some(&row.rotation_wxyz)
    {
        cache.src_rotations_wxyz[row_idx]
    } else {
        rot_f32
    };
    let pos_out = plan
        .imported
        .as_ref()
        .map(|c| c.export_point(row_idx, row.center))
        .transpose()?
        .unwrap_or(pos_out);
    let center_f32 = checked_vec3_f32(pos_out, ["x", "y", "z"], row_idx)?;

    let mut cursor = 0usize;
    for v in center_f32 {
        write_f32_le(out_bytes, &mut cursor, v);
    }
    for v in row.sh_dc {
        write_f32_le(out_bytes, &mut cursor, v);
    }
    for &v in &scratch.rest_out[..rest_len] {
        let vf = v as f32;
        if !vf.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "f_rest",
                index: Some(row_idx),
            });
        }
        write_f32_le(out_bytes, &mut cursor, vf);
    }
    write_f32_le(out_bytes, &mut cursor, row.opacity_logit);
    for v in scale_f32 {
        write_f32_le(out_bytes, &mut cursor, v);
    }
    for v in rot_f32 {
        write_f32_le(out_bytes, &mut cursor, v);
    }
    debug_assert_eq!(cursor, out_bytes.len());
    Ok(())
}

fn build_export_header(
    active_count: usize,
    sh_degree: ShDegree,
    source_transform: &SourceTransform,
    emit_frame_comments: bool,
) -> String {
    let mut header = String::with_capacity(2048);
    header.push_str("ply\nformat binary_little_endian 1.0\n");
    if emit_frame_comments {
        header.push_str(&format_ply_frame_comments(source_transform));
    }
    header.push_str(&format!("element vertex {active_count}\n"));
    for name in ["x", "y", "z", "f_dc_0", "f_dc_1", "f_dc_2"] {
        header.push_str("property float ");
        header.push_str(name);
        header.push('\n');
    }
    for i in 0..sh_degree.rest_total_rgb() {
        header.push_str(&format!("property float f_rest_{i}\n"));
    }
    for name in [
        "opacity", "scale_0", "scale_1", "scale_2", "rot_0", "rot_1", "rot_2", "rot_3",
    ] {
        header.push_str("property float ");
        header.push_str(name);
        header.push('\n');
    }
    header.push_str("end_header\n");
    header
}

/// Stream-read PLY header bytes up through the exact standalone `end_header` newline without
/// consuming a single byte of binary payload and without exceeding [`MAX_PLY_HEADER_BYTES`].
fn read_ply_header_bytes_streaming<R: BufRead>(
    reader: &mut R,
) -> Result<Vec<u8>, GaussianPlyIoError> {
    let mut header_buf = Vec::new();
    let mut line_start = 0usize;
    let mut is_first_line = true;

    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(GaussianPlyIoError::Io(e)),
        };
        if available.is_empty() {
            return Err(GaussianPlyIoError::Contract(if is_first_line {
                ContractError::InvalidMagic { expected: "ply" }
            } else {
                ContractError::MalformedHeader {
                    detail: "missing `end_header` terminator".to_string(),
                }
            }));
        }

        if let Some(rel_nl) = available.iter().position(|&b| b == b'\n') {
            let take = rel_nl + 1;
            if header_buf.len().saturating_add(take) > MAX_PLY_HEADER_BYTES {
                return Err(GaussianPlyIoError::Contract(
                    ContractError::MalformedHeader {
                        detail: "PLY header exceeds maximum allowed size".to_string(),
                    },
                ));
            }
            header_buf.extend_from_slice(&available[..take]);
            reader.consume(take);

            let line_end = header_buf.len() - 1;
            let line_bytes = if line_end > line_start && header_buf[line_end - 1] == b'\r' {
                &header_buf[line_start..line_end - 1]
            } else {
                &header_buf[line_start..line_end]
            };

            if is_first_line {
                if line_bytes != b"ply" {
                    return Err(GaussianPlyIoError::Contract(ContractError::InvalidMagic {
                        expected: "ply",
                    }));
                }
                is_first_line = false;
            } else {
                if std::str::from_utf8(line_bytes).is_err() {
                    return Err(GaussianPlyIoError::Contract(
                        ContractError::MalformedHeader {
                            detail: "PLY header is not valid ASCII/UTF-8".to_string(),
                        },
                    ));
                }
                if line_bytes == b"end_header" {
                    return Ok(header_buf);
                }
            }
            line_start = header_buf.len();
        } else {
            let take = available.len();
            if header_buf.len().saturating_add(take) > MAX_PLY_HEADER_BYTES {
                return Err(GaussianPlyIoError::Contract(
                    ContractError::MalformedHeader {
                        detail: "PLY header exceeds maximum allowed size".to_string(),
                    },
                ));
            }
            header_buf.extend_from_slice(available);
            reader.consume(take);
        }
    }
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<usize, GaussianPlyIoError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(GaussianPlyIoError::Io(e)),
        }
    }
    Ok(filled)
}

fn read_some_retry<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<usize, GaussianPlyIoError> {
    loop {
        match reader.read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(GaussianPlyIoError::Io(e)),
        }
    }
}

fn checked_vec3_f32(
    vals: [f64; 3],
    fields: [&'static str; 3],
    idx: usize,
) -> Result<[f32; 3], ContractError> {
    let mut out = [0.0f32; 3];
    for i in 0..3 {
        let vf = vals[i] as f32;
        if !vf.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: fields[i],
                index: Some(idx),
            });
        }
        out[i] = vf;
    }
    Ok(out)
}

fn checked_log_scale_f32(vals: [f64; 3], idx: usize) -> Result<[f32; 3], ContractError> {
    let mut out = [0.0f32; 3];
    for i in 0..3 {
        let vf = vals[i] as f32;
        if !vf.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "scale",
                index: Some(idx),
            });
        }
        out[i] = vf;
    }
    let _ = LogScale::new_indexed(
        [f64::from(out[0]), f64::from(out[1]), f64::from(out[2])],
        Some(idx),
    )?;
    Ok(out)
}

fn read_f32_le(bytes: &[u8], offset: usize) -> f32 {
    let arr: [u8; 4] = bytes[offset..offset + 4]
        .try_into()
        .expect("bounds checked before read");
    f32::from_le_bytes(arr)
}

fn read_f64_le(bytes: &[u8], offset: usize) -> f64 {
    let arr: [u8; 8] = bytes[offset..offset + 8]
        .try_into()
        .expect("bounds checked before read");
    f64::from_le_bytes(arr)
}

fn write_f32_le(bytes: &mut [u8], cursor: &mut usize, value: f32) {
    bytes[*cursor..*cursor + 4].copy_from_slice(&value.to_le_bytes());
    *cursor += 4;
}

fn canonical_field_label(name: &str) -> &'static str {
    match name {
        "x" => "x",
        "y" => "y",
        "z" => "z",
        "nx" => "nx",
        "ny" => "ny",
        "nz" => "nz",
        "opacity" => "opacity",
        s if s.starts_with("f_dc_") => "f_dc",
        s if s.starts_with("f_rest_") => "f_rest",
        s if s.starts_with("scale_") => "scale",
        s if s.starts_with("rot_") => "rot",
        _ => "float",
    }
}

fn push_clean_f64(out: &mut String, value: f64) {
    use std::fmt::Write as _;
    let clean = if value == 0.0 { 0.0 } else { value };
    let _ = write!(out, "{clean}");
}

fn write_mat4_tokens(out: &mut String, mat: &Mat4) {
    for col in &mat.cols {
        for &entry in col {
            out.push(' ');
            push_clean_f64(out, entry);
        }
    }
}

fn parse_finite_f64(token: &str, field: &'static str) -> Result<f64, ContractError> {
    let value = token
        .parse::<f64>()
        .map_err(|_| ContractError::MalformedHeader {
            detail: format!("invalid float `{token}` in Energon `{field}` comment"),
        })?;
    if !value.is_finite() {
        return Err(ContractError::NonFiniteValue { field, index: None });
    }
    Ok(value)
}

fn parse_mat4_tokens(tokens: &[&str], field: &'static str) -> Result<Mat4, ContractError> {
    if tokens.len() != 16 {
        return Err(ContractError::MalformedHeader {
            detail: format!(
                "energon.{field} requires 16 column-major numbers, got {}",
                tokens.len()
            ),
        });
    }
    let mut cols = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            cols[c][r] = parse_finite_f64(tokens[c * 4 + r], field)?;
        }
    }
    Ok(Mat4::from_cols(cols))
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::AxisConvention;

    #[test]
    fn frame_comments_roundtrip_bit_identically_for_nontrivial_transforms() {
        let tx = SourceTransform::from_convention(
            AxisConvention::Z_UP_RH,
            LengthUnit::Inch,
            [1.0 / 3.0, -std::f64::consts::FRAC_1_SQRT_2, 12345.6789],
        )
        .unwrap()
        .with_origin_shift([100_000.0, -250_000.5, 42.125])
        .unwrap();

        let comments = format_ply_frame_comments(&tx);
        let parsed = parse_ply_frame_comments(comments.as_bytes()).unwrap();
        assert_eq!(parsed.unit, Some(LengthUnit::Inch));
        assert_eq!(parsed.source_up, Some(SignedAxis::PosZ));
        assert_eq!(parsed.source_to_canonical, Some(tx.source_to_canonical()));
        assert_eq!(parsed.canonical_to_source, Some(tx.canonical_to_source()));
        assert_eq!(parsed.origin_shift, tx.origin_shift());

        let rebuilt = parsed.require_source_transform("test").unwrap();
        assert_eq!(rebuilt, tx);
    }

    #[test]
    fn malformed_energon_comments_are_rejected_strictly() {
        assert!(matches!(
            parse_ply_frame_comments(b"comment energon.unit parsecs\n"),
            Err(ContractError::UnsupportedUnit { .. })
        ));
        assert!(matches!(
            parse_ply_frame_comments(b"comment energon.up +W\n"),
            Err(ContractError::InvalidAxisConvention { .. })
        ));
        assert!(matches!(
            parse_ply_frame_comments(b"comment energon.source_to_canonical 1 2 3\n"),
            Err(ContractError::MalformedHeader { .. })
        ));
        assert!(matches!(
            parse_ply_frame_comments(b"comment energon.origin_shift NaN 0 0\n"),
            Err(ContractError::NonFiniteValue {
                field: "origin_shift",
                index: None
            })
        ));
        assert!(matches!(
            parse_ply_frame_comments(b"comment energon.unit m\ncomment energon.unit cm\n"),
            Err(ContractError::MalformedHeader { .. })
        ));
        assert!(matches!(
            parse_ply_frame_comments(b"comment energon.unknown_key 1\n"),
            Err(ContractError::MalformedHeader { .. })
        ));
    }
}
