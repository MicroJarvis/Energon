//! Account for decimal -> binary64 -> shortest decimal in addition to
//! storage quantization. Re-parsing the formatted value cannot detect loss.
use crate::Mat3;

// Certify common exact numbers, including large dyadic anchors. For a
// decimal c * 10^e, strip powers of two and check the remaining factor of
// five. A coefficient below 2^52 also ensures that no different decimal
// of equal or shorter precision can round to this binary64 value.
fn exact_short(token: &str) -> bool {
    let (mantissa, exponent) = token.split_once(['e', 'E']).unwrap_or((token, "0"));
    let Ok(exponent) = exponent.parse::<i64>() else {
        return false;
    };
    let fractional = mantissa.split_once('.').map_or(0, |(_, frac)| frac.len());
    let digits = mantissa.trim_start_matches(['+', '-']).replace('.', "");
    let significant = digits.trim_end_matches('0');
    let Ok(c) = significant.parse::<u64>() else {
        return false;
    };
    if c == 0 || c >= 1 << 52 {
        return false;
    }
    let shift = (digits.len() - significant.len()) as i64 - fractional as i64;
    let Some(e) = exponent.checked_add(shift) else {
        return false;
    };
    // 5^23 already exceeds 2^53. Larger powers cannot pass either check.
    if !(-22..=22).contains(&e) {
        return false;
    }
    let fives = 5_u64.pow(e.unsigned_abs() as u32);
    if e < 0 {
        c.is_multiple_of(fives)
    } else {
        (c >> c.trailing_zeros())
            .checked_mul(fives)
            .is_some_and(|odd| odd < 1 << 53)
    }
}

pub(super) fn bound(token: &str, value: f64) -> f64 {
    if value == 0. {
        let mantissa = token.split(['e', 'E']).next().unwrap();
        return if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            f64::INFINITY // nonzero text underflowed
        } else {
            0.
        };
    }
    if exact_short(token) {
        return 0.;
    }
    // The input and shortest output both round to value. The entire
    // rounding interval is at most one ULP, including subnormal values.
    (value.abs() * f64::EPSILON).next_up()
}

pub(super) fn output_bound(value: f64) -> f64 {
    bound(&value.to_string(), value)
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
