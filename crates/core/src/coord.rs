//! Canonical coordinate frame, physical units, `origin_shift`, and `SourceTransform` contracts.
//!
//! Energon's canonical coordinate frame is **glTF 2.0 right-handed `+Y up, +Z forward`**
//! in **meters (`m`)**, with an optional `origin_shift: [f64; 3]` for large-coordinate
//! precision preservation. Matrices are stored in **column-major** order and act on
//! column vectors (`M * v`), matching `benchmarks/m0/manifest.json` and `docs/03`.

use crate::error::ContractError;

/// Canonical handedness: right-handed (glTF 2.0).
pub const CANONICAL_HANDEDNESS: Handedness = Handedness::RightHanded;

/// Canonical up axis: `+Y` (glTF 2.0).
pub const CANONICAL_UP: SignedAxis = SignedAxis::PosY;

/// Canonical forward axis: `+Z` (glTF 2.0).
pub const CANONICAL_FORWARD: SignedAxis = SignedAxis::PosZ;

/// Canonical physical length unit: meters.
pub const CANONICAL_UNIT: LengthUnit = LengthUnit::Meter;

const SINGULAR_DET_EPS: f64 = 1e-15;
const AFFINE_ROW_TOL: f64 = 1e-12;
const INVERSE_PAIR_TOL: f64 = 1e-9;
const VECTOR_NORM_EPS: f64 = 1e-12;

/// Coordinate system handedness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Handedness {
    RightHanded,
    LeftHanded,
}

/// Unsigned Cartesian axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Axis {
    X,
    Y,
    Z,
}

/// Signed Cartesian unit axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignedAxis {
    PosX,
    NegX,
    PosY,
    NegY,
    PosZ,
    NegZ,
}

impl SignedAxis {
    /// Unsigned axis component.
    pub const fn axis(self) -> Axis {
        match self {
            Self::PosX | Self::NegX => Axis::X,
            Self::PosY | Self::NegY => Axis::Y,
            Self::PosZ | Self::NegZ => Axis::Z,
        }
    }

    /// Sign (`+1.0` or `-1.0`).
    pub const fn sign(self) -> f64 {
        match self {
            Self::PosX | Self::PosY | Self::PosZ => 1.0,
            Self::NegX | Self::NegY | Self::NegZ => -1.0,
        }
    }

    /// Unit vector in Cartesian coordinates.
    pub const fn unit_vec(self) -> [f64; 3] {
        match self {
            Self::PosX => [1.0, 0.0, 0.0],
            Self::NegX => [-1.0, 0.0, 0.0],
            Self::PosY => [0.0, 1.0, 0.0],
            Self::NegY => [0.0, -1.0, 0.0],
            Self::PosZ => [0.0, 0.0, 1.0],
            Self::NegZ => [0.0, 0.0, -1.0],
        }
    }

    /// Stable string label (`"+X"`, `"-X"`, `"+Y"`, `"-Y"`, `"+Z"`, `"-Z"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PosX => "+X",
            Self::NegX => "-X",
            Self::PosY => "+Y",
            Self::NegY => "-Y",
            Self::PosZ => "+Z",
            Self::NegZ => "-Z",
        }
    }

    /// Parse a signed axis strictly without guessing.
    pub fn from_str_strict(s: &str) -> Result<Self, ContractError> {
        match s {
            "+X" => Ok(Self::PosX),
            "-X" => Ok(Self::NegX),
            "+Y" => Ok(Self::PosY),
            "-Y" => Ok(Self::NegY),
            "+Z" => Ok(Self::PosZ),
            "-Z" => Ok(Self::NegZ),
            _ => Err(ContractError::InvalidAxisConvention {
                detail: "expected one of +X, -X, +Y, -Y, +Z, -Z",
            }),
        }
    }
}

/// Explicit physical length unit. Never guessed when missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LengthUnit {
    Meter,
    Centimeter,
    Millimeter,
    Micrometer,
    Kilometer,
    Inch,
    Foot,
}

impl LengthUnit {
    /// Exact conversion factor to canonical meters (`value_m = value_unit * meters_per_unit()`).
    pub const fn meters_per_unit(self) -> f64 {
        match self {
            Self::Meter => 1.0,
            Self::Centimeter => 0.01,
            Self::Millimeter => 0.001,
            Self::Micrometer => 1e-6,
            Self::Kilometer => 1000.0,
            Self::Inch => 0.0254,
            Self::Foot => 0.3048,
        }
    }

    /// Stable unit symbol.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Meter => "m",
            Self::Centimeter => "cm",
            Self::Millimeter => "mm",
            Self::Micrometer => "um",
            Self::Kilometer => "km",
            Self::Inch => "in",
            Self::Foot => "ft",
        }
    }

    /// Strictly parse a unit symbol. Rejects unknown or empty unit strings.
    pub fn from_str_strict(name: &str) -> Result<Self, ContractError> {
        match name {
            "m" | "meter" | "meters" => Ok(Self::Meter),
            "cm" | "centimeter" | "centimeters" => Ok(Self::Centimeter),
            "mm" | "millimeter" | "millimeters" => Ok(Self::Millimeter),
            "um" | "µm" | "micrometer" | "micrometers" => Ok(Self::Micrometer),
            "km" | "kilometer" | "kilometers" => Ok(Self::Kilometer),
            "in" | "inch" | "inches" => Ok(Self::Inch),
            "ft" | "foot" | "feet" => Ok(Self::Foot),
            _ => Err(ContractError::UnsupportedUnit {
                name: name.to_string(),
            }),
        }
    }

    /// Convert a finite scalar length into another unit.
    pub fn convert_to(self, value: f64, target: Self) -> Result<f64, ContractError> {
        if !value.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "length",
                index: None,
            });
        }
        Ok(value * (self.meters_per_unit() / target.meters_per_unit()))
    }
}

/// Explicit signed axis permutation mapping source basis vectors `(X, Y, Z)` into canonical space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AxisConvention {
    source_x_in_canonical: SignedAxis,
    source_y_in_canonical: SignedAxis,
    source_z_in_canonical: SignedAxis,
}

impl AxisConvention {
    /// glTF 2.0 / Energon canonical frame: right-handed `+Y up, +Z forward`.
    pub const CANONICAL_Y_UP_RH: Self = Self {
        source_x_in_canonical: SignedAxis::PosX,
        source_y_in_canonical: SignedAxis::PosY,
        source_z_in_canonical: SignedAxis::PosZ,
    };

    /// Right-handed `+Z up` frame matching `benchmarks/m0` `room` (`(x, y, z) -> (x, z, -y)`).
    pub const Z_UP_RH: Self = Self {
        source_x_in_canonical: SignedAxis::PosX,
        source_y_in_canonical: SignedAxis::NegZ,
        source_z_in_canonical: SignedAxis::PosY,
    };

    /// OpenCV / COLMAP right-handed `+Y down, +Z forward` frame (`(x, y, z) -> (x, -y, -z)`).
    pub const OPENCV_Y_DOWN_Z_FWD_RH: Self = Self {
        source_x_in_canonical: SignedAxis::PosX,
        source_y_in_canonical: SignedAxis::NegY,
        source_z_in_canonical: SignedAxis::NegZ,
    };

    /// Left-handed `+Y up, +Z forward` frame (e.g. Unity): `(x, y, z) -> (x, y, -z)` (`det = -1`).
    pub const Y_UP_LH: Self = Self {
        source_x_in_canonical: SignedAxis::PosX,
        source_y_in_canonical: SignedAxis::PosY,
        source_z_in_canonical: SignedAxis::NegZ,
    };

    /// Left-handed `+Z up` frame (e.g. X-right, Y-forward, Z-up mirrored): `(x, y, z) -> (x, z, y)` (`det = -1`).
    pub const Z_UP_LH: Self = Self {
        source_x_in_canonical: SignedAxis::PosX,
        source_y_in_canonical: SignedAxis::PosZ,
        source_z_in_canonical: SignedAxis::PosY,
    };

    /// Construct and validate an arbitrary signed axis permutation.
    pub fn new(
        source_x_in_canonical: SignedAxis,
        source_y_in_canonical: SignedAxis,
        source_z_in_canonical: SignedAxis,
    ) -> Result<Self, ContractError> {
        let ax = source_x_in_canonical.axis();
        let ay = source_y_in_canonical.axis();
        let az = source_z_in_canonical.axis();
        if ax == ay || ax == az || ay == az {
            return Err(ContractError::InvalidAxisConvention {
                detail: "source X, Y, Z axes must map to three distinct canonical axes",
            });
        }
        Ok(Self {
            source_x_in_canonical,
            source_y_in_canonical,
            source_z_in_canonical,
        })
    }

    /// Exact orthogonal signed-permutation matrix (`source -> canonical`).
    pub const fn rotation_matrix(self) -> Mat3 {
        Mat3::from_cols([
            self.source_x_in_canonical.unit_vec(),
            self.source_y_in_canonical.unit_vec(),
            self.source_z_in_canonical.unit_vec(),
        ])
    }

    /// Handedness of the source coordinate frame relative to the right-handed canonical frame.
    pub fn handedness(self) -> Handedness {
        if self.rotation_matrix().determinant() >= 0.0 {
            Handedness::RightHanded
        } else {
            Handedness::LeftHanded
        }
    }

    /// True if mapping from source to canonical involves a reflection (`det == -1`).
    pub fn is_reflection(self) -> bool {
        self.handedness() == Handedness::LeftHanded
    }

    /// Which signed axis in the source frame points toward canonical `+Y` (up).
    pub const fn source_up_axis(self) -> SignedAxis {
        match (
            self.source_x_in_canonical,
            self.source_y_in_canonical,
            self.source_z_in_canonical,
        ) {
            (SignedAxis::PosY, _, _) => SignedAxis::PosX,
            (SignedAxis::NegY, _, _) => SignedAxis::NegX,
            (_, SignedAxis::PosY, _) => SignedAxis::PosY,
            (_, SignedAxis::NegY, _) => SignedAxis::NegY,
            (_, _, SignedAxis::PosY) => SignedAxis::PosZ,
            (_, _, SignedAxis::NegY) => SignedAxis::NegZ,
            _ => SignedAxis::PosY,
        }
    }
}

/// Column-major 3x3 matrix (`cols[col][row]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat3 {
    pub cols: [[f64; 3]; 3],
}

impl Mat3 {
    pub const IDENTITY: Self = Self {
        cols: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };

    pub const fn from_cols(cols: [[f64; 3]; 3]) -> Self {
        Self { cols }
    }

    pub const fn from_rows(rows: [[f64; 3]; 3]) -> Self {
        Self {
            cols: [
                [rows[0][0], rows[1][0], rows[2][0]],
                [rows[0][1], rows[1][1], rows[2][1]],
                [rows[0][2], rows[1][2], rows[2][2]],
            ],
        }
    }

    pub const fn from_diagonal(d: [f64; 3]) -> Self {
        Self {
            cols: [[d[0], 0.0, 0.0], [0.0, d[1], 0.0], [0.0, 0.0, d[2]]],
        }
    }

    pub const fn at(&self, row: usize, col: usize) -> f64 {
        self.cols[col][row]
    }

    pub const fn col(&self, col: usize) -> [f64; 3] {
        self.cols[col]
    }

    pub const fn row(&self, row: usize) -> [f64; 3] {
        [self.cols[0][row], self.cols[1][row], self.cols[2][row]]
    }

    pub fn is_finite(&self) -> bool {
        self.cols.iter().flatten().all(|v| v.is_finite())
    }

    /// Maximum absolute entry `max_{i,j} |M_{i,j}|`.
    pub fn max_abs(&self) -> f64 {
        let mut max_val = 0.0_f64;
        for col in &self.cols {
            for &v in col {
                max_val = max_val.max(v.abs());
            }
        }
        max_val
    }

    pub const fn transpose(&self) -> Self {
        Self {
            cols: [
                [self.cols[0][0], self.cols[1][0], self.cols[2][0]],
                [self.cols[0][1], self.cols[1][1], self.cols[2][1]],
                [self.cols[0][2], self.cols[1][2], self.cols[2][2]],
            ],
        }
    }

    pub fn scale(&self, s: f64) -> Self {
        Self {
            cols: [
                [
                    self.cols[0][0] * s,
                    self.cols[0][1] * s,
                    self.cols[0][2] * s,
                ],
                [
                    self.cols[1][0] * s,
                    self.cols[1][1] * s,
                    self.cols[1][2] * s,
                ],
                [
                    self.cols[2][0] * s,
                    self.cols[2][1] * s,
                    self.cols[2][2] * s,
                ],
            ],
        }
    }

    pub fn negate(&self) -> Self {
        self.scale(-1.0)
    }

    pub fn mul_vec3(&self, v: [f64; 3]) -> [f64; 3] {
        [
            self.cols[0][0] * v[0] + self.cols[1][0] * v[1] + self.cols[2][0] * v[2],
            self.cols[0][1] * v[0] + self.cols[1][1] * v[1] + self.cols[2][1] * v[2],
            self.cols[0][2] * v[0] + self.cols[1][2] * v[1] + self.cols[2][2] * v[2],
        ]
    }

    pub fn mul_mat(&self, rhs: &Self) -> Self {
        Self {
            cols: [
                self.mul_vec3(rhs.cols[0]),
                self.mul_vec3(rhs.cols[1]),
                self.mul_vec3(rhs.cols[2]),
            ],
        }
    }

    pub fn determinant(&self) -> f64 {
        dot3(self.cols[0], cross3(self.cols[1], self.cols[2]))
    }

    pub fn try_inverse(&self) -> Result<Self, ContractError> {
        if !self.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "matrix",
                index: None,
            });
        }
        let scale = self.max_abs();
        if !scale.is_finite() || scale == 0.0 {
            return Err(ContractError::SingularTransform { determinant: 0.0 });
        }

        // Normalize matrix scale before computing cofactors and determinant so valid
        // micrometer (`1e-6`) or extreme uniform scales do not trip absolute det thresholds.
        let norm = self.scale(1.0 / scale);
        let c0 = norm.cols[0];
        let c1 = norm.cols[1];
        let c2 = norm.cols[2];
        let r0 = cross3(c1, c2);
        let r1 = cross3(c2, c0);
        let r2 = cross3(c0, c1);
        let det_norm = dot3(c0, r0);
        if !det_norm.is_finite() || det_norm.abs() <= SINGULAR_DET_EPS {
            return Err(ContractError::SingularTransform {
                determinant: self.determinant(),
            });
        }

        let inv_det_norm = 1.0 / det_norm;
        let inv_norm = Self::from_rows([
            [
                r0[0] * inv_det_norm,
                r0[1] * inv_det_norm,
                r0[2] * inv_det_norm,
            ],
            [
                r1[0] * inv_det_norm,
                r1[1] * inv_det_norm,
                r1[2] * inv_det_norm,
            ],
            [
                r2[0] * inv_det_norm,
                r2[1] * inv_det_norm,
                r2[2] * inv_det_norm,
            ],
        ]);
        let inv = inv_norm.scale(1.0 / scale);
        if !inv.is_finite() {
            return Err(ContractError::SingularTransform {
                determinant: self.determinant(),
            });
        }
        Ok(inv)
    }

    /// Maximum elementwise absolute difference `max |self - other|`.
    pub fn max_abs_diff(&self, other: &Self) -> f64 {
        let mut max_err = 0.0_f64;
        for c in 0..3 {
            for r in 0..3 {
                max_err = max_err.max((self.cols[c][r] - other.cols[c][r]).abs());
            }
        }
        max_err
    }

    /// Orthogonality error `max |Q^T Q - I|`.
    pub fn orthogonality_error(&self) -> f64 {
        self.transpose().mul_mat(self).max_abs_diff(&Self::IDENTITY)
    }

    /// True if `self` is orthogonal (`Q^T Q == I`) within `tol`.
    pub fn is_orthogonal(&self, tol: f64) -> bool {
        self.is_finite() && self.orthogonality_error() <= tol
    }

    /// If `self = s * Q` with uniform positive scale `s > 0` and orthogonal `Q in O(3)`,
    /// returns `Some((s, Q))`.
    pub fn extract_similarity(&self, tol: f64) -> Option<(f64, Self)> {
        if !self.is_finite() {
            return None;
        }
        let s0 = norm3(self.cols[0]);
        let s1 = norm3(self.cols[1]);
        let s2 = norm3(self.cols[2]);
        let s = (s0 + s1 + s2) / 3.0;
        if !s.is_finite() || s <= f64::MIN_POSITIVE {
            return None;
        }
        let scale_tol = tol * s;
        if (s0 - s).abs() > scale_tol || (s1 - s).abs() > scale_tol || (s2 - s).abs() > scale_tol {
            return None;
        }
        let q = self.scale(1.0 / s);
        if q.is_orthogonal(tol) {
            Some((s, q))
        } else {
            None
        }
    }

    /// Deterministic, scale-invariant 3x3 SVD `A = U * diag(sigma) * V^T` with
    /// `sigma[0] >= sigma[1] >= sigma[2] >= 0`, `det(V) = +1`, and `U in O(3)`
    /// (`det(U) = sign(det(A))` when invertible).
    pub fn svd_3x3(&self) -> Result<(Self, [f64; 3], Self), ContractError> {
        if !self.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "matrix",
                index: None,
            });
        }
        let scale = self.max_abs();
        if !scale.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "matrix",
                index: None,
            });
        }
        if scale == 0.0 {
            return Ok((Self::IDENTITY, [0.0; 3], Self::IDENTITY));
        }

        // Normalize `M = self / scale` so `M^T M` is O(1) across arbitrarily small or large scales.
        let m = self.scale(1.0 / scale);
        let ata = m.transpose().mul_mat(&m);
        let (eigenvalues, mut v) = jacobi_symmetric_3x3(&ata);

        // Sort eigenvalues descending.
        let mut order = [0usize, 1, 2];
        if eigenvalues[order[0]] < eigenvalues[order[1]] {
            order.swap(0, 1);
        }
        if eigenvalues[order[1]] < eigenvalues[order[2]] {
            order.swap(1, 2);
        }
        if eigenvalues[order[0]] < eigenvalues[order[1]] {
            order.swap(0, 1);
        }

        let sigma_norm = [
            eigenvalues[order[0]].max(0.0).sqrt(),
            eigenvalues[order[1]].max(0.0).sqrt(),
            eigenvalues[order[2]].max(0.0).sqrt(),
        ];
        v = Self::from_cols([v.col(order[0]), v.col(order[1]), v.col(order[2])]);
        if v.determinant() < 0.0 {
            let c2 = v.col(2);
            v.cols[2] = [-c2[0], -c2[1], -c2[2]];
        }

        let eps = 1e-12 * sigma_norm[0];
        let mut u_cols = [[0.0; 3]; 3];

        if sigma_norm[0] == 0.0 {
            return Ok((Self::IDENTITY, [0.0; 3], v));
        }

        u_cols[0] = normalize3_unchecked(m.mul_vec3(v.col(0)));

        if sigma_norm[1] > eps {
            let raw_u1 = m.mul_vec3(v.col(1));
            let proj = dot3(raw_u1, u_cols[0]);
            let orth = [
                raw_u1[0] - proj * u_cols[0][0],
                raw_u1[1] - proj * u_cols[0][1],
                raw_u1[2] - proj * u_cols[0][2],
            ];
            u_cols[1] = if norm3(orth) > 1e-12 * sigma_norm[1] {
                normalize3_unchecked(orth)
            } else {
                arbitrary_unit_perpendicular(u_cols[0])
            };
        } else {
            u_cols[1] = arbitrary_unit_perpendicular(u_cols[0]);
        }

        let mut u2 = normalize3_unchecked(cross3(u_cols[0], u_cols[1]));
        if sigma_norm[2] > eps {
            let raw_u2 = m.mul_vec3(v.col(2));
            if dot3(raw_u2, u2) < 0.0 {
                u2 = [-u2[0], -u2[1], -u2[2]];
            }
        } else if m.determinant() < 0.0 {
            u2 = [-u2[0], -u2[1], -u2[2]];
        }
        u_cols[2] = u2;

        let sigma = [
            sigma_norm[0] * scale,
            sigma_norm[1] * scale,
            sigma_norm[2] * scale,
        ];
        if !sigma.iter().all(|v| v.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "singular_values",
                index: None,
            });
        }

        Ok((Self::from_cols(u_cols), sigma, v))
    }

    /// Polar decomposition `A = Q * S` where `Q in O(3)` (`det(Q) = sign(det(A))`) and `S` is
    /// symmetric positive-semidefinite.
    pub fn polar_decomposition(&self) -> Result<(Self, Self), ContractError> {
        let (u, sigma, v) = self.svd_3x3()?;
        let vt = v.transpose();
        let q = u.mul_mat(&vt);
        let s = v.mul_mat(&Self::from_diagonal(sigma)).mul_mat(&vt);
        Ok((q, s))
    }
}

/// Column-major 4x4 affine matrix (`cols[col][row]`), matching `benchmarks/m0/manifest.json`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4 {
    pub cols: [[f64; 4]; 4],
}

impl Mat4 {
    pub const IDENTITY: Self = Self {
        cols: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    pub const fn from_cols(cols: [[f64; 4]; 4]) -> Self {
        Self { cols }
    }

    pub const fn from_linear_translation(linear: Mat3, translation: [f64; 3]) -> Self {
        Self {
            cols: [
                [linear.cols[0][0], linear.cols[0][1], linear.cols[0][2], 0.0],
                [linear.cols[1][0], linear.cols[1][1], linear.cols[1][2], 0.0],
                [linear.cols[2][0], linear.cols[2][1], linear.cols[2][2], 0.0],
                [translation[0], translation[1], translation[2], 1.0],
            ],
        }
    }

    pub const fn linear(&self) -> Mat3 {
        Mat3::from_cols([
            [self.cols[0][0], self.cols[0][1], self.cols[0][2]],
            [self.cols[1][0], self.cols[1][1], self.cols[1][2]],
            [self.cols[2][0], self.cols[2][1], self.cols[2][2]],
        ])
    }

    pub const fn translation(&self) -> [f64; 3] {
        [self.cols[3][0], self.cols[3][1], self.cols[3][2]]
    }

    pub fn is_finite(&self) -> bool {
        self.cols.iter().flatten().all(|v| v.is_finite())
    }

    /// Maximum absolute entry `max_{i,j} |M_{i,j}|`.
    pub fn max_abs(&self) -> f64 {
        let mut max_val = 0.0_f64;
        for col in &self.cols {
            for &v in col {
                max_val = max_val.max(v.abs());
            }
        }
        max_val
    }

    pub fn is_affine(&self, tol: f64) -> bool {
        self.is_finite()
            && self.cols[0][3].abs() <= tol
            && self.cols[1][3].abs() <= tol
            && self.cols[2][3].abs() <= tol
            && (self.cols[3][3] - 1.0).abs() <= tol
    }

    /// Transform a 3D point (`w = 1`).
    pub fn mul_point3(&self, p: [f64; 3]) -> [f64; 3] {
        [
            self.cols[0][0] * p[0]
                + self.cols[1][0] * p[1]
                + self.cols[2][0] * p[2]
                + self.cols[3][0],
            self.cols[0][1] * p[0]
                + self.cols[1][1] * p[1]
                + self.cols[2][1] * p[2]
                + self.cols[3][1],
            self.cols[0][2] * p[0]
                + self.cols[1][2] * p[1]
                + self.cols[2][2] * p[2]
                + self.cols[3][2],
        ]
    }

    /// Transform a 3D free vector (`w = 0`).
    pub fn mul_vec3(&self, v: [f64; 3]) -> [f64; 3] {
        self.linear().mul_vec3(v)
    }

    pub fn mul_mat(&self, rhs: &Self) -> Self {
        let mut cols = [[0.0; 4]; 4];
        for (c, col_out) in cols.iter_mut().enumerate() {
            for (r, slot) in col_out.iter_mut().enumerate() {
                *slot = self.cols[0][r] * rhs.cols[c][0]
                    + self.cols[1][r] * rhs.cols[c][1]
                    + self.cols[2][r] * rhs.cols[c][2]
                    + self.cols[3][r] * rhs.cols[c][3];
            }
        }
        Self { cols }
    }

    /// Invert an affine 4x4 matrix. Rejects non-affine or singular matrices.
    pub fn try_inverse_affine(&self) -> Result<Self, ContractError> {
        if !self.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "matrix",
                index: None,
            });
        }
        if !self.is_affine(AFFINE_ROW_TOL) {
            return Err(ContractError::NonAffineMatrix);
        }
        let inv_lin = self.linear().try_inverse()?;
        let t = self.translation();
        let inv_t = inv_lin.mul_vec3([-t[0], -t[1], -t[2]]);
        if !inv_t.iter().all(|v| v.is_finite()) {
            return Err(ContractError::SingularTransform {
                determinant: self.linear().determinant(),
            });
        }
        Ok(Self::from_linear_translation(inv_lin, inv_t))
    }

    pub fn max_abs_diff(&self, other: &Self) -> f64 {
        let mut max_err = 0.0_f64;
        for c in 0..4 {
            for r in 0..4 {
                max_err = max_err.max((self.cols[c][r] - other.cols[c][r]).abs());
            }
        }
        max_err
    }
}

/// Complete, validated coordinate transform between an asset's source frame and Energon's
/// canonical frame (right-handed `+Y up`, meters, with optional `origin_shift`).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceTransform {
    source_to_canonical: Mat4,
    canonical_to_source: Mat4,
    linear: Mat3,
    linear_inv: Mat3,
    normal_matrix: Mat3,
    inv_normal_matrix: Mat3,
    unit: LengthUnit,
    source_up: SignedAxis,
    origin_shift: [f64; 3],
}

impl SourceTransform {
    /// Identity transform in canonical right-handed `+Y up` meters with zero origin shift.
    pub fn identity() -> Self {
        Self {
            source_to_canonical: Mat4::IDENTITY,
            canonical_to_source: Mat4::IDENTITY,
            linear: Mat3::IDENTITY,
            linear_inv: Mat3::IDENTITY,
            normal_matrix: Mat3::IDENTITY,
            inv_normal_matrix: Mat3::IDENTITY,
            unit: CANONICAL_UNIT,
            source_up: CANONICAL_UP,
            origin_shift: [0.0; 3],
        }
    }

    /// Build a `SourceTransform` from an explicit axis convention, physical length unit,
    /// and translation in canonical meters.
    pub fn from_convention(
        convention: AxisConvention,
        unit: LengthUnit,
        canonical_translation_m: [f64; 3],
    ) -> Result<Self, ContractError> {
        ensure_finite_vec3(canonical_translation_m, "translation")?;
        let linear = convention.rotation_matrix().scale(unit.meters_per_unit());
        let forward = Mat4::from_linear_translation(linear, canonical_translation_m);
        Self::from_matrix(forward, unit, convention.source_up_axis())
    }

    /// Build a `SourceTransform` from an explicit column-major affine matrix `source -> canonical`.
    pub fn from_matrix(
        source_to_canonical: Mat4,
        unit: LengthUnit,
        source_up: SignedAxis,
    ) -> Result<Self, ContractError> {
        let canonical_to_source = source_to_canonical.try_inverse_affine()?;
        let linear = source_to_canonical.linear();
        let linear_inv = canonical_to_source.linear();
        let normal_matrix = linear_inv.transpose();
        let inv_normal_matrix = linear.transpose();
        Ok(Self {
            source_to_canonical,
            canonical_to_source,
            linear,
            linear_inv,
            normal_matrix,
            inv_normal_matrix,
            unit,
            source_up,
            origin_shift: [0.0; 3],
        })
    }

    /// Build a `SourceTransform` from an explicit `(source_to_canonical, canonical_to_source)`
    /// pair (such as in `benchmarks/m0/manifest.json`), verifying they are exact inverses.
    pub fn from_matrix_pair(
        source_to_canonical: Mat4,
        canonical_to_source: Mat4,
        unit: LengthUnit,
        source_up: SignedAxis,
    ) -> Result<Self, ContractError> {
        let built = Self::from_matrix(source_to_canonical, unit, source_up)?;
        if !canonical_to_source.is_affine(AFFINE_ROW_TOL) {
            return Err(ContractError::NonAffineMatrix);
        }
        let prod_fwd = source_to_canonical.mul_mat(&canonical_to_source);
        let prod_inv = canonical_to_source.mul_mat(&source_to_canonical);
        let err = prod_fwd
            .max_abs_diff(&Mat4::IDENTITY)
            .max(prod_inv.max_abs_diff(&Mat4::IDENTITY));
        if err > INVERSE_PAIR_TOL {
            return Err(ContractError::InverseTransformMismatch { max_error: err });
        }
        Ok(Self {
            canonical_to_source,
            ..built
        })
    }

    /// Attach a canonical-space `origin_shift: [f64; 3]` (meters) for large-coordinate precision.
    pub fn with_origin_shift(mut self, origin_shift: [f64; 3]) -> Result<Self, ContractError> {
        ensure_finite_vec3(origin_shift, "origin_shift")?;
        self.origin_shift = origin_shift;
        Ok(self)
    }

    pub const fn source_to_canonical(&self) -> Mat4 {
        self.source_to_canonical
    }

    pub const fn canonical_to_source(&self) -> Mat4 {
        self.canonical_to_source
    }

    pub const fn linear(&self) -> Mat3 {
        self.linear
    }

    pub const fn linear_inv(&self) -> Mat3 {
        self.linear_inv
    }

    pub const fn normal_matrix(&self) -> Mat3 {
        self.normal_matrix
    }

    pub const fn unit(&self) -> LengthUnit {
        self.unit
    }

    pub const fn source_up(&self) -> SignedAxis {
        self.source_up
    }

    pub const fn origin_shift(&self) -> [f64; 3] {
        self.origin_shift
    }

    /// Determinant of the 3x3 linear part of `source_to_canonical`.
    pub fn linear_det(&self) -> f64 {
        self.linear.determinant()
    }

    /// True if the source frame is left-handed relative to canonical (`det(linear) < 0`).
    pub fn flips_handedness(&self) -> bool {
        self.linear_det() < 0.0
    }

    /// Handedness of the source frame.
    pub fn source_handedness(&self) -> Handedness {
        if self.flips_handedness() {
            Handedness::LeftHanded
        } else {
            Handedness::RightHanded
        }
    }

    /// If the linear transform is a uniform similarity `s * Q` (`s > 0`, `Q in O(3)`),
    /// returns `Some((s, Q))`.
    pub fn similarity_decomposition(&self) -> Option<(f64, Mat3)> {
        self.linear.extract_similarity(1e-9)
    }

    /// Transform a point from source coordinates to canonical world meters (`p_world = M * p_src`).
    pub fn source_to_world_point(&self, p: [f64; 3]) -> Result<[f64; 3], ContractError> {
        ensure_finite_vec3(p, "point")?;
        Ok(self.source_to_canonical.mul_point3(p))
    }

    /// Transform a point from canonical world meters back to source coordinates.
    pub fn world_to_source_point(&self, p: [f64; 3]) -> Result<[f64; 3], ContractError> {
        ensure_finite_vec3(p, "point")?;
        Ok(self.canonical_to_source.mul_point3(p))
    }

    /// Transform a point from source coordinates into origin-shifted canonical meters
    /// (`p_shifted = M * p_src - origin_shift`), avoiding `f32` precision loss on large coordinates.
    pub fn source_to_shifted_point(&self, p: [f64; 3]) -> Result<[f64; 3], ContractError> {
        let w = self.source_to_world_point(p)?;
        Ok([
            w[0] - self.origin_shift[0],
            w[1] - self.origin_shift[1],
            w[2] - self.origin_shift[2],
        ])
    }

    /// Restore an origin-shifted canonical point back to source coordinates.
    pub fn shifted_to_source_point(&self, p: [f64; 3]) -> Result<[f64; 3], ContractError> {
        ensure_finite_vec3(p, "point")?;
        let world = [
            p[0] + self.origin_shift[0],
            p[1] + self.origin_shift[1],
            p[2] + self.origin_shift[2],
        ];
        self.world_to_source_point(world)
    }

    /// Transform a free displacement vector (`w = 0`) from source to canonical world meters.
    pub fn source_to_world_vector(&self, v: [f64; 3]) -> Result<[f64; 3], ContractError> {
        ensure_finite_vec3(v, "vector")?;
        Ok(self.linear.mul_vec3(v))
    }

    /// Transform a free displacement vector (`w = 0`) from canonical world meters to source.
    pub fn world_to_source_vector(&self, v: [f64; 3]) -> Result<[f64; 3], ContractError> {
        ensure_finite_vec3(v, "vector")?;
        Ok(self.linear_inv.mul_vec3(v))
    }

    /// Transform a surface normal from source to canonical using the covariant inverse-transpose
    /// `normalize((A^{-1})^T * n)`. Preserves outward orientation even under reflections (`det < 0`);
    /// pair with [`Self::transform_triangle_winding`] so triangle winding stays consistent.
    pub fn source_to_world_normal(&self, n: [f64; 3]) -> Result<[f64; 3], ContractError> {
        let unit_n = normalize3(n)?;
        let scale = self.normal_matrix.max_abs();
        let transformed = self.normal_matrix.scale(1.0 / scale).mul_vec3(unit_n);
        normalize3(transformed)
    }

    /// Transform a surface normal from canonical back to source using `normalize(A^T * n)`.
    pub fn world_to_source_normal(&self, n: [f64; 3]) -> Result<[f64; 3], ContractError> {
        let unit_n = normalize3(n)?;
        let scale = self.inv_normal_matrix.max_abs();
        let transformed = self.inv_normal_matrix.scale(1.0 / scale).mul_vec3(unit_n);
        normalize3(transformed)
    }

    /// Adjust triangle face winding when crossing between left-handed and right-handed frames.
    /// Swaps `[i0, i1, i2]` to `[i0, i2, i1]` iff `det(linear) < 0`.
    pub fn transform_triangle_winding(&self, tri: [u32; 3]) -> [u32; 3] {
        if self.flips_handedness() {
            [tri[0], tri[2], tri[1]]
        } else {
            tri
        }
    }

    /// Conjugate a rigid/affine transform expressed in source space into canonical space:
    /// `T_world = M * T_source * M^{-1}`.
    pub fn transform_frame_to_world(&self, frame_in_source: Mat4) -> Result<Mat4, ContractError> {
        if !frame_in_source.is_affine(AFFINE_ROW_TOL) {
            return Err(ContractError::NonAffineMatrix);
        }
        Ok(self
            .source_to_canonical
            .mul_mat(&frame_in_source)
            .mul_mat(&self.canonical_to_source))
    }

    /// Conjugate a rigid/affine transform expressed in canonical space back into source space:
    /// `T_source = M^{-1} * T_world * M`.
    pub fn transform_frame_to_source(&self, frame_in_world: Mat4) -> Result<Mat4, ContractError> {
        if !frame_in_world.is_affine(AFFINE_ROW_TOL) {
            return Err(ContractError::NonAffineMatrix);
        }
        Ok(self
            .canonical_to_source
            .mul_mat(&frame_in_world)
            .mul_mat(&self.source_to_canonical))
    }
}

/// Optional source frame metadata attached to an imported asset.
///
/// Enforces Energon's strict **refuse-to-guess** contract: missing units or missing transforms
/// are represented explicitly as `None` and rejected by operations that require them.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameMetadata {
    pub unit: Option<LengthUnit>,
    pub source_up: Option<SignedAxis>,
    pub source_to_canonical: Option<Mat4>,
    pub canonical_to_source: Option<Mat4>,
    pub origin_shift: [f64; 3],
}

impl FrameMetadata {
    /// Complete canonical world metadata (meters, `+Y up`, identity transform).
    pub fn canonical_world() -> Self {
        Self {
            unit: Some(CANONICAL_UNIT),
            source_up: Some(CANONICAL_UP),
            source_to_canonical: Some(Mat4::IDENTITY),
            canonical_to_source: Some(Mat4::IDENTITY),
            origin_shift: [0.0; 3],
        }
    }

    /// Metadata with missing units (`unit_unspecified` negative fixture pattern).
    pub fn unit_unspecified(source_up: SignedAxis) -> Self {
        Self {
            unit: None,
            source_up: Some(source_up),
            source_to_canonical: None,
            canonical_to_source: None,
            origin_shift: [0.0; 3],
        }
    }

    /// Metadata with known unit and up axis, but missing transform (`transform_unspecified` pattern).
    pub fn transform_unspecified(unit: LengthUnit, source_up: SignedAxis) -> Self {
        Self {
            unit: Some(unit),
            source_up: Some(source_up),
            source_to_canonical: None,
            canonical_to_source: None,
            origin_shift: [0.0; 3],
        }
    }

    /// Require explicit length units for an absolute physical-dimension operation.
    pub fn require_unit(&self, operation: &'static str) -> Result<LengthUnit, ContractError> {
        self.unit.ok_or(ContractError::UnknownUnits { operation })
    }

    /// Require a complete, validated `SourceTransform` for world-space operations or export.
    pub fn require_source_transform(
        &self,
        operation: &'static str,
    ) -> Result<SourceTransform, ContractError> {
        let unit = self.require_unit(operation)?;
        let Some(forward) = self.source_to_canonical else {
            return Err(ContractError::MissingTransform { operation });
        };
        let up = self.source_up.unwrap_or(CANONICAL_UP);
        let tx = match self.canonical_to_source {
            Some(inverse) => SourceTransform::from_matrix_pair(forward, inverse, unit, up)?,
            None => SourceTransform::from_matrix(forward, unit, up)?,
        };
        tx.with_origin_shift(self.origin_shift)
    }
}

/// Exact 3D dot product.
pub fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Exact 3D cross product.
pub fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Euclidean norm of a 3D vector.
pub fn norm3(v: [f64; 3]) -> f64 {
    dot3(v, v).sqrt()
}

/// Normalize a 3D vector strictly, rejecting non-finite or near-zero vectors.
pub fn normalize3(v: [f64; 3]) -> Result<[f64; 3], ContractError> {
    ensure_finite_vec3(v, "vector")?;
    let n = norm3(v);
    if !n.is_finite() || n <= VECTOR_NORM_EPS {
        return Err(ContractError::ZeroDirectionVector { norm: n });
    }
    Ok([v[0] / n, v[1] / n, v[2] / n])
}

fn ensure_finite_vec3(v: [f64; 3], field: &'static str) -> Result<(), ContractError> {
    if v.iter().all(|x| x.is_finite()) {
        Ok(())
    } else {
        Err(ContractError::NonFiniteValue { field, index: None })
    }
}

fn normalize3_unchecked(v: [f64; 3]) -> [f64; 3] {
    let n = norm3(v);
    [v[0] / n, v[1] / n, v[2] / n]
}

fn arbitrary_unit_perpendicular(u: [f64; 3]) -> [f64; 3] {
    let candidate = if u[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    normalize3_unchecked(cross3(u, candidate))
}

/// Deterministic symmetric 3x3 Jacobi eigendecomposition: `A = V * diag(lambda) * V^T`.
fn jacobi_symmetric_3x3(mat: &Mat3) -> ([f64; 3], Mat3) {
    let mut a = [
        [mat.at(0, 0), mat.at(0, 1), mat.at(0, 2)],
        [mat.at(1, 0), mat.at(1, 1), mat.at(1, 2)],
        [mat.at(2, 0), mat.at(2, 1), mat.at(2, 2)],
    ];
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    for _ in 0..64 {
        // Pick largest off-diagonal element.
        let (p, q) = {
            let a01 = a[0][1].abs();
            let a02 = a[0][2].abs();
            let a12 = a[1][2].abs();
            if a01 >= a02 && a01 >= a12 {
                (0, 1)
            } else if a02 >= a12 {
                (0, 2)
            } else {
                (1, 2)
            }
        };
        let apq = a[p][q];
        let diag_scale = a[p][p].abs() + a[q][q].abs();
        if apq.abs() <= 1e-15 * diag_scale.max(f64::MIN_POSITIVE) {
            break;
        }
        let tau = (a[q][q] - a[p][p]) / (2.0 * apq);
        let t = if tau >= 0.0 {
            1.0 / (tau + (1.0 + tau * tau).sqrt())
        } else {
            -1.0 / (-tau + (1.0 + tau * tau).sqrt())
        };
        let c = 1.0 / (1.0 + t * t).sqrt();
        let s = t * c;

        let app = a[p][p];
        let aqq = a[q][q];
        a[p][p] = app - t * apq;
        a[q][q] = aqq + t * apq;
        a[p][q] = 0.0;
        a[q][p] = 0.0;

        #[allow(clippy::needless_range_loop)]
        for r in 0..3 {
            if r != p && r != q {
                let arp = a[r][p];
                let arq = a[r][q];
                a[r][p] = c * arp - s * arq;
                a[p][r] = a[r][p];
                a[r][q] = s * arp + c * arq;
                a[q][r] = a[r][q];
            }
        }
        for row in &mut v {
            let vp = row[p];
            let vq = row[q];
            row[p] = c * vp - s * vq;
            row[q] = s * vp + c * vq;
        }
    }

    let eigenvalues = [a[0][0], a[1][1], a[2][2]];
    (eigenvalues, Mat3::from_rows(v))
}
