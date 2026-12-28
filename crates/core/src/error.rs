//! Deterministic contract error types, stages, and machine-readable codes.

use std::fmt;

/// Pipeline stage at which a contract violation is detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContractStage {
    /// Lexical, framing, binary length, or topology index parsing.
    Parse,
    /// Asset kind or attribute schema classification (refuse to guess).
    Classify,
    /// Per-record numerical validation during import.
    Import,
    /// Operations that require physical length units (e.g. mm/cm/m thresholds).
    AbsoluteEdit,
    /// Operations that require an explicit source-to-canonical transform.
    WorldCrop,
    /// Coordinate frame or transform matrix construction/inversion.
    Transform,
    /// Standalone 3DGS/geometry attribute validation.
    Attribute,
}

impl ContractStage {
    /// Stable lowercase identifier aligned with `benchmarks/m0/manifest.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Classify => "classify",
            Self::Import => "import",
            Self::AbsoluteEdit => "absolute_edit",
            Self::WorldCrop => "world_crop",
            Self::Transform => "transform",
            Self::Attribute => "attribute",
        }
    }
}

impl fmt::Display for ContractStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured, deterministic errors for coordinate, attribute, and PLY/OBJ contracts.
#[derive(Debug, Clone, PartialEq)]
pub enum ContractError {
    Storage(crate::StorageError),
    /// Input does not begin with the required format magic header.
    InvalidMagic {
        expected: &'static str,
    },
    /// Header syntax, element declaration, or property declaration is invalid.
    MalformedHeader {
        detail: String,
    },
    /// Binary payload byte length does not match the declared header schema.
    TruncatedPayload {
        expected_bytes: usize,
        actual_bytes: usize,
    },
    /// Face or element index falls outside `[0, vertex_count)`.
    IndexOutOfBounds {
        element_index: usize,
        vertex_index: i64,
        vertex_count: usize,
    },
    /// Face arity is unsupported (M0 Mesh PLY requires triangles).
    UnsupportedFaceArity {
        face_index: usize,
        arity: usize,
    },
    /// PLY schema is ambiguous between Mesh, 3DGS, or generic point cloud; refuse to guess.
    AmbiguousPlyKind {
        vertex_properties: Vec<String>,
        has_faces: bool,
    },
    /// 3DGS SH rest-band layout is incomplete, non-sequential, or unsupported.
    InvalidShLayout {
        rest_property_count: usize,
        detail: &'static str,
    },
    /// A required numeric value is `NaN` or `±Inf`.
    NonFiniteValue {
        field: &'static str,
        index: Option<usize>,
    },
    /// Quaternion norm is below the validity threshold (`< 1e-6`).
    ZeroNormQuaternion {
        norm: f64,
        index: Option<usize>,
    },
    /// Opacity alpha is outside the open interval `(0, 1)` required for `logit`.
    InvalidOpacityRange {
        alpha: f64,
    },
    /// Scale or log-scale is non-positive, non-finite, or overflows.
    InvalidScale {
        value: f64,
        detail: &'static str,
        index: Option<usize>,
    },
    /// Direction or normal vector has near-zero norm and cannot be normalized.
    ZeroDirectionVector {
        norm: f64,
    },
    /// Physical length unit is missing; refuse to assume meters or millimeters.
    UnknownUnits {
        operation: &'static str,
    },
    /// Source-to-canonical coordinate transform is missing; refuse to guess.
    MissingTransform {
        operation: &'static str,
    },
    /// Transform linear part is singular (`|det| <= eps`) and non-invertible.
    SingularTransform {
        determinant: f64,
    },
    /// 4x4 matrix is not affine (bottom row must be `[0, 0, 0, 1]`).
    NonAffineMatrix,
    /// Provided forward/inverse transform pair does not multiply to identity.
    InverseTransformMismatch {
        max_error: f64,
    },
    /// Unit identifier string is unrecognized.
    UnsupportedUnit {
        name: String,
    },
    /// Axis convention is invalid (axes are not mutually orthogonal).
    InvalidAxisConvention {
        detail: &'static str,
    },
    /// Rotation matrix is not orthogonal (`Q^T Q != I`).
    NonOrthogonalMatrix {
        max_error: f64,
    },
}

impl ContractError {
    /// Pipeline stage at which this contract error applies.
    pub const fn stage(&self) -> ContractStage {
        match self {
            Self::Storage(_) => ContractStage::Attribute,
            Self::InvalidMagic { .. }
            | Self::MalformedHeader { .. }
            | Self::TruncatedPayload { .. }
            | Self::IndexOutOfBounds { .. }
            | Self::UnsupportedFaceArity { .. }
            | Self::UnsupportedUnit { .. } => ContractStage::Parse,
            Self::AmbiguousPlyKind { .. } | Self::InvalidShLayout { .. } => ContractStage::Classify,
            Self::NonFiniteValue { index: Some(_), .. }
            | Self::ZeroNormQuaternion { index: Some(_), .. }
            | Self::InvalidScale { index: Some(_), .. } => ContractStage::Import,
            Self::NonFiniteValue { index: None, .. }
            | Self::ZeroNormQuaternion { index: None, .. }
            | Self::InvalidOpacityRange { .. }
            | Self::InvalidScale { index: None, .. }
            | Self::ZeroDirectionVector { .. } => ContractStage::Attribute,
            Self::UnknownUnits { .. } => ContractStage::AbsoluteEdit,
            Self::MissingTransform { .. } => ContractStage::WorldCrop,
            Self::SingularTransform { .. }
            | Self::NonAffineMatrix
            | Self::InverseTransformMismatch { .. }
            | Self::InvalidAxisConvention { .. }
            | Self::NonOrthogonalMatrix { .. } => ContractStage::Transform,
        }
    }

    /// Stable machine-readable protocol error code.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Storage(e) => e.code(),
            Self::InvalidMagic { .. } => "invalid_magic",
            Self::MalformedHeader { .. } => "malformed_header",
            Self::TruncatedPayload { .. } => "truncated_payload",
            Self::IndexOutOfBounds { .. } => "index_out_of_bounds",
            Self::UnsupportedFaceArity { .. } => "unsupported_face_arity",
            Self::AmbiguousPlyKind { .. } => "ambiguous_ply_kind",
            Self::InvalidShLayout { .. } => "invalid_sh_layout",
            Self::NonFiniteValue { .. } => "non_finite_value",
            Self::ZeroNormQuaternion { .. } => "zero_norm_quaternion",
            Self::InvalidOpacityRange { .. } => "invalid_opacity_range",
            Self::InvalidScale { .. } => "invalid_scale",
            Self::ZeroDirectionVector { .. } => "zero_direction_vector",
            Self::UnknownUnits { .. } => "unit_unknown",
            Self::MissingTransform { .. } => "missing_transform",
            Self::SingularTransform { .. } => "singular_transform",
            Self::NonAffineMatrix => "non_affine_matrix",
            Self::InverseTransformMismatch { .. } => "inverse_transform_mismatch",
            Self::UnsupportedUnit { .. } => "unsupported_unit",
            Self::InvalidAxisConvention { .. } => "invalid_axis_convention",
            Self::NonOrthogonalMatrix { .. } => "non_orthogonal_matrix",
        }
    }

    /// Rejection reason label matching `benchmarks/m0/manifest.json` negative records.
    pub fn manifest_reason(&self) -> String {
        match self {
            Self::Storage(e) => e.code().into(),
            Self::InvalidMagic { .. } => "magic".to_string(),
            Self::MalformedHeader { .. } => "header".to_string(),
            Self::TruncatedPayload { .. } => "length".to_string(),
            Self::IndexOutOfBounds { .. } => "index".to_string(),
            Self::UnsupportedFaceArity { .. } => "face_arity".to_string(),
            Self::AmbiguousPlyKind { .. } => "ply_kind".to_string(),
            Self::InvalidShLayout { .. } => "sh_layout".to_string(),
            Self::NonFiniteValue { field, .. } => format!("nonfinite_{field}"),
            Self::ZeroNormQuaternion { .. } => "zero_norm".to_string(),
            Self::InvalidOpacityRange { .. } => "opacity_range".to_string(),
            Self::InvalidScale { .. } => "scale".to_string(),
            Self::ZeroDirectionVector { .. } => "zero_direction".to_string(),
            Self::UnknownUnits { .. } => "units".to_string(),
            Self::MissingTransform { .. } => "transform".to_string(),
            Self::SingularTransform { .. } => "singular_transform".to_string(),
            Self::NonAffineMatrix => "non_affine_matrix".to_string(),
            Self::InverseTransformMismatch { .. } => "inverse_mismatch".to_string(),
            Self::UnsupportedUnit { .. } => "unsupported_unit".to_string(),
            Self::InvalidAxisConvention { .. } => "axis_convention".to_string(),
            Self::NonOrthogonalMatrix { .. } => "non_orthogonal".to_string(),
        }
    }
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(e) => write!(f, "storage: {e:?}"),
            Self::InvalidMagic { expected } => {
                write!(f, "invalid file magic (expected {expected})")
            }
            Self::MalformedHeader { detail } => write!(f, "malformed header: {detail}"),
            Self::TruncatedPayload {
                expected_bytes,
                actual_bytes,
            } => write!(
                f,
                "payload length mismatch: expected {expected_bytes} bytes, got {actual_bytes}"
            ),
            Self::IndexOutOfBounds {
                element_index,
                vertex_index,
                vertex_count,
            } => write!(
                f,
                "index {vertex_index} at element {element_index} out of bounds for {vertex_count} vertices"
            ),
            Self::UnsupportedFaceArity { face_index, arity } => {
                write!(f, "unsupported face arity {arity} at face {face_index}")
            }
            Self::AmbiguousPlyKind {
                vertex_properties,
                has_faces,
            } => write!(
                f,
                "ambiguous PLY asset kind (has_faces={has_faces}, vertex_properties={vertex_properties:?}); refusing to guess"
            ),
            Self::InvalidShLayout {
                rest_property_count,
                detail,
            } => write!(
                f,
                "invalid SH layout (rest_property_count={rest_property_count}): {detail}"
            ),
            Self::NonFiniteValue { field, index } => match index {
                Some(i) => write!(f, "non-finite value in field `{field}` at record {i}"),
                None => write!(f, "non-finite value in field `{field}`"),
            },
            Self::ZeroNormQuaternion { norm, index } => match index {
                Some(i) => write!(f, "zero-norm quaternion (norm={norm}) at record {i}"),
                None => write!(f, "zero-norm quaternion (norm={norm})"),
            },
            Self::InvalidOpacityRange { alpha } => {
                write!(f, "opacity alpha {alpha} must be strictly in (0, 1)")
            }
            Self::InvalidScale {
                value,
                detail,
                index,
            } => match index {
                Some(i) => write!(f, "invalid scale value {value} at record {i}: {detail}"),
                None => write!(f, "invalid scale value {value}: {detail}"),
            },
            Self::ZeroDirectionVector { norm } => {
                write!(f, "direction/normal vector has near-zero norm ({norm})")
            }
            Self::UnknownUnits { operation } => write!(
                f,
                "unknown length units for `{operation}`; refusing to guess"
            ),
            Self::MissingTransform { operation } => write!(
                f,
                "missing source-to-canonical transform for `{operation}`; refusing to guess"
            ),
            Self::SingularTransform { determinant } => {
                write!(f, "singular transform matrix (det={determinant})")
            }
            Self::NonAffineMatrix => {
                write!(
                    f,
                    "4x4 matrix is not affine (last row must be [0, 0, 0, 1])"
                )
            }
            Self::InverseTransformMismatch { max_error } => {
                write!(
                    f,
                    "inverse transform does not match forward transform (max_error={max_error})"
                )
            }
            Self::UnsupportedUnit { name } => write!(f, "unsupported length unit `{name}`"),
            Self::InvalidAxisConvention { detail } => {
                write!(f, "invalid axis convention: {detail}")
            }
            Self::NonOrthogonalMatrix { max_error } => {
                write!(f, "matrix is not orthogonal (max_error={max_error})")
            }
        }
    }
}

impl std::error::Error for ContractError {}

impl From<crate::StorageError> for ContractError {
    fn from(error: crate::StorageError) -> Self {
        Self::Storage(error)
    }
}
