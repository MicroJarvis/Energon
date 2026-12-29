//! 3DGS attribute contracts: quaternion `wxyz`, opacity `logit <-> alpha`, `log_scale <-> linear`,
//! SH0–SH3 Condon–Shortley real basis ordering, and exact real Wigner-D rotation matrices.
//!
//! Layout and sign conventions are frozen to match `docs/04-geometry-and-3dgs-algorithms-v1.md`
//! and `benchmarks/m0/README.md`:
//! - Quaternion storage order: active right-handed unit quaternion `[w, x, y, z]`, `q == -q`.
//! - Opacity storage: `logit`, activated via `alpha = sigmoid(logit)`.
//! - Scale storage: natural log of standard deviation in source units (`sigma = exp(log_scale)`).
//! - SH basis: orthonormal real spherical harmonics **with Condon–Shortley phase `(-1)^|m|`**,
//!   channel-major (planar RGB blocks) for `f_rest`, ordered by degree `l = 1..=3` and
//!   `m = -l..=+l`. Direction points from camera to Gaussian center.
//! - Linear base color: `0.5 + C_0 * f_dc` where `C_0 = 1 / sqrt(4 * pi)`.

use energon_core::coord::{Mat3, SourceTransform, normalize3};
use energon_core::error::ContractError;
use std::f64::consts::{PI, SQRT_2};

/// Minimum valid quaternion Euclidean norm before normalization (matches `docs/04` and `verify.py`).
pub const QUATERNION_MIN_NORM: f64 = 1e-6;

/// Zeroth-order spherical harmonic constant `Y_0^0 = 1 / sqrt(4 * pi)`.
pub const SH_C0: f64 = 0.282_094_791_773_878_14;

/// Number of rest coefficients per channel for SH0..SH3.
pub const SH0_REST_PER_CHANNEL: usize = 0;
pub const SH1_REST_PER_CHANNEL: usize = 3;
pub const SH2_REST_PER_CHANNEL: usize = 8;
pub const SH3_REST_PER_CHANNEL: usize = 15;

/// Total planar RGB rest coefficients (`3 * rest_per_channel`) for SH3.
pub const SH3_REST_TOTAL_RGB: usize = 45;

const ORTHOGONALITY_TOL: f64 = 1e-6;
const CANONICAL_SIGN_EPS: f64 = 1e-12;

/// Validated active right-handed unit quaternion in `[w, x, y, z]` order.
#[derive(Debug, Clone, Copy)]
pub struct QuaternionWxyz {
    // The unit vector is raw / norm. Dividing each component on input
    // would irrevocably round ratios needed by exact products with F.
    raw: [f64; 4],
    norm: f64,
}

impl PartialEq for QuaternionWxyz {
    fn eq(&self, other: &Self) -> bool {
        self.as_array() == other.as_array()
    }
}

impl QuaternionWxyz {
    pub const IDENTITY: Self = Self {
        raw: [1.0, 0.0, 0.0, 0.0],
        norm: 1.,
    };

    /// Validate, normalize, and canonicalize the sign (`q` and `-q` map to one representative).
    /// Rejects non-finite components and near-zero norms (`||q|| < 1e-6`).
    pub fn from_raw(wxyz: [f64; 4]) -> Result<Self, ContractError> {
        Ok(Self::from_raw_preserve_sign(wxyz)?.canonicalize())
    }

    /// Validate and normalize without flipping the sign of `q`.
    pub fn from_raw_preserve_sign(wxyz: [f64; 4]) -> Result<Self, ContractError> {
        Self::from_raw_preserve_sign_indexed(wxyz, None)
    }

    /// Validate and normalize with an optional record index for import diagnostics.
    pub fn from_raw_preserve_sign_indexed(
        wxyz: [f64; 4],
        index: Option<usize>,
    ) -> Result<Self, ContractError> {
        if !wxyz.iter().all(|v| v.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "rot",
                index,
            });
        }
        let norm =
            (wxyz[0] * wxyz[0] + wxyz[1] * wxyz[1] + wxyz[2] * wxyz[2] + wxyz[3] * wxyz[3]).sqrt();
        if !norm.is_finite() || norm < QUATERNION_MIN_NORM {
            return Err(ContractError::ZeroNormQuaternion { norm, index });
        }
        Ok(Self { raw: wxyz, norm })
    }

    /// Construct a unit quaternion from a proper right-handed rotation matrix (`R in SO(3)`).
    pub fn from_rotation_matrix(r: Mat3) -> Result<Self, ContractError> {
        if !r.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "rotation_matrix",
                index: None,
            });
        }
        let orth_err = r.orthogonality_error();
        if orth_err > ORTHOGONALITY_TOL {
            return Err(ContractError::NonOrthogonalMatrix {
                max_error: orth_err,
            });
        }
        let det = r.determinant();
        if det < 0.0 {
            return Err(ContractError::SingularTransform { determinant: det });
        }

        // Shepperd's method for numerical stability across all rotation angles.
        let m00 = r.at(0, 0);
        let m11 = r.at(1, 1);
        let m22 = r.at(2, 2);
        let trace = m00 + m11 + m22;
        // Keep the common scale until normalization. Taking a square root
        // for one component and dividing the others by it can split equal
        // components of a quarter-turn by one ulp.
        let raw = if trace > 0.0 {
            [
                trace + 1.,
                r.at(2, 1) - r.at(1, 2),
                r.at(0, 2) - r.at(2, 0),
                r.at(1, 0) - r.at(0, 1),
            ]
        } else if m00 > m11 && m00 > m22 {
            [
                r.at(2, 1) - r.at(1, 2),
                1. + m00 - m11 - m22,
                r.at(0, 1) + r.at(1, 0),
                r.at(0, 2) + r.at(2, 0),
            ]
        } else if m11 > m22 {
            [
                r.at(0, 2) - r.at(2, 0),
                r.at(0, 1) + r.at(1, 0),
                1. + m11 - m00 - m22,
                r.at(1, 2) + r.at(2, 1),
            ]
        } else {
            [
                r.at(1, 0) - r.at(0, 1),
                r.at(0, 2) + r.at(2, 0),
                r.at(1, 2) + r.at(2, 1),
                1. + m22 - m00 - m11,
            ]
        };
        Self::from_raw(raw)
    }

    /// Return the canonical sign representative (`w > 0`, or first non-zero component `> 0`).
    pub fn canonicalize(self) -> Self {
        let q = self.as_array();
        let negate = if q[0].abs() > CANONICAL_SIGN_EPS {
            q[0] < 0.0
        } else if q[1].abs() > CANONICAL_SIGN_EPS {
            q[1] < 0.0
        } else if q[2].abs() > CANONICAL_SIGN_EPS {
            q[2] < 0.0
        } else {
            q[3] < 0.0
        };
        if negate {
            Self {
                raw: self.raw.map(|x| -x),
                ..self
            }
        } else {
            self
        }
    }

    pub const fn as_array(self) -> [f64; 4] {
        let [w, x, y, z] = self.raw;
        [w / self.norm, x / self.norm, y / self.norm, z / self.norm]
    }

    /// Undivided coefficients for homogeneous quadratic rotation formulas.
    pub(crate) fn homogeneous(self) -> [f64; 4] {
        self.raw
    }

    /// Convert to an active right-handed 3x3 rotation matrix (`SO(3)`).
    pub fn to_rotation_matrix(self) -> Mat3 {
        Self::rotation_numerator(self.as_array())
    }

    pub(crate) fn rotation_numerator([w, x, y, z]: [f64; 4]) -> Mat3 {
        // Factor differences of squares so exact axis exchanges retain
        // zero diagonals, without snapping any nearby angle to zero.
        let diff = |a: f64, b: f64| (a - b) * (a + b);
        Mat3::from_cols([
            [
                diff(w, z) + diff(x, y),
                2.0 * (x * y + w * z),
                2.0 * (x * z - w * y),
            ],
            [
                2.0 * (x * y - w * z),
                diff(w, x) + diff(y, z),
                2.0 * (y * z + w * x),
            ],
            [
                2.0 * (x * z + w * y),
                2.0 * (y * z - w * x),
                diff(w, y) + diff(z, x),
            ],
        ])
    }

    /// Hamilton product `self * rhs`, canonicalized to a unit quaternion.
    pub fn compose(self, rhs: Self) -> Self {
        let [w1, x1, y1, z1] = self.as_array();
        let [w2, x2, y2, z2] = rhs.as_array();
        let raw = [
            w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2,
            w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2,
            w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2,
            w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2,
        ];
        let norm = (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2] + raw[3] * raw[3]).sqrt();
        Self { raw, norm }.canonicalize()
    }

    /// Inverse (conjugate) of this unit quaternion.
    pub fn conjugate(self) -> Self {
        Self {
            raw: [self.raw[0], -self.raw[1], -self.raw[2], -self.raw[3]],
            ..self
        }
        .canonicalize()
    }

    /// Rotate a 3D vector using this active right-handed rotation.
    pub fn rotate_vec(self, v: [f64; 3]) -> [f64; 3] {
        self.to_rotation_matrix().mul_vec3(v)
    }

    /// Geodesic angular error in degrees between `self` and `other`, treating `q` and `-q` as equal.
    pub fn angular_error_deg(self, other: Self) -> f64 {
        // acos(dot) loses small rotations and can report a nonzero angle
        // even between identical rounded quaternions. Use both chord lengths
        // and choose the shorter one to account for the double cover.
        let mut sum = 0.;
        let mut diff = 0.;
        for (a, b) in self.as_array().into_iter().zip(other.as_array()) {
            sum += (a + b).powi(2);
            diff += (a - b).powi(2);
        }
        4. * diff
            .min(sum)
            .sqrt()
            .atan2(diff.max(sum).sqrt())
            .to_degrees()
    }
}

impl std::ops::Mul for QuaternionWxyz {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self::Output {
        self.compose(rhs)
    }
}

/// Numerically stable sigmoid: `alpha = 1 / (1 + exp(-logit))`. Rejects `NaN` and `±Inf`.
pub fn sigmoid(logit: f64) -> Result<f64, ContractError> {
    if !logit.is_finite() {
        return Err(ContractError::NonFiniteValue {
            field: "opacity",
            index: None,
        });
    }
    if logit >= 0.0 {
        Ok(1.0 / (1.0 + (-logit).exp()))
    } else {
        let e = logit.exp();
        Ok(e / (1.0 + e))
    }
}

/// Numerically stable inverse sigmoid: `logit = ln(alpha / (1 - alpha))`.
/// Strictly rejects non-finite values and boundary/out-of-range values (`alpha <= 0` or `alpha >= 1`).
pub fn logit(alpha: f64) -> Result<f64, ContractError> {
    if !alpha.is_finite() {
        return Err(ContractError::NonFiniteValue {
            field: "alpha",
            index: None,
        });
    }
    if alpha <= 0.0 || alpha >= 1.0 {
        return Err(ContractError::InvalidOpacityRange { alpha });
    }
    Ok(alpha.ln() - (-alpha).ln_1p())
}

/// Validated 3DGS opacity stored in logit space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpacityLogit {
    raw: f64,
}

impl OpacityLogit {
    pub fn new(raw_logit: f64) -> Result<Self, ContractError> {
        if !raw_logit.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "opacity",
                index: None,
            });
        }
        Ok(Self { raw: raw_logit })
    }

    pub fn from_alpha(alpha: f64) -> Result<Self, ContractError> {
        Ok(Self { raw: logit(alpha)? })
    }

    pub const fn raw(self) -> f64 {
        self.raw
    }

    pub fn to_alpha(self) -> f64 {
        if self.raw >= 0.0 {
            1.0 / (1.0 + (-self.raw).exp())
        } else {
            let e = self.raw.exp();
            e / (1.0 + e)
        }
    }
}

/// Validated 3DGS anisotropic log-scale `[ln(sx), ln(sy), ln(sz)]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogScale {
    log_xyz: [f64; 3],
}

impl LogScale {
    /// Construct from log-scales, rejecting non-finite inputs and overflow/underflow to non-positive linear scale.
    pub fn new(log_xyz: [f64; 3]) -> Result<Self, ContractError> {
        Self::new_indexed(log_xyz, None)
    }

    /// Construct from log-scales with an optional record index for import diagnostics.
    pub fn new_indexed(log_xyz: [f64; 3], index: Option<usize>) -> Result<Self, ContractError> {
        for v in log_xyz {
            if !v.is_finite() {
                return Err(ContractError::NonFiniteValue {
                    field: "scale",
                    index,
                });
            }
            let linear = v.exp();
            if !linear.is_finite() || linear <= 0.0 {
                return Err(ContractError::InvalidScale {
                    value: v,
                    detail: "exp(log_scale) must be finite and strictly positive",
                    index,
                });
            }
        }
        Ok(Self { log_xyz })
    }

    /// Construct from positive finite linear standard deviations `[sx, sy, sz]`.
    pub fn from_linear(linear_xyz: [f64; 3]) -> Result<Self, ContractError> {
        let mut out = [0.0; 3];
        for (i, &v) in linear_xyz.iter().enumerate() {
            if !v.is_finite() {
                return Err(ContractError::NonFiniteValue {
                    field: "scale",
                    index: None,
                });
            }
            if v <= 0.0 {
                return Err(ContractError::InvalidScale {
                    value: v,
                    detail: "linear scale must be strictly positive",
                    index: None,
                });
            }
            out[i] = v.ln();
        }
        Ok(Self { log_xyz: out })
    }

    pub const fn as_log_array(self) -> [f64; 3] {
        self.log_xyz
    }

    pub fn to_linear(self) -> [f64; 3] {
        [
            self.log_xyz[0].exp(),
            self.log_xyz[1].exp(),
            self.log_xyz[2].exp(),
        ]
    }

    /// Apply a positive uniform spatial scale factor (`sigma' = factor * sigma`).
    pub fn scale_uniform(self, factor: f64) -> Result<Self, ContractError> {
        if !factor.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "scale_factor",
                index: None,
            });
        }
        if factor <= 0.0 {
            return Err(ContractError::InvalidScale {
                value: factor,
                detail: "uniform scale factor must be strictly positive",
                index: None,
            });
        }
        let delta = factor.ln();
        Self::new([
            self.log_xyz[0] + delta,
            self.log_xyz[1] + delta,
            self.log_xyz[2] + delta,
        ])
    }
}

/// Complete Spherical Harmonics degree supported by the 3DGS attribute contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShDegree {
    Sh0 = 0,
    Sh1 = 1,
    Sh2 = 2,
    Sh3 = 3,
}

impl ShDegree {
    pub const fn degree(self) -> usize {
        self as usize
    }

    /// Number of rest (non-DC) coefficients per color channel (`0, 3, 8, 15`).
    pub const fn rest_per_channel(self) -> usize {
        match self {
            Self::Sh0 => SH0_REST_PER_CHANNEL,
            Self::Sh1 => SH1_REST_PER_CHANNEL,
            Self::Sh2 => SH2_REST_PER_CHANNEL,
            Self::Sh3 => SH3_REST_PER_CHANNEL,
        }
    }

    /// Total number of planar RGB rest coefficients (`0, 9, 24, 45`).
    pub const fn rest_total_rgb(self) -> usize {
        self.rest_per_channel() * 3
    }

    /// Total coefficients per channel including DC (`1, 4, 9, 16`).
    pub const fn coeffs_per_channel(self) -> usize {
        self.rest_per_channel() + 1
    }

    /// Strictly map a per-channel rest count (`0, 3, 8, 15`) to its complete SH degree.
    pub fn from_rest_per_channel(count: usize) -> Result<Self, ContractError> {
        match count {
            SH0_REST_PER_CHANNEL => Ok(Self::Sh0),
            SH1_REST_PER_CHANNEL => Ok(Self::Sh1),
            SH2_REST_PER_CHANNEL => Ok(Self::Sh2),
            SH3_REST_PER_CHANNEL => Ok(Self::Sh3),
            _ => Err(ContractError::InvalidShLayout {
                rest_property_count: count,
                detail: "per-channel SH rest count must be 0, 3, 8, or 15",
            }),
        }
    }

    /// Strictly map a planar RGB rest count (`0, 9, 24, 45`) to its complete SH degree.
    pub fn from_rest_total_rgb(count: usize) -> Result<Self, ContractError> {
        match count {
            0 => Ok(Self::Sh0),
            9 => Ok(Self::Sh1),
            24 => Ok(Self::Sh2),
            45 => Ok(Self::Sh3),
            _ => Err(ContractError::InvalidShLayout {
                rest_property_count: count,
                detail: "planar RGB SH rest count must be 0 (SH0), 9 (SH1), 24 (SH2), or 45 (SH3)",
            }),
        }
    }
}

/// Convert SH0 DC coefficients to linear base RGB (`0.5 + C_0 * dc`).
pub fn linear_base_color_from_dc(dc: [f64; 3]) -> Result<[f64; 3], ContractError> {
    if !dc.iter().all(|v| v.is_finite()) {
        return Err(ContractError::NonFiniteValue {
            field: "f_dc",
            index: None,
        });
    }
    Ok([
        0.5 + dc[0] * SH_C0,
        0.5 + dc[1] * SH_C0,
        0.5 + dc[2] * SH_C0,
    ])
}

/// Convert linear base RGB back to SH0 DC coefficients (`(rgb - 0.5) / C_0`).
pub fn dc_from_linear_base_color(rgb: [f64; 3]) -> Result<[f64; 3], ContractError> {
    if !rgb.iter().all(|v| v.is_finite()) {
        return Err(ContractError::NonFiniteValue {
            field: "linear_rgb",
            index: None,
        });
    }
    Ok([
        (rgb[0] - 0.5) / SH_C0,
        (rgb[1] - 0.5) / SH_C0,
        (rgb[2] - 0.5) / SH_C0,
    ])
}

/// Evaluate all 16 orthonormal real spherical harmonic basis functions (`l = 0..=3`, `m = -l..=+l`)
/// with Condon–Shortley phase `(-1)^|m|` at unit direction `dir` (camera -> center).
///
/// Ordering:
/// - `[0]`: `(0, 0)`
/// - `[1..4]`: `(1, -1), (1, 0), (1, +1)` -> `(-y, +z, -x)`
/// - `[4..9]`: `(2, -2), (2, -1), (2, 0), (2, +1), (2, +2)`
/// - `[9..16]`: `(3, -3), (3, -2), (3, -1), (3, 0), (3, +1), (3, +2), (3, +3)`
pub fn eval_sh_basis(dir: [f64; 3]) -> Result<[f64; 16], ContractError> {
    let [x, y, z] = normalize3(dir)?;
    let xx = x * x;
    let yy = y * y;
    let zz = z * z;

    let c0 = 0.5 * (1.0 / PI).sqrt();
    let c1 = 0.5 * (3.0 / PI).sqrt();
    let c2_xy = 0.5 * (15.0 / PI).sqrt();
    let c2_0 = 0.25 * (5.0 / PI).sqrt();
    let c2_2 = 0.25 * (15.0 / PI).sqrt();
    let c3_3 = 0.25 * (35.0 / (2.0 * PI)).sqrt();
    let c3_2 = 0.5 * (105.0 / PI).sqrt();
    let c3_1 = 0.25 * (21.0 / (2.0 * PI)).sqrt();
    let c3_0 = 0.25 * (7.0 / PI).sqrt();
    let c3_p2 = 0.25 * (105.0 / PI).sqrt();

    Ok([
        // l = 0
        c0,
        // l = 1: m = -1, 0, +1
        -c1 * y,
        c1 * z,
        -c1 * x,
        // l = 2: m = -2, -1, 0, +1, +2
        c2_xy * x * y,
        -c2_xy * y * z,
        c2_0 * (2.0 * zz - xx - yy),
        -c2_xy * x * z,
        c2_2 * (xx - yy),
        // l = 3: m = -3, -2, -1, 0, +1, +2, +3
        -c3_3 * y * (3.0 * xx - yy),
        c3_2 * x * y * z,
        -c3_1 * y * (4.0 * zz - xx - yy),
        c3_0 * z * (2.0 * zz - 3.0 * xx - 3.0 * yy),
        -c3_1 * x * (4.0 * zz - xx - yy),
        c3_p2 * z * (xx - yy),
        -c3_3 * x * (xx - 3.0 * yy),
    ])
}

/// Pure spherical harmonic inner product `dc * Y_0^0 + sum_k rest[k] * Y_k(dir)` (without `+ 0.5`).
pub fn eval_sh_raw_channel(dc: f64, rest: &[f64], dir: [f64; 3]) -> Result<f64, ContractError> {
    if !dc.is_finite() {
        return Err(ContractError::NonFiniteValue {
            field: "f_dc",
            index: None,
        });
    }
    let _degree = ShDegree::from_rest_per_channel(rest.len())?;
    if !rest.iter().all(|v| v.is_finite()) {
        return Err(ContractError::NonFiniteValue {
            field: "f_rest",
            index: None,
        });
    }
    let basis = eval_sh_basis(dir)?;
    let mut sum = dc * basis[0];
    for (k, &coeff) in rest.iter().enumerate() {
        sum += coeff * basis[1 + k];
    }
    Ok(sum)
}

/// Evaluate a single color channel's view-dependent linear radiance: `0.5 + eval_sh_raw_channel(...)`.
pub fn eval_sh_channel(dc: f64, rest: &[f64], dir: [f64; 3]) -> Result<f64, ContractError> {
    Ok(0.5 + eval_sh_raw_channel(dc, rest, dir)?)
}

/// Evaluate linear RGB color from DC `[R, G, B]` and channel-major (planar) `rest_planar`
/// (`[R_rest..., G_rest..., B_rest...]`) at viewing direction `dir` (camera -> center).
pub fn eval_sh_rgb(
    dc: [f64; 3],
    rest_planar: &[f64],
    dir: [f64; 3],
) -> Result<[f64; 3], ContractError> {
    let degree = ShDegree::from_rest_total_rgb(rest_planar.len())?;
    if !dc.iter().all(|v| v.is_finite()) {
        return Err(ContractError::NonFiniteValue {
            field: "f_dc",
            index: None,
        });
    }
    if !rest_planar.iter().all(|v| v.is_finite()) {
        return Err(ContractError::NonFiniteValue {
            field: "f_rest",
            index: None,
        });
    }
    let basis = eval_sh_basis(dir)?;
    let stride = degree.rest_per_channel();
    let mut rgb = [0.0; 3];
    for ch in 0..3 {
        let mut val = 0.5 + dc[ch] * basis[0];
        let slice = &rest_planar[ch * stride..(ch + 1) * stride];
        for (k, &coeff) in slice.iter().enumerate() {
            val += coeff * basis[1 + k];
        }
        rgb[ch] = val;
    }
    Ok(rgb)
}

/// Exact real Wigner-D matrices `D^(l)(Q)` for `l = 1, 2, 3` under any orthogonal transformation
/// `Q in O(3)` (both proper rotations `det(Q) = +1` and reflections `det(Q) = -1`), frozen to
/// Energon's Condon–Shortley real SH basis ordering.
///
/// Matrices are stored row-major (`d[row][col]`) so that for any coefficient band `c`:
/// `c' = D^(l)(Q) * c` satisfies `eval_sh(c', Q * d) == eval_sh(c, d)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShRotation {
    d1: [[f64; 3]; 3],
    d2: [[f64; 5]; 5],
    d3: [[f64; 7]; 7],
}

impl ShRotation {
    /// Build exact real Wigner-D matrices for any orthogonal `Q in O(3)`.
    ///
    /// For reflections (`det(Q) < 0`), uses spatial inversion parity `Y_l(-d) = (-1)^l Y_l(d)`:
    /// `D^(l)(Q) = (-1)^l D^(l)(-Q)` where `-Q in SO(3)`.
    pub fn from_orthogonal(q: Mat3) -> Result<Self, ContractError> {
        if !q.is_finite() {
            return Err(ContractError::NonFiniteValue {
                field: "rotation_matrix",
                index: None,
            });
        }
        let orth_err = q.orthogonality_error();
        if orth_err > ORTHOGONALITY_TOL {
            return Err(ContractError::NonOrthogonalMatrix {
                max_error: orth_err,
            });
        }

        let (r, parity) = if q.determinant() < 0.0 {
            (q.negate(), -1.0_f64)
        } else {
            (q, 1.0_f64)
        };

        // Ivanic–Ruedenberg l = 1 matrix in non-CS basis (y, z, x), indexed by m + 1 in 0..3.
        let r1 = [
            [r.at(1, 1), r.at(1, 2), r.at(1, 0)],
            [r.at(2, 1), r.at(2, 2), r.at(2, 0)],
            [r.at(0, 1), r.at(0, 2), r.at(0, 0)],
        ];

        let r2 = ivanic_ruedenberg_l2(&r1);
        let r3 = ivanic_ruedenberg_l3(&r1, &r2);

        let d1 = apply_cs_and_parity::<3>(1, parity, &r1);
        let d2 = apply_cs_and_parity::<5>(2, parity, &r2);
        let d3 = apply_cs_and_parity::<7>(3, parity, &r3);

        Ok(Self { d1, d2, d3 })
    }

    /// Build exact real Wigner-D matrices from a validated unit quaternion.
    pub fn from_quaternion(q: QuaternionWxyz) -> Self {
        Self::from_orthogonal(q.to_rotation_matrix()).expect("unit quaternion matrix is orthogonal")
    }

    pub const fn d1(&self) -> &[[f64; 3]; 3] {
        &self.d1
    }

    pub const fn d2(&self) -> &[[f64; 5]; 5] {
        &self.d2
    }

    pub const fn d3(&self) -> &[[f64; 7]; 7] {
        &self.d3
    }

    /// Rotate one channel's rest coefficients (`len` in `{0, 3, 8, 15}`).
    pub fn rotate_rest_channel(&self, rest: &[f64]) -> Result<Vec<f64>, ContractError> {
        let degree = ShDegree::from_rest_per_channel(rest.len())?;
        if !rest.iter().all(|v| v.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "f_rest",
                index: None,
            });
        }
        let mut out = vec![0.0; rest.len()];
        if degree >= ShDegree::Sh1 {
            mul_band(&self.d1, &rest[0..3], &mut out[0..3]);
        }
        if degree >= ShDegree::Sh2 {
            mul_band(&self.d2, &rest[3..8], &mut out[3..8]);
        }
        if degree >= ShDegree::Sh3 {
            mul_band(&self.d3, &rest[8..15], &mut out[8..15]);
        }
        Ok(out)
    }

    /// Rotate planar RGB rest coefficients (`len` in `{0, 9, 24, 45}`).
    pub fn rotate_rest_planar(&self, rest_planar: &[f64]) -> Result<Vec<f64>, ContractError> {
        let degree = ShDegree::from_rest_total_rgb(rest_planar.len())?;
        if !rest_planar.iter().all(|v| v.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "f_rest",
                index: None,
            });
        }
        let stride = degree.rest_per_channel();
        let mut out = Vec::with_capacity(rest_planar.len());
        for ch in 0..3 {
            let rotated = self.rotate_rest_channel(&rest_planar[ch * stride..(ch + 1) * stride])?;
            out.extend_from_slice(&rotated);
        }
        Ok(out)
    }
}

/// Validated single 3D Gaussian record supporting exact forward & inverse coordinate transforms.
#[derive(Debug, Clone, PartialEq)]
pub struct GaussianSample {
    pub position: [f64; 3],
    pub sh_dc: [f64; 3],
    pub sh_rest: Vec<f64>,
    pub opacity: OpacityLogit,
    pub log_scale: LogScale,
    pub rotation: QuaternionWxyz,
}

impl GaussianSample {
    /// Construct and validate a complete 3DGS record.
    pub fn new(
        position: [f64; 3],
        sh_dc: [f64; 3],
        sh_rest: Vec<f64>,
        opacity: OpacityLogit,
        log_scale: LogScale,
        rotation: QuaternionWxyz,
    ) -> Result<Self, ContractError> {
        if !position.iter().all(|v| v.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "position",
                index: None,
            });
        }
        if !sh_dc.iter().all(|v| v.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "f_dc",
                index: None,
            });
        }
        let _degree = ShDegree::from_rest_total_rgb(sh_rest.len())?;
        if !sh_rest.iter().all(|v| v.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "f_rest",
                index: None,
            });
        }
        Ok(Self {
            position,
            sh_dc,
            sh_rest,
            opacity,
            log_scale,
            rotation,
        })
    }

    pub fn sh_degree(&self) -> ShDegree {
        ShDegree::from_rest_total_rgb(self.sh_rest.len()).expect("validated on construction")
    }

    /// 3D covariance matrix `Sigma = R * S^2 * R^T`.
    pub fn covariance(&self) -> Mat3 {
        let r = self.rotation.to_rotation_matrix();
        let s = self.log_scale.to_linear();
        let rs = r.mul_mat(&Mat3::from_diagonal(s));
        rs.mul_mat(&rs.transpose())
    }

    /// Evaluate linear RGB color at viewing direction `dir` (camera -> center).
    pub fn eval_color(&self, dir: [f64; 3]) -> Result<[f64; 3], ContractError> {
        eval_sh_rgb(self.sh_dc, &self.sh_rest, dir)
    }

    /// Transform this Gaussian from source coordinates to canonical world meters.
    pub fn transform_to_canonical(&self, tx: &SourceTransform) -> Result<Self, ContractError> {
        self.apply_linear_and_position(tx.linear(), tx.source_to_world_point(self.position)?)
    }

    /// Transform this Gaussian from canonical world meters back to source coordinates.
    pub fn transform_to_source(&self, tx: &SourceTransform) -> Result<Self, ContractError> {
        self.apply_linear_and_position(tx.linear_inv(), tx.world_to_source_point(self.position)?)
    }

    /// Transform this Gaussian from source coordinates into origin-shifted canonical meters.
    pub fn transform_to_shifted_canonical(
        &self,
        tx: &SourceTransform,
    ) -> Result<Self, ContractError> {
        self.apply_linear_and_position(tx.linear(), tx.source_to_shifted_point(self.position)?)
    }

    /// Restore an origin-shifted canonical Gaussian back to source coordinates.
    pub fn transform_from_shifted_canonical(
        &self,
        tx: &SourceTransform,
    ) -> Result<Self, ContractError> {
        self.apply_linear_and_position(tx.linear_inv(), tx.shifted_to_source_point(self.position)?)
    }

    fn apply_linear_and_position(
        &self,
        linear: Mat3,
        new_position: [f64; 3],
    ) -> Result<Self, ContractError> {
        let (new_log_scale, new_rotation, sh_rot) =
            if let Some((scale, q)) = linear.extract_similarity(1e-9) {
                // Exact closed-form similarity path (preserves axis order & exact round-trip).
                // For reflections (det(Q) = -1), use R_so3 = -Q (det = +1) for covariance/orientation
                // because (-Q R) S^2 (-Q R)^T = (Q R) S^2 (Q R)^T and (-Q^T)(-Q) = I!
                let r_so3 = if q.determinant() < 0.0 { q.negate() } else { q };
                let q_rot = QuaternionWxyz::from_rotation_matrix(r_so3)?;
                let new_rotation = q_rot.compose(self.rotation);
                let new_log_scale = self.log_scale.scale_uniform(scale)?;
                let sh_rot = ShRotation::from_orthogonal(q)?;
                (new_log_scale, new_rotation, sh_rot)
            } else {
                // General invertible affine transform: direct 3x3 SVD on M = A * R * S
                // and polar decomposition of A for SH rotation (matches docs/04 Section 3.3).
                let r = self.rotation.to_rotation_matrix();
                let s = self.log_scale.to_linear();
                let m = linear.mul_mat(&r).mul_mat(&Mat3::from_diagonal(s));
                let (mut u, sigma, _v) = m.svd_3x3()?;
                if u.determinant() < 0.0 {
                    let c2 = u.col(2);
                    u.cols[2] = [-c2[0], -c2[1], -c2[2]];
                }
                let new_rotation = QuaternionWxyz::from_rotation_matrix(u)?;
                let new_log_scale = LogScale::from_linear(sigma)?;
                let (q_polar, _sym) = linear.polar_decomposition()?;
                let sh_rot = ShRotation::from_orthogonal(q_polar)?;
                (new_log_scale, new_rotation, sh_rot)
            };

        let new_sh_rest = sh_rot.rotate_rest_planar(&self.sh_rest)?;
        Self::new(
            new_position,
            self.sh_dc,
            new_sh_rest,
            self.opacity,
            new_log_scale,
            new_rotation,
        )
    }
}

fn mul_band<const N: usize>(mat: &[[f64; N]; N], input: &[f64], output: &mut [f64]) {
    for row in 0..N {
        let mut acc = 0.0;
        for col in 0..N {
            acc += mat[row][col] * input[col];
        }
        output[row] = acc;
    }
}

fn apply_cs_and_parity<const N: usize>(
    l: isize,
    parity: f64,
    r_no_cs: &[[f64; N]; N],
) -> [[f64; N]; N] {
    let band_parity = if l % 2 == 0 { 1.0 } else { parity };
    let mut out = [[0.0; N]; N];
    for i in 0..N {
        let m = i as isize - l;
        for j in 0..N {
            let mp = j as isize - l;
            let cs = if (m + mp).rem_euclid(2) == 0 {
                1.0
            } else {
                -1.0
            };
            out[i][j] = band_parity * cs * r_no_cs[i][j];
        }
    }
    out
}

fn ivanic_p<const PREV: usize>(
    r1: &[[f64; 3]; 3],
    rprev: &[[f64; PREV]; PREV],
    l: isize,
    i: isize,
    a: isize,
    b: isize,
) -> f64 {
    let i_idx = (i + 1) as usize;
    let a_idx = (a + (l - 1)) as usize;
    if b == l {
        let pos = (2 * (l - 1)) as usize;
        r1[i_idx][2] * rprev[a_idx][pos] - r1[i_idx][0] * rprev[a_idx][0]
    } else if b == -l {
        let pos = (2 * (l - 1)) as usize;
        r1[i_idx][2] * rprev[a_idx][0] + r1[i_idx][0] * rprev[a_idx][pos]
    } else {
        let b_idx = (b + (l - 1)) as usize;
        r1[i_idx][1] * rprev[a_idx][b_idx]
    }
}

fn ivanic_band<const PREV: usize, const CUR: usize>(
    r1: &[[f64; 3]; 3],
    rprev: &[[f64; PREV]; PREV],
    l: isize,
) -> [[f64; CUR]; CUR] {
    let mut out = [[0.0; CUR]; CUR];
    for (row, out_row) in out.iter_mut().enumerate() {
        let m = row as isize - l;
        let delta = if m == 0 { 1.0 } else { 0.0 };
        let am = m.abs() as f64;
        let lf = l as f64;
        let mf = m as f64;

        for (col, out_slot) in out_row.iter_mut().enumerate() {
            let mp = col as isize - l;
            let mpf = mp as f64;
            let denom = if mp.abs() == l {
                2.0 * lf * (2.0 * lf - 1.0)
            } else {
                (lf + mpf) * (lf - mpf)
            };

            let u_coeff = (((lf + mf) * (lf - mf)) / denom).sqrt();
            let v_coeff = 0.5
                * (((1.0 + delta) * (lf + am - 1.0) * (lf + am)) / denom).sqrt()
                * (1.0 - 2.0 * delta);
            let w_coeff = -0.5 * (((lf - am - 1.0) * (lf - am)) / denom).sqrt() * (1.0 - delta);

            let mut val = 0.0;
            if u_coeff != 0.0 {
                val += u_coeff * ivanic_p(r1, rprev, l, 0, m, mp);
            }
            if v_coeff != 0.0 {
                let v_term = if m == 0 {
                    ivanic_p(r1, rprev, l, 1, 1, mp) + ivanic_p(r1, rprev, l, -1, -1, mp)
                } else if m > 0 {
                    if m == 1 {
                        SQRT_2 * ivanic_p(r1, rprev, l, 1, 0, mp)
                    } else {
                        ivanic_p(r1, rprev, l, 1, m - 1, mp)
                            - ivanic_p(r1, rprev, l, -1, -(m - 1), mp)
                    }
                } else if m == -1 {
                    SQRT_2 * ivanic_p(r1, rprev, l, -1, 0, mp)
                } else {
                    ivanic_p(r1, rprev, l, 1, m + 1, mp) + ivanic_p(r1, rprev, l, -1, -(m + 1), mp)
                };
                val += v_coeff * v_term;
            }
            if w_coeff != 0.0 {
                let w_term = if m > 0 {
                    ivanic_p(r1, rprev, l, 1, m + 1, mp) + ivanic_p(r1, rprev, l, -1, -(m + 1), mp)
                } else {
                    ivanic_p(r1, rprev, l, 1, m - 1, mp) - ivanic_p(r1, rprev, l, -1, -(m - 1), mp)
                };
                val += w_coeff * w_term;
            }
            *out_slot = val;
        }
    }
    out
}

fn ivanic_ruedenberg_l2(r1: &[[f64; 3]; 3]) -> [[f64; 5]; 5] {
    ivanic_band::<3, 5>(r1, r1, 2)
}

fn ivanic_ruedenberg_l3(r1: &[[f64; 3]; 3], r2: &[[f64; 5]; 5]) -> [[f64; 7]; 7] {
    ivanic_band::<5, 7>(r1, r2, 3)
}
