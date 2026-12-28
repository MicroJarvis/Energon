//! Read-only M0-F3 diagnostics on canonical Gaussian columns (docs/04 §2.1).
//! Only active rows participate. Every location is a zero-based physical row
//! in the input, including gaps left by deletion. Lists are in row order.
//!
//! Distributions are independent. A finite logit contributes to alpha. Three
//! valid scales contribute to all three ordered axes and, if representable,
//! their anisotropy. A bad center, rotation or SH coefficient still leaves
//! those measurements usable. No parameter is repaired or normalized in place.

use crate::{Gaussians, QUATERNION_MIN_NORM, sigmoid};
use energon_core::{Column, StorageError};
use std::array;

pub const BINS: usize = 64;

/// Linear interpolation at zero-based rank (count - 1) * p / 100, always
/// in the measured units, including for logarithmic histograms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Statistics {
    pub min: f64,
    pub p01: f64,
    pub p05: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binning {
    /// Alpha always uses equal widths on [0, 1].
    UnitInterval,
    /// Scales and anisotropy use equal widths on [ln(min), ln(max)].
    /// Each lower bound must be reached in both log and linear units.
    /// If the cuts coalesce in f64, measure log distances relative to min.
    /// A constant positive sample goes in bin 0.
    Logarithmic,
}

/// Bins include the left edge and exclude the right edge except for the
/// last bin, which includes both. Counts sum to the metric's own sample size.
#[derive(Debug, Clone, PartialEq)]
pub struct Distribution {
    pub count: usize,
    /// Empty samples have no statistics and all histogram bins are zero.
    pub statistics: Option<Statistics>,
    pub binning: Binning,
    pub histogram: [usize; BINS],
}

/// Component indices follow the zero-based order in GaussianColumns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parameter {
    Center(usize),
    LogScale(usize),
    RotationWxyz(usize),
    OpacityLogit,
    ShDc(usize),
    ShRest(usize),
}

/// Counts are the lengths of the respective lists. Faults may overlap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidParameters {
    /// Union of rows with any parameter fault, once per row.
    pub rows: Vec<u32>,
    /// One entry per NaN or infinity in storage, including every SH channel.
    pub non_finite: Vec<(u32, Parameter)>,
    /// Finite wxyz with Euclidean norm below QUATERNION_MIN_NORM.
    pub zero_quaternion: Vec<u32>,
    /// At least one finite log scale exponentiates to zero or infinity in f64.
    pub scale_out_of_range: Vec<u32>,
}

/// Advisory shape checks are independent of invalid stored parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShapeWarnings {
    /// s1 > 0.2 times the active center AABB diagonal. Unavailable for an
    /// empty, non-finite or zero-diagonal box.
    pub giant: Option<Vec<u32>>,
    /// s3 < 1e-7 m.
    pub tiny: Vec<u32>,
    /// (s1 / s3)^2 > 1e8, using the actual minimum without a floor.
    pub ill_conditioned: Vec<u32>,
    /// Valid scales whose floored ratio exceeds the f64 range.
    pub anisotropy_overflow: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GaussianDiagnostics {
    pub active_count: usize,
    /// Actual sigmoid opacity, including saturation to 0 or 1.
    pub alpha: Distribution,
    /// Number of alpha samples strictly below 0.01.
    pub near_transparent: usize,
    /// Number of alpha samples strictly above 0.99.
    pub saturated: usize,
    /// Per-row standard deviations in meters, ordered s1 >= s2 >= s3.
    pub scale_max: Distribution,
    pub scale_mid: Distribution,
    pub scale_min: Distribution,
    /// s1 / max(s3, 1e-8 m).
    pub anisotropy: Distribution,
    pub invalid: InvalidParameters,
    pub warnings: ShapeWarnings,
}

/// Scan the borrowed columns, then reduce the per-metric samples.
/// Scratch space and running time are linear in the active sample count
/// for a fixed SH degree, plus the scan of the active mask.
pub fn diagnose(gaussians: &Gaussians) -> Result<GaussianDiagnostics, StorageError> {
    let columns = gaussians.columns();
    let active_count = gaussians.active_count()?;
    // Dense SH3 has 45 rest columns. Check contiguous pages first so the
    // row loop only revisits columns with faults to locate each component.
    // With tombstones, read exclusively through the active iterator below.
    let dense = active_count == columns.opacity_logits.len();
    let mut rest_to_check = Vec::new();
    for (i, col) in columns.sh_rest.iter().enumerate() {
        if !dense {
            rest_to_check.push((i, col));
            continue;
        }
        for page in col.chunks() {
            if page?.iter().fold(false, |bad, v| bad | !v.is_finite()) {
                rest_to_check.push((i, col));
                break;
            }
        }
    }
    let mut alpha = Vec::with_capacity(active_count);
    let mut scale_rows = Vec::with_capacity(active_count);
    let [mut largest, mut middle, mut smallest, mut ratios] =
        array::from_fn(|_| Vec::with_capacity(active_count));
    let mut invalid = InvalidParameters::default();
    let mut warnings = ShapeWarnings::default();
    let mut near_transparent = 0;
    let mut saturated = 0;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut finite_box = true;

    for row in gaussians.active().iter()? {
        let before = invalid.non_finite.len();
        let mut read = |column: &Column<f32>, parameter| {
            // Gaussians::new checks that all columns cover the active mask.
            let x = column.get(row as usize)?;
            if !x.is_finite() {
                invalid.non_finite.push((row, parameter));
            }
            Ok::<_, StorageError>(f64::from(x))
        };
        for i in 0..3 {
            let x = read(&columns.centers[i], Parameter::Center(i))?;
            finite_box &= x.is_finite();
            lo[i] = lo[i].min(x);
            hi[i] = hi[i].max(x);
        }
        let mut logs = [0.; 3];
        for (i, x) in logs.iter_mut().enumerate() {
            *x = read(&columns.log_scales[i], Parameter::LogScale(i))?;
        }
        let mut q = [0.; 4];
        for (i, x) in q.iter_mut().enumerate() {
            *x = read(&columns.rotations_wxyz[i], Parameter::RotationWxyz(i))?;
        }
        let logit = read(&columns.opacity_logits, Parameter::OpacityLogit)?;
        for (i, dc) in columns.sh_dc.iter().enumerate() {
            read(dc, Parameter::ShDc(i))?;
        }
        for &(i, rest) in &rest_to_check {
            read(rest, Parameter::ShRest(i))?;
        }

        // Squaring even the largest finite f32 fits in f64.
        let norm = q.into_iter().map(|x| x * x).sum::<f64>().sqrt();
        let zero = norm < QUATERNION_MIN_NORM;
        if zero {
            invalid.zero_quaternion.push(row);
        }
        if let Ok(a) = sigmoid(logit) {
            near_transparent += usize::from(a < 0.01);
            saturated += usize::from(a > 0.99);
            alpha.push(a);
        }

        let mut scales = logs.map(f64::exp);
        let out_of_range =
            (0..3).any(|i| logs[i].is_finite() && (scales[i] == 0.0 || !scales[i].is_finite()));
        if out_of_range {
            invalid.scale_out_of_range.push(row);
        }
        if before != invalid.non_finite.len() || zero || out_of_range {
            invalid.rows.push(row);
        }
        if out_of_range || !logs.into_iter().all(f64::is_finite) {
            continue;
        }
        scales.sort_unstable_by(f64::total_cmp);
        let [s3, s2, s1] = scales;
        scale_rows.push(row);
        largest.push(s1);
        middle.push(s2);
        smallest.push(s3);
        if s3 < 1e-7 {
            warnings.tiny.push(row);
        }
        if s1 / s3 > 1e4 {
            warnings.ill_conditioned.push(row);
        }
        let ratio = s1 / s3.max(1e-8);
        if ratio.is_finite() {
            ratios.push(ratio);
        } else {
            warnings.anisotropy_overflow.push(row);
        }
    }

    if finite_box && active_count > 0 {
        let diagonal = (0..3).map(|i| (hi[i] - lo[i]).powi(2)).sum::<f64>().sqrt();
        if diagonal > 0.0 {
            warnings.giant = Some(
                scale_rows
                    .into_iter()
                    .zip(&largest)
                    .filter_map(|(row, &s1)| (s1 > 0.2 * diagonal).then_some(row))
                    .collect(),
            );
        }
    }
    Ok(GaussianDiagnostics {
        active_count,
        alpha: distribution(alpha, Binning::UnitInterval),
        near_transparent,
        saturated,
        scale_max: distribution(largest, Binning::Logarithmic),
        scale_mid: distribution(middle, Binning::Logarithmic),
        scale_min: distribution(smallest, Binning::Logarithmic),
        anisotropy: distribution(ratios, Binning::Logarithmic),
        invalid,
        warnings,
    })
}

fn distribution(mut values: Vec<f64>, binning: Binning) -> Distribution {
    let count = values.len();
    let mut histogram = [0; BINS];
    if count == 0 {
        return Distribution {
            count,
            statistics: None,
            binning,
            histogram,
        };
    }
    let (min, max) = values
        .iter()
        .fold((f64::INFINITY, 0.0_f64), |(lo, hi), &x| {
            (lo.min(x), hi.max(x))
        });
    if binning == Binning::UnitInterval {
        for &x in &values {
            histogram[((x * BINS as f64) as usize).min(BINS - 1)] += 1;
        }
    } else if min == max {
        histogram[0] = count;
    } else {
        histogram = log_histogram(&values, min, max);
    }
    let mut percentile = |p| {
        if min == max {
            min
        } else {
            quantile(&mut values, p)
        }
    };
    let statistics = Statistics {
        min,
        p01: percentile(1),
        p05: percentile(5),
        p50: percentile(50),
        p95: percentile(95),
        p99: percentile(99),
        max,
    };
    Distribution {
        count,
        statistics: Some(statistics),
        binning,
        histogram,
    }
}

fn log_histogram(values: &[f64], min: f64, max: f64) -> [usize; BINS] {
    // Compare directly to the 63 internal cuts. Normalizing each sample by
    // subtraction and division can round an exact edge down or its neighbor up.
    let lo = min.ln();
    let hi = max.ln();
    let mut cuts: [f64; BINS - 1] = array::from_fn(|i| {
        let t = (i + 1) as f64 / BINS as f64;
        let log_cut = lo * (1.0 - t) + hi * t;
        // Adjacent values can have identical logs. Compare in linear units,
        // but skip a rounded-down cut if its log is still below the edge.
        let cut = log_cut.exp();
        if cut.ln() < log_cut {
            cut.next_up()
        } else {
            cut
        }
    });
    // Only form relative distances when the cuts collide. Forming max/min
    // unconditionally could overflow for large exponent ranges.
    let relative = cuts[0] <= min || cuts[BINS - 2] >= max || cuts.windows(2).any(|w| w[0] >= w[1]);
    if relative {
        let step = ((max - min) / min).ln_1p() / BINS as f64;
        cuts = array::from_fn(|i| step * (i + 1) as f64);
    }
    let mut histogram = [0; BINS];
    for &x in values {
        let value = if relative {
            ((x - min) / min).ln_1p()
        } else {
            x
        };
        histogram[cuts.partition_point(|&cut| cut <= value)] += 1;
    }
    histogram
}

fn quantile(values: &mut [f64], percent: u64) -> f64 {
    // Active row IDs are u32. Integer rank arithmetic avoids boundary
    // rounding and the fixed five selections avoid a full sort.
    let rank = (values.len() - 1) as u64 * percent;
    let (_, lower, right) = values.select_nth_unstable_by((rank / 100) as usize, f64::total_cmp);
    if rank.is_multiple_of(100) {
        return *lower;
    }
    // For a fractional rank there is always at least one higher index.
    let upper = right.iter().copied().fold(f64::INFINITY, f64::min);
    *lower + (upper - *lower) * ((rank % 100) as f64 / 100.0)
}
