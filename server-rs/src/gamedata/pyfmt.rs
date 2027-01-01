//! Number formatting identical to the Python reference extractors (tools/re), so the Rust output can
//! be checked byte for byte against them: `repr(float)`, `format(x, "g")` and fixed decimals.

/// Splits Rust's shortest round-trip scientific form ("1.2345e-5") into (negative, digits, exponent),
/// where the value is 0.d1d2d3... × 10^(exponent+1) in Python's terms (exponent of the first digit).
fn shortest(x: f64) -> (bool, String, i32) {
    let s = format!("{:e}", x.abs());
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = digits.trim_end_matches('0').to_string();
    (x.is_sign_negative(), if digits.is_empty() { "0".to_string() } else { digits }, exp.parse().unwrap_or(0))
}

fn exponent(e: i32) -> String {
    format!("e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
}

/// Python's `repr(float)`: shortest round-trip digits; fixed notation for exponents -4..16 with at
/// least one decimal ("1.0"), scientific otherwise ("1e-05", "1.5e+16").
pub fn repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x < 0.0 { "-inf" } else { "inf" }.into();
    }
    let (neg, digits, e) = shortest(x);
    let sign = if neg { "-" } else { "" };
    if x == 0.0 {
        return format!("{sign}0.0");
    }
    if (-4..16).contains(&e) {
        let body = if e >= 0 {
            let int_len = (e + 1) as usize;
            if digits.len() <= int_len {
                format!("{}{}.0", digits, "0".repeat(int_len - digits.len()))
            } else {
                format!("{}.{}", &digits[..int_len], &digits[int_len..])
            }
        } else {
            format!("0.{}{}", "0".repeat((-e - 1) as usize), digits)
        };
        format!("{sign}{body}")
    } else {
        let mant = if digits.len() > 1 { format!("{}.{}", &digits[..1], &digits[1..]) } else { digits };
        format!("{sign}{mant}{}", exponent(e))
    }
}

/// Python's `format(x, "g")` (6 significant digits, trailing zeros removed).
pub fn g(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x < 0.0 { "-inf" } else { "inf" }.into();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0" } else { "0" }.into();
    }
    // Round to 6 significant digits first; the rounded value's exponent picks the notation.
    let s = format!("{:.5e}", x);
    let (mant, exp) = s.split_once('e').unwrap();
    let e: i32 = exp.parse().unwrap();
    if (-4..6).contains(&e) {
        let fixed = format!("{:.*}", (5 - e) as usize, x);
        let t = if fixed.contains('.') { fixed.trim_end_matches('0').trim_end_matches('.').to_string() } else { fixed };
        t
    } else {
        let m = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
        format!("{m}{}", exponent(e))
    }
}

/// Python's `f"{x:.Nf}"`.
pub fn fixed(x: f64, decimals: usize) -> String {
    format!("{:.*}", decimals, x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_python() {
        // Expected values printed by CPython 3.11.
        for (x, want) in [(1.0, "1.0"), (0.5, "0.5"), (-2.0, "-2.0"), (0.1f32 as f64, "0.10000000149011612"), (1e-5, "1e-05"),
            (1.5e16, "1.5e+16"), (123456789.0, "123456789.0"), (0.0001, "0.0001"), (-0.0, "-0.0"), (1e16, "1e+16")]
        {
            assert_eq!(repr(x), want, "repr({x})");
        }
        for (x, want) in [(1.0, "1"), (0.5, "0.5"), (100.0, "100"), (1e6, "1e+06"), (123456.0, "123456"), (1234567.0, "1.23457e+06"),
            (0.0001, "0.0001"), (0.00001, "1e-05"), (-3.5, "-3.5"), (0.1f32 as f64, "0.1"), (0.0, "0")]
        {
            assert_eq!(g(x), want, "g({x})");
        }
    }
}
