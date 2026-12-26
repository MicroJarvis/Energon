//! Account for decimal -> binary64 -> shortest decimal in addition to
//! storage quantization. Re-parsing the formatted value cannot detect loss.
use super::ObjProblem as Problem;
use crate::{ContractError, Mat3};

// Never feed an unbounded mantissa/exponent pair to binary64 parsing.
// Exponent saturation in the parser can lose a digit *before* cancellation
// against the decimal point. Count all places first, even on 1 MiB lines.
pub(super) fn parse(token: &str, field: &'static str, row: usize) -> Result<(f64, f64), Problem> {
    let invalid = Problem::InvalidRecord(field);
    let nonfinite = || {
        Problem::Contract(ContractError::NonFiniteValue {
            field,
            index: Some(row),
        })
    };
    let unsigned = token.strip_prefix(['+', '-']).unwrap_or(token);
    if ["nan", "inf", "infinity"]
        .iter()
        .any(|s| unsigned.eq_ignore_ascii_case(s))
    {
        return Err(nonfinite());
    }
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid);
    }
    // An i32 overflow cannot be cancelled by at most MAX_LINE places.
    let exponent = exponent.parse::<i32>().unwrap_or_else(|_| {
        if exponent.starts_with('-') {
            i32::MIN
        } else {
            i32::MAX
        }
    });
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(invalid);
    }
    let digits = mantissa.replace('.', "");
    let significant = digits.trim_end_matches('0');
    let shift = (digits.len() - significant.len()) as i32 - fraction.len() as i32;
    let significant = significant.trim_start_matches('0');
    let sign = if token.starts_with('-') { -1. } else { 1. };
    if significant.is_empty() {
        return Ok((sign * 0., 0.));
    }
    // No silent truncation of a long nonzero tail. Only bounded, normalized
    // literals reach the correctly rounded conversion below.
    if significant.len() > 38 {
        return Err(Problem::Precision(field));
    }
    let e = exponent.saturating_add(shift);
    let order = e.saturating_add(significant.len() as i32 - 1);
    if order > 308 {
        return Err(nonfinite());
    }
    if order < -324 {
        return Err(Problem::Precision(field));
    }
    let value = sign
        * format!("{significant}e{e}")
            .parse::<f64>()
            .map_err(|_| invalid)?;
    if !value.is_finite() {
        return Err(nonfinite());
    }
    if value == 0. {
        return Err(Problem::Precision(field));
    }
    let error = if exact_short(significant, e) {
        0.
    } else {
        // Both the reduced literal and its shortest output round to value.
        // Cover their entire rounding interval, including subnormal values.
        rounding_bound(value)
    };
    Ok((value, error))
}

pub(super) fn rounding_bound(value: f64) -> f64 {
    (value.abs() * f64::EPSILON).next_up()
}

// Certify common exact numbers, including large dyadic anchors. For a
// decimal c * 10^e, strip powers of two and check the remaining factor of
// five. A coefficient below 2^52 also ensures that no different decimal
// of equal or shorter precision can round to this binary64 value.
fn exact_short(significant: &str, e: i32) -> bool {
    let Ok(c) = significant.parse::<u64>() else {
        return false;
    };
    if c >= 1 << 52 {
        return false;
    }
    // 5^23 already exceeds 2^53. Larger powers cannot pass either check.
    if !(-22..=22).contains(&e) {
        return false;
    }
    let fives = 5_u64.pow(e.unsigned_abs());
    if e < 0 {
        c.is_multiple_of(fives)
    } else {
        (c >> c.trailing_zeros())
            .checked_mul(fives)
            .is_some_and(|odd| odd < 1 << 53)
    }
}

pub(super) fn output_bound(value: f64) -> f64 {
    parse(&value.to_string(), "output", 0).map_or(f64::INFINITY, |(_, bound)| bound)
}

pub(super) fn world_bound(linear: Mat3, error: [f64; 3]) -> [f64; 3] {
    // Errors may have opposite signs even when the coordinates cancel.
    std::array::from_fn(|i| {
        linear
            .row(i)
            .into_iter()
            .zip(error)
            .map(|(a, e)| a.abs() * e)
            .sum()
    })
}
