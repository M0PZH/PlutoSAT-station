//! printf-compatible number formatting, so status lines match the C tools
//! character for character.

fn nonfinite(v: f64) -> Option<String> {
    if v.is_nan() {
        Some("nan".into())
    } else if v.is_infinite() {
        Some(if v > 0.0 { "inf".into() } else { "-inf".into() })
    } else {
        None
    }
}

/// `%.{prec}e`.
pub fn e(v: f64, prec: usize) -> String {
    if let Some(s) = nonfinite(v) {
        return s;
    }
    let s = format!("{:.*e}", prec, v);
    let (mant, exp) = s.split_once('e').unwrap();
    let x: i32 = exp.parse().unwrap();
    format!("{}e{}{:02}", mant, if x < 0 { '-' } else { '+' }, x.abs())
}

/// `%.{prec}f` (`plus`: `%+.{prec}f`).
pub fn f(v: f64, prec: usize, plus: bool) -> String {
    if let Some(s) = nonfinite(v) {
        return if plus && !s.starts_with('-') { format!("+{s}") } else { s };
    }
    if plus {
        format!("{:+.*}", prec, v)
    } else {
        format!("{:.*}", prec, v)
    }
}

/// `%.{prec}g`.
pub fn g(v: f64, prec: usize) -> String {
    if let Some(s) = nonfinite(v) {
        return s;
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let p = prec.max(1);
    let s = format!("{:.*e}", p - 1, v);
    let (mant, exp) = s.split_once('e').unwrap();
    let x: i32 = exp.parse().unwrap();
    let strip = |s: String| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    if x >= -4 && x < p as i32 {
        strip(format!("{:.*}", (p as i32 - 1 - x) as usize, v))
    } else {
        format!("{}e{}{:02}", strip(mant.to_string()), if x < 0 { '-' } else { '+' }, x.abs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printf() {
        assert_eq!(e(1.5e-5, 2), "1.50e-05");
        assert_eq!(e(0.0, 1), "0.0e+00");
        assert_eq!(e(f64::NAN, 2), "nan");
        assert_eq!(e(1e100, 2), "1.00e+100");
        assert_eq!(f(-0.3, 0, true), "-0");
        assert_eq!(f(12.0, 0, true), "+12");
        assert_eq!(g(1.0, 3), "1");
        assert_eq!(g(0.0123456, 3), "0.0123");
        assert_eq!(g(1.5e-5, 3), "1.5e-05");
        assert_eq!(g(0.00099996, 3), "0.001");
        assert_eq!(g(123456.0, 3), "1.23e+05");
    }
}
