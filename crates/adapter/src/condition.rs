//! Evaluate the guards of a fully prepared plan against a private working
//! snapshot. The caller owns snapshot isolation and final validation/publication.
use crate::plan::{Argument, Code, Code::*, Comparison, Error, Prepared, Step};
use crate::registry::{Metric, Op};
use std::cmp::Ordering::{self, Equal, Greater, Less};

/// Canonical, unrounded measurements. Fractions use the entry population.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reading {
    Count(u64),
    Ratio { numerator: u64, denominator: u64 },
    Metres(f64),
    Boolean(bool),
}

/// Only reliable closed bounds may be supplied as Bounded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Evidence {
    Exact(Reading),
    Bounded { lower: Reading, upper: Reading },
    Sampled,
    Unchecked,
    Undefined,
}

/// Implement on an isolated draft. No operation may publish changes or
/// perform external side effects. Resolve selection membership at use time
/// and recheck emptiness on guarded writes. Missing measurements fail closed.
pub trait Draft {
    fn apply(&mut self, index: usize, step: &Step) -> Result<(), Code>;

    fn measure(&self, _metric: &Metric) -> Result<Evidence, Code> {
        Err(Unsupported)
    }
}

#[derive(Debug, PartialEq)]
pub struct Staged<D> {
    pub draft: D,
    /// One-based indices of body steps skipped by false guards.
    pub skipped: Vec<usize>,
}

impl Prepared {
    /// Walk the flattened plan in order. Failure drops the draft, including
    /// writes preceding a false assertion. Success is still private.
    pub fn stage<D: Draft>(&self, mut draft: D) -> Result<Staged<D>, Error> {
        let mut skipped = Vec::new();
        let mut index = 0;
        while let Some(step) = self.plan.steps().get(index) {
            index += 1;
            let skip = match step.command.op {
                Op::Assert | Op::When => condition(&draft, step),
                _ => draft.apply(index, step).map(|()| 0),
            }
            .map_err(|code| Error {
                code,
                first_error_step: index,
            })?;
            skipped.extend(index + 1..=index + skip);
            index += skip;
        }
        Ok(Staged { draft, skipped })
    }
}

fn condition(draft: &impl Draft, step: &Step) -> Result<usize, Code> {
    use Argument::*;
    let [Metric(metric), Compare(cmp), limit, rest @ ..] = &step.args[..] else {
        return Err(BadArgs);
    };
    let limit = match *limit {
        Count(n) => Reading::Count(n),
        Ratio {
            numerator,
            denominator,
        } => Reading::Ratio {
            numerator,
            denominator,
        },
        Metres(v) => Reading::Metres(v),
        Boolean(b) => Reading::Boolean(b),
        _ => return Err(BadArgs),
    };
    let evidence = draft.measure(metric)?;
    // These v1 methods have no proof-producing backend. Reject even a
    // mislabeled cached value supplied by an external Draft implementation.
    if matches!(metric.name, "wall_min_m" | "hausdorff_max")
        && matches!(evidence, Evidence::Exact(_) | Evidence::Bounded { .. })
    {
        return Err(Indeterminate);
    }
    if evidence.satisfies(*cmp, limit)? {
        Ok(0)
    } else if let [Body(len)] = rest {
        Ok(*len)
    } else {
        Err(AssertFailed)
    }
}

impl Reading {
    fn compare(self, other: Self) -> Result<Ordering, Code> {
        match (self, other) {
            (Self::Count(a), Self::Count(b)) => Ok(a.cmp(&b)),
            (Self::Boolean(a), Self::Boolean(b)) => Ok(a.cmp(&b)),
            (Self::Metres(a), Self::Metres(b)) => {
                if !a.is_finite() || !b.is_finite() || a < 0. || b < 0. {
                    return Err(Indeterminate);
                }
                a.partial_cmp(&b).ok_or(Indeterminate)
            }
            (
                Self::Ratio {
                    numerator: a,
                    denominator: b,
                },
                Self::Ratio {
                    numerator: c,
                    denominator: d,
                },
            ) => {
                if b == 0 || d == 0 {
                    return Err(UndefinedMetric);
                }
                if a > b || c > d {
                    return Err(Indeterminate);
                }
                // The product of any two u64 values fits in u128.
                Ok((u128::from(a) * u128::from(d)).cmp(&(u128::from(c) * u128::from(b))))
            }
            _ => Err(Indeterminate),
        }
    }
}

impl Evidence {
    pub(crate) fn satisfies(self, cmp: Comparison, limit: Reading) -> Result<bool, Code> {
        let (lo, hi) = match self {
            Self::Unchecked => return Err(Unsupported),
            Self::Sampled => return Err(Indeterminate),
            Self::Undefined => return Err(UndefinedMetric),
            Self::Exact(value) => (value, value),
            Self::Bounded { lower, upper } => {
                if lower.compare(upper)? == Greater {
                    return Err(Indeterminate);
                }
                (lower, upper)
            }
        };
        let (lo, hi) = (lo.compare(limit)?, hi.compare(limit)?);
        // Both ends must prove the same outcome. For == and !=, opposite
        // sides of the threshold also leave equality undecidable.
        let (pass, fail) = match cmp {
            Comparison::Lt => (hi == Less, lo != Less),
            Comparison::Le => (hi != Greater, lo == Greater),
            Comparison::Gt => (lo == Greater, hi != Greater),
            Comparison::Ge => (lo != Less, hi == Less),
            Comparison::Eq => (lo == Equal && hi == Equal, hi == Less || lo == Greater),
            Comparison::Ne => (hi == Less || lo == Greater, lo == Equal && hi == Equal),
        };
        if pass {
            Ok(true)
        } else if fail {
            Ok(false)
        } else {
            Err(Indeterminate)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Comparison::*;
    use Evidence::*;
    use Reading::*;

    #[test]
    fn inclusive_exclusive_and_disjoint_bounds() {
        let bounds = |a, b| Bounded {
            lower: Count(a),
            upper: Count(b),
        };
        for (cmp, below, equal, above) in [
            (Eq, false, true, false),
            (Ne, true, false, true),
            (Lt, true, false, false),
            (Le, true, true, false),
            (Gt, false, false, true),
            (Ge, false, true, true),
        ] {
            for (lo, hi, result) in [
                (0, 1, Ok(below)),
                (2, 2, Ok(equal)),
                (3, 4, Ok(above)),
                (0, 4, Err(Indeterminate)),
                (
                    1,
                    2,
                    if below == equal {
                        Ok(equal)
                    } else {
                        Err(Indeterminate)
                    },
                ),
                (
                    2,
                    3,
                    if above == equal {
                        Ok(equal)
                    } else {
                        Err(Indeterminate)
                    },
                ),
                (3, 1, Err(Indeterminate)),
            ] {
                assert_eq!(bounds(lo, hi).satisfies(cmp, Count(2)), result);
            }
        }
    }

    #[test]
    fn invalid_evidence_cannot_prove_a_guard() {
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.] {
            assert_eq!(
                Exact(Metres(v)).satisfies(Ne, Metres(0.)),
                Err(Indeterminate)
            );
        }
        assert_eq!(
            Exact(Count(0)).satisfies(Eq, Metres(0.)),
            Err(Indeterminate)
        );
        let ratio = |numerator, denominator| Ratio {
            numerator,
            denominator,
        };
        let max = u64::MAX;
        let limit = ratio(max - 1, max);
        for (a, b, expected) in [
            (0, 0, Err(UndefinedMetric)),
            (2, 1, Err(Indeterminate)),
            (max, max, Ok(false)),
            (max - 1, max, Ok(true)),
        ] {
            assert_eq!(Exact(ratio(a, b)).satisfies(Le, limit), expected);
        }
    }
}
