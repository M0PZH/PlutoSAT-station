//! DVB-S2 PL core set-up (TX and RX) and shared helpers.

pub mod rx;
pub mod tx;

use std::f64::consts::PI;

/// Number of PL scrambling Gold codes (n must be below this).
pub const GOLD_CODES: u32 = 262143;

/// x LFSR state of the PL scrambler advanced by `n` steps (`gold_x()` of
/// the C tools; state bit k holds x(i+k)).
pub fn gold_x(n: u32) -> u32 {
    let mut x = 1u32;
    for _ in 0..n {
        let fb = (x ^ (x >> 7)) & 1;
        x = (x >> 1) | (fb << 17);
    }
    x
}

/// The two x-sequence initial states for Gold code `n`, as written to
/// GOLD_XA / GOLD_XB: `(gold_x(n), gold_x(n + 131072))`
/// (`txmodel.gold_init()`).
pub fn gold_init(n: u32) -> (u32, u32) {
    (gold_x(n), gold_x(n + 131072))
}

/// Unscaled RRC impulse response at time `t` (in symbols), exactly the
/// expression of the C tools and Python models.
pub(crate) fn rrc(t: f64, a: f64) -> f64 {
    if t.abs() < 1e-12 {
        1.0 - a + 4.0 * a / PI
    } else if ((4.0 * a * t).abs() - 1.0).abs() < 1e-9 {
        a / 2f64.sqrt() * ((1.0 + 2.0 / PI) * (PI / (4.0 * a)).sin() + (1.0 - 2.0 / PI) * (PI / (4.0 * a)).cos())
    } else {
        ((PI * t * (1.0 - a)).sin() + 4.0 * a * t * (PI * t * (1.0 + a)).cos())
            / (PI * t * (1.0 - (4.0 * a * t) * (4.0 * a * t)))
    }
}

/// Error from a set-up computation (invalid parameter combination).
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// `(uint32_t)(int64_t)llround(x)`: C's round-half-away conversion of an
/// NCO step to a 32-bit register word.
pub(crate) fn llround_u32(x: f64) -> u32 {
    (x.round() as i64) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gold_zero() {
        assert_eq!(gold_init(0).0, 1);
        // x advanced by 2^18 - 1 steps is back at the start (m-sequence)
        assert_eq!(gold_x(GOLD_CODES), 1);
    }
}
