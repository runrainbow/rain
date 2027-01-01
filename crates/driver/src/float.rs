//! `Float64#to_s` as `rain dev --api` writes the values it reads from a
//! program (runtime/rain_rt.c formats them the same way): the shortest
//! decimal that reads back as the same value, always with a `.0` or
//! fraction, and scientific notation (`1.0e+20`, `1.5e-7`)
//! outside 1e-4 ≤ |x| < 1e16. NaN and infinities print as
//! `NaN`, `Infinity` and `-Infinity`.

/// Formats a `Float32`: the shortest decimal that reads back as the same
/// `Float32`, laid out as [`to_s`] lays out a `Float64`.
pub fn to_s32(v: f32) -> String {
    if !v.is_finite() || v == 0.0 {
        return to_s(f64::from(v));
    }
    layout(&format!("{:e}", v.abs()), v < 0.0)
}

/// Formats a float.
pub fn to_s(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    // Rust's `{:e}` gives the shortest round-trip digits: "1.2345e3".
    layout(&format!("{:e}", v.abs()), v < 0.0)
}

/// Lays out shortest digits in `{:e}` form ("1.2345e3") as `Float64#to_s` does.
fn layout(e: &str, negative: bool) -> String {
    let (mantissa, exp) = e.split_once('e').expect("exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if negative { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let point = exp + 1; // digits before the decimal point
        let s = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point as usize >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            format!(
                "{}.{}",
                &digits[..point as usize],
                &digits[point as usize..]
            )
        };
        format!("{sign}{s}")
    } else {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() { "0" } else { rest };
        let esign = if exp < 0 { "-" } else { "+" };
        format!("{sign}{first}.{rest}e{esign}{}", exp.abs())
    }
}

#[cfg(test)]
mod tests {
    use super::to_s;

    #[test]
    fn formats() {
        assert_eq!(to_s(1.0), "1.0");
        assert_eq!(to_s(3.5), "3.5");
        assert_eq!(to_s(-0.25), "-0.25");
        assert_eq!(to_s(0.1), "0.1");
        assert_eq!(to_s(100.0), "100.0");
        assert_eq!(to_s(123456.789), "123456.789");
        assert_eq!(to_s(1e20), "1.0e+20");
        assert_eq!(to_s(1.5e-7), "1.5e-7");
        assert_eq!(to_s(0.0001), "0.0001");
        assert_eq!(to_s(f64::NAN), "NaN");
        assert_eq!(to_s(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(to_s(0.1 + 0.2), "0.30000000000000004");
    }
}
