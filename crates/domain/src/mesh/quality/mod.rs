//! Frozen three-state quality certificates and serializable resource budgets.

use super::features::Hash256;
use super::reference::{FrozenReference, sha256};
use std::fmt;

pub const QUALITY_ASSERT_FAILED: &str = "QUALITY_ASSERT_FAILED";
const MAX_ITEMS: usize = 1_000_000;
const MAX_TEXT: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityState {
    Measured,
    Indeterminate,
    Unchecked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QualityReason {
    NotRun,
    ReadFailed,
    CoverageInsufficient,
    MetricUndefined,
    Unstable,
    ReferenceMismatch,
    InvalidEvidence,
    Other(String),
}

impl QualityReason {
    fn tag(&self) -> u8 {
        match self {
            Self::NotRun => 0,
            Self::ReadFailed => 1,
            Self::CoverageInsufficient => 2,
            Self::MetricUndefined => 3,
            Self::Unstable => 4,
            Self::ReferenceMismatch => 5,
            Self::InvalidEvidence => 6,
            Self::Other(_) => 7,
        }
    }
    fn from_reader(reader: &mut Reader<'_>) -> Result<Self, QualityError> {
        Ok(match reader.u8()? {
            0 => Self::NotRun,
            1 => Self::ReadFailed,
            2 => Self::CoverageInsufficient,
            3 => Self::MetricUndefined,
            4 => Self::Unstable,
            5 => Self::ReferenceMismatch,
            6 => Self::InvalidEvidence,
            7 => Self::Other(reader.string()?),
            _ => return Err(QualityError::MalformedEncoding),
        })
    }
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.tag());
        if let Self::Other(text) = self {
            push_string(out, text);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricUnit {
    Meters,
    SquareMeters,
    CubicMeters,
    Cosine,
    Count,
    Ratio,
    Bytes,
    Pages,
    Other(u8),
}
impl MetricUnit {
    fn tag(self) -> u8 {
        match self {
            Self::Meters => 0,
            Self::SquareMeters => 1,
            Self::CubicMeters => 2,
            Self::Cosine => 3,
            Self::Count => 4,
            Self::Ratio => 5,
            Self::Bytes => 6,
            Self::Pages => 7,
            Self::Other(v) => v.max(8),
        }
    }
    fn from_tag(value: u8) -> Result<Self, QualityError> {
        Ok(match value {
            0 => Self::Meters,
            1 => Self::SquareMeters,
            2 => Self::CubicMeters,
            3 => Self::Cosine,
            4 => Self::Count,
            5 => Self::Ratio,
            6 => Self::Bytes,
            7 => Self::Pages,
            8..=255 => Self::Other(value),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CompareOp {
    LessEqual,
    GreaterEqual,
    Equal,
}
impl CompareOp {
    fn tag(self) -> u8 {
        match self {
            Self::LessEqual => 0,
            Self::GreaterEqual => 1,
            Self::Equal => 2,
        }
    }
    fn from_tag(v: u8) -> Result<Self, QualityError> {
        match v {
            0 => Ok(Self::LessEqual),
            1 => Ok(Self::GreaterEqual),
            2 => Ok(Self::Equal),
            _ => Err(QualityError::MalformedEncoding),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Threshold {
    pub op: CompareOp,
    pub value: f64,
    pub unit: MetricUnit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MetricState {
    Measured {
        coverage: f64,
        value: f64,
        evidence_hash: Hash256,
    },
    Indeterminate {
        reason: QualityReason,
        lower_bound: Option<f64>,
        upper_bound: Option<f64>,
    },
    Unchecked {
        reason: QualityReason,
    },
}

impl MetricState {
    pub fn state(&self) -> QualityState {
        match self {
            Self::Measured { .. } => QualityState::Measured,
            Self::Indeterminate { .. } => QualityState::Indeterminate,
            Self::Unchecked { .. } => QualityState::Unchecked,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetricValue {
    pub name: String,
    pub method: String,
    pub unit: MetricUnit,
    pub threshold: Threshold,
    pub state: MetricState,
}

impl MetricValue {
    pub fn measured(
        name: impl Into<String>,
        method: impl Into<String>,
        unit: MetricUnit,
        threshold: Threshold,
        coverage: f64,
        value: f64,
        evidence_hash: Hash256,
    ) -> Result<Self, QualityError> {
        validate_coverage(coverage)?;
        validate_number(value)?;
        validate_hash(evidence_hash)?;
        validate_threshold(threshold)?;
        Ok(Self {
            name: name.into(),
            method: method.into(),
            unit,
            threshold,
            state: MetricState::Measured {
                coverage,
                value,
                evidence_hash,
            },
        })
    }
    pub fn indeterminate(
        name: impl Into<String>,
        method: impl Into<String>,
        unit: MetricUnit,
        threshold: Threshold,
        reason: QualityReason,
        lower_bound: Option<f64>,
        upper_bound: Option<f64>,
    ) -> Result<Self, QualityError> {
        validate_threshold(threshold)?;
        validate_bounds(lower_bound, upper_bound)?;
        Ok(Self {
            name: name.into(),
            method: method.into(),
            unit,
            threshold,
            state: MetricState::Indeterminate {
                reason,
                lower_bound,
                upper_bound,
            },
        })
    }
    pub fn unchecked(
        name: impl Into<String>,
        method: impl Into<String>,
        unit: MetricUnit,
        threshold: Threshold,
        reason: QualityReason,
    ) -> Result<Self, QualityError> {
        validate_threshold(threshold)?;
        Ok(Self {
            name: name.into(),
            method: method.into(),
            unit,
            threshold,
            state: MetricState::Unchecked { reason },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetReason {
    NotCollected,
    CounterUnavailable,
    ReadFailed,
    Overflow,
    SpillUnavailable,
}
impl BudgetReason {
    fn tag(self) -> u8 {
        match self {
            Self::NotCollected => 0,
            Self::CounterUnavailable => 1,
            Self::ReadFailed => 2,
            Self::Overflow => 3,
            Self::SpillUnavailable => 4,
        }
    }
    fn from_tag(v: u8) -> Result<Self, QualityError> {
        match v {
            0 => Ok(Self::NotCollected),
            1 => Ok(Self::CounterUnavailable),
            2 => Ok(Self::ReadFailed),
            3 => Ok(Self::Overflow),
            4 => Ok(Self::SpillUnavailable),
            _ => Err(QualityError::MalformedEncoding),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetMeasure<T> {
    Measured {
        value: T,
    },
    Indeterminate {
        reason: BudgetReason,
        lower_bound: Option<T>,
        upper_bound: Option<T>,
    },
    Unchecked {
        reason: BudgetReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceState<T> {
    pub reserved: BudgetMeasure<T>,
    pub live: BudgetMeasure<T>,
    pub peak: BudgetMeasure<T>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetReceipt {
    pub page: ResourceState<u64>,
    pub memory: ResourceState<u64>,
    pub spill: ResourceState<u64>,
}

impl<T> BudgetMeasure<T> {
    pub fn state(&self) -> QualityState {
        match self {
            Self::Measured { .. } => QualityState::Measured,
            Self::Indeterminate { .. } => QualityState::Indeterminate,
            Self::Unchecked { .. } => QualityState::Unchecked,
        }
    }
}
impl<T> ResourceState<T> {
    pub fn measured(reserved: T, live: T, peak: T) -> Self {
        Self {
            reserved: BudgetMeasure::Measured { value: reserved },
            live: BudgetMeasure::Measured { value: live },
            peak: BudgetMeasure::Measured { value: peak },
        }
    }
}
impl BudgetMeasure<u64> {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"EBM1");
        match self {
            Self::Measured { value } => {
                out.push(0);
                push_u64(&mut out, *value);
            }
            Self::Indeterminate {
                reason,
                lower_bound,
                upper_bound,
            } => {
                out.push(1);
                out.push(reason.tag());
                encode_opt_u64(&mut out, *lower_bound);
                encode_opt_u64(&mut out, *upper_bound);
            }
            Self::Unchecked { reason } => {
                out.push(2);
                out.push(reason.tag());
            }
        }
        out
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, QualityError> {
        let mut reader = Reader::new(bytes);
        if reader.take(4)? != b"EBM1" {
            return Err(QualityError::MalformedEncoding);
        }
        let value = match reader.u8()? {
            0 => Self::Measured {
                value: reader.u64()?,
            },
            1 => Self::Indeterminate {
                reason: BudgetReason::from_tag(reader.u8()?)?,
                lower_bound: decode_opt_u64(&mut reader)?,
                upper_bound: decode_opt_u64(&mut reader)?,
            },
            2 => Self::Unchecked {
                reason: BudgetReason::from_tag(reader.u8()?)?,
            },
            _ => return Err(QualityError::MalformedEncoding),
        };
        if !reader.done() {
            return Err(QualityError::MalformedEncoding);
        }
        Ok(value)
    }
}
impl ResourceState<u64> {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"ERS1");
        encode_resource(&mut out, self);
        out
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, QualityError> {
        let mut reader = Reader::new(bytes);
        if reader.take(4)? != b"ERS1" {
            return Err(QualityError::MalformedEncoding);
        }
        let value = decode_resource(&mut reader)?;
        if !reader.done() {
            return Err(QualityError::MalformedEncoding);
        }
        Ok(value)
    }
}
impl BudgetReceipt {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"EBR1");
        encode_budget(&mut out, self);
        out
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, QualityError> {
        let mut reader = Reader::new(bytes);
        if reader.take(4)? != b"EBR1" {
            return Err(QualityError::MalformedEncoding);
        }
        let value = decode_budget(&mut reader)?;
        if !reader.done() {
            return Err(QualityError::MalformedEncoding);
        }
        Ok(value)
    }
    pub fn evidence_hash(&self) -> Hash256 {
        let mut out = Vec::new();
        out.extend_from_slice(b"energon.budget.v1");
        encode_budget(&mut out, self);
        sha256(&out)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum QualityCertificate {
    Measured {
        reference_hash: Hash256,
        coverage: f64,
        evidence_hash: Hash256,
        metrics: Vec<MetricValue>,
        budget: BudgetReceipt,
        certificate_hash: Hash256,
    },
    Indeterminate {
        reference_hash: Hash256,
        reason: QualityReason,
        bounds: Option<MetricBounds>,
        budget: BudgetReceipt,
        certificate_hash: Hash256,
    },
    Unchecked {
        reference_hash: Hash256,
        reason: QualityReason,
        budget: BudgetReceipt,
        certificate_hash: Hash256,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetricBounds {
    pub lower: Option<f64>,
    pub upper: Option<f64>,
    pub unit: MetricUnit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QualityError {
    InvalidInput(&'static str),
    ReferenceHashMismatch {
        expected: Hash256,
        actual: Hash256,
    },
    QualityAssertFailed {
        code: &'static str,
        reason: QualityReason,
    },
    MalformedEncoding,
}
impl fmt::Display for QualityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for QualityError {}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityAssert {
    pub metric: String,
    pub op: CompareOp,
    pub value: f64,
    pub unit: MetricUnit,
    pub coverage_min: f64,
}

impl QualityCertificate {
    pub fn measured(
        reference: &FrozenReference,
        coverage: f64,
        metrics: Vec<MetricValue>,
        budget: BudgetReceipt,
    ) -> Result<Self, QualityError> {
        validate_coverage(coverage)?;
        validate_hash(reference.reference_hash)?;
        validate_hashes_measured(&metrics)?;
        if metrics
            .iter()
            .any(|metric| !matches!(metric.state, MetricState::Measured { .. }))
        {
            return Err(QualityError::InvalidInput(
                "measured certificate contains an unmeasured metric",
            ));
        }
        let evidence_hash = evidence_hash(reference.reference_hash, coverage, &metrics, &budget);
        let certificate_hash = certificate_hash(
            QualityState::Measured,
            reference.reference_hash,
            coverage,
            Some(evidence_hash),
            &metrics,
            &budget,
            None,
        );
        Ok(Self::Measured {
            reference_hash: reference.reference_hash,
            coverage,
            evidence_hash,
            metrics,
            budget,
            certificate_hash,
        })
    }
    pub fn indeterminate(
        reference: &FrozenReference,
        reason: QualityReason,
        bounds: Option<MetricBounds>,
        budget: BudgetReceipt,
    ) -> Result<Self, QualityError> {
        validate_hash(reference.reference_hash)?;
        if let Some(bounds) = bounds.as_ref() {
            validate_bounds(bounds.lower, bounds.upper)?;
        }
        let certificate_hash = certificate_hash(
            QualityState::Indeterminate,
            reference.reference_hash,
            0.0,
            None,
            &[],
            &budget,
            Some(&reason),
        );
        Ok(Self::Indeterminate {
            reference_hash: reference.reference_hash,
            reason,
            bounds,
            budget,
            certificate_hash,
        })
    }
    pub fn unchecked(
        reference: &FrozenReference,
        reason: QualityReason,
        budget: BudgetReceipt,
    ) -> Result<Self, QualityError> {
        validate_hash(reference.reference_hash)?;
        let certificate_hash = certificate_hash(
            QualityState::Unchecked,
            reference.reference_hash,
            0.0,
            None,
            &[],
            &budget,
            Some(&reason),
        );
        Ok(Self::Unchecked {
            reference_hash: reference.reference_hash,
            reason,
            budget,
            certificate_hash,
        })
    }
    pub fn state(&self) -> QualityState {
        match self {
            Self::Measured { .. } => QualityState::Measured,
            Self::Indeterminate { .. } => QualityState::Indeterminate,
            Self::Unchecked { .. } => QualityState::Unchecked,
        }
    }
    pub fn reference_hash(&self) -> Hash256 {
        match self {
            Self::Measured { reference_hash, .. }
            | Self::Indeterminate { reference_hash, .. }
            | Self::Unchecked { reference_hash, .. } => *reference_hash,
        }
    }
    pub fn certificate_hash(&self) -> Hash256 {
        match self {
            Self::Measured {
                certificate_hash, ..
            }
            | Self::Indeterminate {
                certificate_hash, ..
            }
            | Self::Unchecked {
                certificate_hash, ..
            } => *certificate_hash,
        }
    }
    pub fn assert_evaluate(
        &self,
        expected_reference_hash: Hash256,
        assertions: &[QualityAssert],
    ) -> Result<(), QualityError> {
        if expected_reference_hash != self.reference_hash() {
            return Err(QualityError::ReferenceHashMismatch {
                expected: expected_reference_hash,
                actual: self.reference_hash(),
            });
        }
        let Self::Measured {
            coverage, metrics, ..
        } = self
        else {
            return Err(QualityError::QualityAssertFailed {
                code: QUALITY_ASSERT_FAILED,
                reason: match self {
                    Self::Indeterminate { reason, .. } | Self::Unchecked { reason, .. } => {
                        reason.clone()
                    }
                    Self::Measured { .. } => QualityReason::InvalidEvidence,
                },
            });
        };
        for assertion in assertions {
            validate_coverage(assertion.coverage_min)?;
            validate_number(assertion.value)?;
            let metric = metrics
                .iter()
                .find(|metric| metric.name == assertion.metric)
                .ok_or(QualityError::QualityAssertFailed {
                    code: QUALITY_ASSERT_FAILED,
                    reason: QualityReason::MetricUndefined,
                })?;
            if *coverage < assertion.coverage_min {
                return Err(QualityError::QualityAssertFailed {
                    code: QUALITY_ASSERT_FAILED,
                    reason: QualityReason::CoverageInsufficient,
                });
            }
            let MetricState::Measured {
                coverage: metric_coverage,
                value,
                evidence_hash,
            } = metric.state
            else {
                return Err(QualityError::QualityAssertFailed {
                    code: QUALITY_ASSERT_FAILED,
                    reason: QualityReason::InvalidEvidence,
                });
            };
            if metric.unit != assertion.unit
                || metric_coverage < assertion.coverage_min
                || evidence_hash == [0; 32]
                || !compare(assertion.op, value, assertion.value)
            {
                return Err(QualityError::QualityAssertFailed {
                    code: QUALITY_ASSERT_FAILED,
                    reason: QualityReason::CoverageInsufficient,
                });
            }
        }
        Ok(())
    }
    pub fn assert(
        &self,
        expected_reference_hash: Hash256,
        assertions: &[QualityAssert],
    ) -> Result<(), QualityError> {
        self.assert_evaluate(expected_reference_hash, assertions)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, QualityError> {
        let mut out = Vec::new();
        out.extend_from_slice(b"EQCF");
        push_u16(&mut out, 1);
        match self {
            Self::Measured {
                reference_hash,
                coverage,
                evidence_hash,
                metrics,
                budget,
                certificate_hash,
            } => {
                out.push(0);
                encode_common(&mut out, *reference_hash, *certificate_hash, budget);
                push_f64(&mut out, *coverage);
                out.extend_from_slice(evidence_hash);
                push_u32(&mut out, metrics.len() as u32);
                for metric in metrics {
                    encode_metric(&mut out, metric);
                }
            }
            Self::Indeterminate {
                reference_hash,
                reason,
                bounds,
                budget,
                certificate_hash,
            } => {
                out.push(1);
                encode_common(&mut out, *reference_hash, *certificate_hash, budget);
                reason.encode(&mut out);
                encode_bounds(&mut out, bounds.as_ref());
            }
            Self::Unchecked {
                reference_hash,
                reason,
                budget,
                certificate_hash,
            } => {
                out.push(2);
                encode_common(&mut out, *reference_hash, *certificate_hash, budget);
                reason.encode(&mut out);
            }
        }
        Ok(out)
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, QualityError> {
        let mut r = Reader::new(bytes);
        if r.take(4)? != b"EQCF" || r.u16()? != 1 {
            return Err(QualityError::MalformedEncoding);
        };
        let state = r.u8()?;
        let reference_hash = r.hash()?;
        let certificate_hash = r.hash()?;
        let budget = decode_budget(&mut r)?;
        let result = match state {
            0 => {
                let coverage = r.f64()?;
                let evidence_hash = r.hash()?;
                let count = r.count()?;
                let mut metrics = Vec::with_capacity(count);
                for _ in 0..count {
                    metrics.push(decode_metric(&mut r)?);
                }
                Self::Measured {
                    reference_hash,
                    coverage,
                    evidence_hash,
                    metrics,
                    budget,
                    certificate_hash,
                }
            }
            1 => Self::Indeterminate {
                reference_hash,
                reason: QualityReason::from_reader(&mut r)?,
                bounds: decode_bounds(&mut r)?,
                budget,
                certificate_hash,
            },
            2 => Self::Unchecked {
                reference_hash,
                reason: QualityReason::from_reader(&mut r)?,
                budget,
                certificate_hash,
            },
            _ => return Err(QualityError::MalformedEncoding),
        };
        if !r.done() {
            return Err(QualityError::MalformedEncoding);
        };
        validate_certificate(&result)?;
        Ok(result)
    }
}

fn validate_certificate(certificate: &QualityCertificate) -> Result<(), QualityError> {
    if certificate.reference_hash() == [0; 32] || certificate.certificate_hash() == [0; 32] {
        return Err(QualityError::MalformedEncoding);
    }
    let expected = match certificate {
        QualityCertificate::Measured {
            reference_hash,
            coverage,
            evidence_hash: expected_evidence,
            metrics,
            budget,
            ..
        } => {
            validate_coverage(*coverage)?;
            validate_hash(*expected_evidence)?;
            validate_hashes_measured(metrics)?;
            if metrics
                .iter()
                .any(|metric| !matches!(metric.state, MetricState::Measured { .. }))
            {
                return Err(QualityError::MalformedEncoding);
            }
            if evidence_hash(*reference_hash, *coverage, metrics, budget) != *expected_evidence {
                return Err(QualityError::MalformedEncoding);
            }
            certificate_hash(
                QualityState::Measured,
                *reference_hash,
                *coverage,
                Some(*expected_evidence),
                metrics,
                budget,
                None,
            )
        }
        QualityCertificate::Indeterminate {
            reference_hash,
            reason,
            bounds,
            budget,
            ..
        } => {
            if let Some(bounds) = bounds {
                validate_bounds(bounds.lower, bounds.upper)?;
            }
            certificate_hash(
                QualityState::Indeterminate,
                *reference_hash,
                0.0,
                None,
                &[],
                budget,
                Some(reason),
            )
        }
        QualityCertificate::Unchecked {
            reference_hash,
            reason,
            budget,
            ..
        } => certificate_hash(
            QualityState::Unchecked,
            *reference_hash,
            0.0,
            None,
            &[],
            budget,
            Some(reason),
        ),
    };
    if expected != certificate.certificate_hash() {
        return Err(QualityError::MalformedEncoding);
    }
    Ok(())
}
fn validate_hashes_measured(metrics: &[MetricValue]) -> Result<(), QualityError> {
    for metric in metrics {
        validate_threshold(metric.threshold)?;
        match metric.state {
            MetricState::Measured {
                coverage,
                value,
                evidence_hash,
            } => {
                validate_coverage(coverage)?;
                validate_number(value)?;
                validate_hash(evidence_hash)?;
            }
            MetricState::Indeterminate {
                ref lower_bound,
                ref upper_bound,
                ..
            } => validate_bounds(*lower_bound, *upper_bound)?,
            MetricState::Unchecked { .. } => {}
        }
    }
    Ok(())
}
fn validate_threshold(threshold: Threshold) -> Result<(), QualityError> {
    validate_number(threshold.value)
}
fn validate_coverage(value: f64) -> Result<(), QualityError> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(())
    } else {
        Err(QualityError::InvalidInput("coverage"))
    }
}
fn validate_number(value: f64) -> Result<(), QualityError> {
    value
        .is_finite()
        .then_some(())
        .ok_or(QualityError::InvalidInput("non-finite value"))
}
fn validate_hash(hash: Hash256) -> Result<(), QualityError> {
    (hash != [0; 32])
        .then_some(())
        .ok_or(QualityError::InvalidInput("empty hash"))
}
fn validate_bounds(lower: Option<f64>, upper: Option<f64>) -> Result<(), QualityError> {
    if lower.is_none() && upper.is_none() {
        return Ok(());
    }
    if let Some(value) = lower {
        validate_number(value)?;
    }
    if let Some(value) = upper {
        validate_number(value)?;
    }
    if let (Some(lower), Some(upper)) = (lower, upper)
        && lower > upper
    {
        return Err(QualityError::InvalidInput("bounds"));
    }
    Ok(())
}
fn compare(op: CompareOp, left: f64, right: f64) -> bool {
    match op {
        CompareOp::LessEqual => left <= right,
        CompareOp::GreaterEqual => left >= right,
        CompareOp::Equal => {
            (left - right).abs() <= f64::EPSILON * left.abs().max(right.abs()).max(1.0)
        }
    }
}
fn evidence_hash(
    reference_hash: Hash256,
    coverage: f64,
    metrics: &[MetricValue],
    budget: &BudgetReceipt,
) -> Hash256 {
    let mut out = Vec::new();
    out.extend_from_slice(b"energon.quality-evidence.v1");
    out.extend_from_slice(&reference_hash);
    push_f64(&mut out, coverage);
    push_u32(&mut out, metrics.len() as u32);
    for metric in metrics {
        encode_metric(&mut out, metric);
    }
    encode_budget(&mut out, budget);
    sha256(&out)
}
fn certificate_hash(
    state: QualityState,
    reference_hash: Hash256,
    coverage: f64,
    evidence_hash: Option<Hash256>,
    metrics: &[MetricValue],
    budget: &BudgetReceipt,
    reason: Option<&QualityReason>,
) -> Hash256 {
    let mut out = Vec::new();
    out.extend_from_slice(b"energon.quality-certificate.v1");
    out.push(match state {
        QualityState::Measured => 0,
        QualityState::Indeterminate => 1,
        QualityState::Unchecked => 2,
    });
    out.extend_from_slice(&reference_hash);
    push_f64(&mut out, coverage);
    match evidence_hash {
        Some(hash) => {
            out.push(1);
            out.extend_from_slice(&hash)
        }
        None => out.push(0),
    }
    push_u32(&mut out, metrics.len() as u32);
    for metric in metrics {
        encode_metric(&mut out, metric);
    }
    encode_budget(&mut out, budget);
    if let Some(reason) = reason {
        reason.encode(&mut out)
    } else {
        out.push(255)
    }
    sha256(&out)
}

fn encode_common(
    out: &mut Vec<u8>,
    reference_hash: Hash256,
    certificate_hash: Hash256,
    budget: &BudgetReceipt,
) {
    out.extend_from_slice(&reference_hash);
    out.extend_from_slice(&certificate_hash);
    encode_budget(out, budget)
}
fn encode_metric(out: &mut Vec<u8>, metric: &MetricValue) {
    push_string(out, &metric.name);
    push_string(out, &metric.method);
    out.push(metric.unit.tag());
    out.push(metric.threshold.op.tag());
    push_f64(out, metric.threshold.value);
    out.push(metric.threshold.unit.tag());
    match &metric.state {
        MetricState::Measured {
            coverage,
            value,
            evidence_hash,
        } => {
            out.push(0);
            push_f64(out, *coverage);
            push_f64(out, *value);
            out.extend_from_slice(evidence_hash)
        }
        MetricState::Indeterminate {
            reason,
            lower_bound,
            upper_bound,
        } => {
            out.push(1);
            reason.encode(out);
            encode_opt_f64(out, *lower_bound);
            encode_opt_f64(out, *upper_bound)
        }
        MetricState::Unchecked { reason } => {
            out.push(2);
            reason.encode(out)
        }
    }
}
fn decode_metric(r: &mut Reader<'_>) -> Result<MetricValue, QualityError> {
    let name = r.string()?;
    let method = r.string()?;
    let unit = MetricUnit::from_tag(r.u8()?)?;
    let op = CompareOp::from_tag(r.u8()?)?;
    let threshold = Threshold {
        op,
        value: r.f64()?,
        unit: MetricUnit::from_tag(r.u8()?)?,
    };
    let state = match r.u8()? {
        0 => MetricState::Measured {
            coverage: r.f64()?,
            value: r.f64()?,
            evidence_hash: r.hash()?,
        },
        1 => MetricState::Indeterminate {
            reason: QualityReason::from_reader(r)?,
            lower_bound: decode_opt_f64(r)?,
            upper_bound: decode_opt_f64(r)?,
        },
        2 => MetricState::Unchecked {
            reason: QualityReason::from_reader(r)?,
        },
        _ => return Err(QualityError::MalformedEncoding),
    };
    let metric = MetricValue {
        name,
        method,
        unit,
        threshold,
        state,
    };
    validate_hashes_measured(std::slice::from_ref(&metric))?;
    Ok(metric)
}
fn encode_bounds(out: &mut Vec<u8>, bounds: Option<&MetricBounds>) {
    match bounds {
        Some(bounds) => {
            out.push(1);
            encode_opt_f64(out, bounds.lower);
            encode_opt_f64(out, bounds.upper);
            out.push(bounds.unit.tag())
        }
        None => out.push(0),
    }
}
fn decode_bounds(r: &mut Reader<'_>) -> Result<Option<MetricBounds>, QualityError> {
    if r.u8()? == 0 {
        return Ok(None);
    };
    Ok(Some(MetricBounds {
        lower: decode_opt_f64(r)?,
        upper: decode_opt_f64(r)?,
        unit: MetricUnit::from_tag(r.u8()?)?,
    }))
}
fn encode_opt_f64(out: &mut Vec<u8>, value: Option<f64>) {
    match value {
        Some(value) => {
            out.push(1);
            push_f64(out, value)
        }
        None => out.push(0),
    }
}
fn decode_opt_f64(r: &mut Reader<'_>) -> Result<Option<f64>, QualityError> {
    if r.u8()? == 0 {
        return Ok(None);
    };
    Ok(Some(r.f64()?))
}
fn encode_budget(out: &mut Vec<u8>, budget: &BudgetReceipt) {
    for state in [&budget.page, &budget.memory, &budget.spill] {
        encode_resource(out, state)
    }
}
fn decode_budget(r: &mut Reader<'_>) -> Result<BudgetReceipt, QualityError> {
    Ok(BudgetReceipt {
        page: decode_resource(r)?,
        memory: decode_resource(r)?,
        spill: decode_resource(r)?,
    })
}
fn encode_resource(out: &mut Vec<u8>, resource: &ResourceState<u64>) {
    for measure in [&resource.reserved, &resource.live, &resource.peak] {
        match measure {
            BudgetMeasure::Measured { value } => {
                out.push(0);
                push_u64(out, *value)
            }
            BudgetMeasure::Indeterminate {
                reason,
                lower_bound,
                upper_bound,
            } => {
                out.push(1);
                out.push(reason.tag());
                encode_opt_u64(out, *lower_bound);
                encode_opt_u64(out, *upper_bound)
            }
            BudgetMeasure::Unchecked { reason } => {
                out.push(2);
                out.push(reason.tag())
            }
        }
    }
}
fn decode_resource(r: &mut Reader<'_>) -> Result<ResourceState<u64>, QualityError> {
    Ok(ResourceState {
        reserved: decode_budget_measure(r)?,
        live: decode_budget_measure(r)?,
        peak: decode_budget_measure(r)?,
    })
}
fn decode_budget_measure(r: &mut Reader<'_>) -> Result<BudgetMeasure<u64>, QualityError> {
    Ok(match r.u8()? {
        0 => BudgetMeasure::Measured { value: r.u64()? },
        1 => BudgetMeasure::Indeterminate {
            reason: BudgetReason::from_tag(r.u8()?)?,
            lower_bound: decode_opt_u64(r)?,
            upper_bound: decode_opt_u64(r)?,
        },
        2 => BudgetMeasure::Unchecked {
            reason: BudgetReason::from_tag(r.u8()?)?,
        },
        _ => return Err(QualityError::MalformedEncoding),
    })
}
fn encode_opt_u64(out: &mut Vec<u8>, value: Option<u64>) {
    match value {
        Some(value) => {
            out.push(1);
            push_u64(out, value)
        }
        None => out.push(0),
    }
}
fn decode_opt_u64(r: &mut Reader<'_>) -> Result<Option<u64>, QualityError> {
    if r.u8()? == 0 {
        return Ok(None);
    };
    Ok(Some(r.u64()?))
}
fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes())
}
fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes())
}
fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes())
}
fn push_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_bits().to_le_bytes())
}
fn push_string(out: &mut Vec<u8>, value: &str) {
    push_u32(out, value.len() as u32);
    out.extend_from_slice(value.as_bytes())
}
struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], QualityError> {
        let end = self
            .offset
            .checked_add(n)
            .ok_or(QualityError::MalformedEncoding)?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or(QualityError::MalformedEncoding)?;
        self.offset = end;
        Ok(value)
    }
    fn done(&self) -> bool {
        self.offset == self.bytes.len()
    }
    fn u8(&mut self) -> Result<u8, QualityError> {
        Ok(*self
            .take(1)?
            .first()
            .ok_or(QualityError::MalformedEncoding)?)
    }
    fn u16(&mut self) -> Result<u16, QualityError> {
        Ok(u16::from_le_bytes(
            self.take(2)?
                .try_into()
                .map_err(|_| QualityError::MalformedEncoding)?,
        ))
    }
    fn u32(&mut self) -> Result<u32, QualityError> {
        Ok(u32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| QualityError::MalformedEncoding)?,
        ))
    }
    fn u64(&mut self) -> Result<u64, QualityError> {
        Ok(u64::from_le_bytes(
            self.take(8)?
                .try_into()
                .map_err(|_| QualityError::MalformedEncoding)?,
        ))
    }
    fn f64(&mut self) -> Result<f64, QualityError> {
        let value = f64::from_bits(self.u64()?);
        validate_number(value)?;
        Ok(value)
    }
    fn hash(&mut self) -> Result<Hash256, QualityError> {
        self.take(32)?
            .try_into()
            .map_err(|_| QualityError::MalformedEncoding)
    }
    fn string(&mut self) -> Result<String, QualityError> {
        let len = self.u32()? as usize;
        if len > MAX_TEXT {
            return Err(QualityError::MalformedEncoding);
        };
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| QualityError::MalformedEncoding)
    }
    fn count(&mut self) -> Result<usize, QualityError> {
        let count = self.u32()? as usize;
        if count > MAX_ITEMS {
            Err(QualityError::MalformedEncoding)
        } else {
            Ok(count)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::reference::{FrozenReference, FrozenReferenceOptions};
    use crate::{Mesh, MeshColumns};
    use energon_core::Column;
    fn reference() -> FrozenReference {
        let mesh = Mesh::new(MeshColumns {
            positions: [
                Column::from_slice(&[0.0, 1.0, 0.0]),
                Column::from_slice(&[0.0, 0.0, 1.0]),
                Column::from_slice(&[0.0, 0.0, 0.0]),
            ],
            corner_vertices: Column::from_slice(&[0, 1, 2]),
            ..MeshColumns::default()
        })
        .expect("mesh");
        FrozenReference::from_mesh(&mesh, FrozenReferenceOptions::default()).expect("reference")
    }
    #[test]
    fn tri_state_round_trip_and_assertions() {
        let reference = reference();
        let metric = MetricValue::measured(
            "deviation_max",
            "centroid",
            MetricUnit::Meters,
            Threshold {
                op: CompareOp::LessEqual,
                value: 1.0,
                unit: MetricUnit::Meters,
            },
            1.0,
            0.25,
            [7; 32],
        )
        .expect("metric");
        let budget = BudgetReceipt {
            page: ResourceState {
                reserved: BudgetMeasure::Measured { value: 3 },
                live: BudgetMeasure::Unchecked {
                    reason: BudgetReason::CounterUnavailable,
                },
                peak: BudgetMeasure::Indeterminate {
                    reason: BudgetReason::NotCollected,
                    lower_bound: Some(1),
                    upper_bound: None,
                },
            },
            memory: ResourceState::measured(4, 5, 6),
            spill: ResourceState::measured(0, 0, 0),
        };
        let certificate = QualityCertificate::measured(&reference, 1.0, vec![metric], budget)
            .expect("certificate");
        let bytes = certificate.to_bytes().expect("encode");
        assert_eq!(
            QualityCertificate::from_bytes(&bytes).expect("decode"),
            certificate
        );
        assert!(
            certificate
                .assert_evaluate(
                    reference.reference_hash,
                    &[QualityAssert {
                        metric: "deviation_max".into(),
                        op: CompareOp::LessEqual,
                        value: 1.0,
                        unit: MetricUnit::Meters,
                        coverage_min: 1.0
                    }]
                )
                .is_ok()
        );
        assert!(QualityCertificate::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        let mut tampered = bytes.clone();
        tampered[39] ^= 1;
        assert!(QualityCertificate::from_bytes(&tampered).is_err());
        let unchecked = BudgetMeasure::Unchecked {
            reason: BudgetReason::CounterUnavailable,
        };
        let unchecked_bytes = unchecked.to_bytes();
        assert_eq!(
            BudgetMeasure::from_bytes(&unchecked_bytes).expect("budget decode"),
            unchecked
        );
        assert!(unchecked_bytes.len() < BudgetMeasure::Measured { value: 0_u64 }.to_bytes().len());
    }
    #[test]
    fn unchecked_and_indeterminate_reject_assert() {
        let reference = reference();
        let budget = BudgetReceipt {
            page: ResourceState::measured(0, 0, 0),
            memory: ResourceState::measured(0, 0, 0),
            spill: ResourceState::measured(0, 0, 0),
        };
        for certificate in [
            QualityCertificate::unchecked(&reference, QualityReason::NotRun, budget.clone())
                .expect("unchecked"),
            QualityCertificate::indeterminate(&reference, QualityReason::ReadFailed, None, budget)
                .expect("indeterminate"),
        ] {
            assert!(matches!(
                certificate.assert_evaluate(reference.reference_hash, &[]),
                Err(QualityError::QualityAssertFailed {
                    code: QUALITY_ASSERT_FAILED,
                    ..
                })
            ));
        }
    }
}
