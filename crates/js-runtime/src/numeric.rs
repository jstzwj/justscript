//! Numeric conversions shared by operators and binary data views.

/// ECMA-262 ToUint32 after ToNumber. The low bits also implement the
/// narrower integer conversions. Values beyond i64 can still contribute
/// significant bits up to (but excluding) 2^84.
#[inline]
pub fn number_word(x: f64) -> u32 {
    if x.abs() < 9223372036854775808.0 {
        return x as i64 as u32;
    }
    let bits = x.to_bits();
    let shift = ((bits >> 52) & 0x7ff) - (1023 + 52);
    if shift >= 32 {
        // Includes infinities and NaNs.
        return 0;
    }
    let low = (bits as u32) << shift;
    if x < 0.0 {
        low.wrapping_neg()
    } else {
        low
    }
}

/// Convert directly from binary64 to binary16. Going through f32 could
/// round a value to a midpoint and then round again in the wrong direction.
#[inline]
pub fn encode_float16(x: f64) -> u16 {
    let sign = ((x.to_bits() >> 48) as u16) & 0x8000;
    let x = x.abs();
    if x < 1.0 / 16384.0 {
        return sign | (x * 16777216.0).round_ties_even() as u16;
    }
    if x >= 65520.0 || x.is_nan() {
        return sign | if x.is_nan() { 0x7e00 } else { 0x7c00 };
    }
    // Remove the exponent bias difference, then discard 42 significand
    // bits. Add half a step only when the retained low bit is odd.
    let bits = x.to_bits() - ((1023 - 15) << 52);
    let bias = (1 << 41) - 1 + ((bits >> 42) & 1);
    sign | ((bits + bias) >> 42) as u16
}

#[inline]
pub fn decode_float16(bits: u16) -> f64 {
    let sign = u64::from(bits & 0x8000) << 48;
    let mag = u64::from(bits & 0x7fff);
    let value = match mag >> 10 {
        0 => (mag as f64 * (1.0 / 16777216.0)).to_bits(),
        31 => (0x7ff << 52) | ((mag & 0x3ff) << 42),
        _ => (mag << 42) + ((1023 - 15) << 52),
    };
    f64::from_bits(sign | value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_half_and_midpoint_rounds_to_nearest_even() {
        for bits in 0..=u16::MAX {
            let n = decode_float16(bits);
            if n.is_nan() {
                assert!(decode_float16(encode_float16(n)).is_nan());
            } else {
                assert_eq!(encode_float16(n), bits);
            }
            if bits & 0x7fff >= 0x7bff {
                continue;
            }
            let next = decode_float16(bits + 1);
            let mid = (n + next) * 0.5;
            assert_eq!(encode_float16(mid), bits + (bits & 1));
            assert_eq!(encode_float16(f64::from_bits(mid.to_bits() - 1)), bits);
            assert_eq!(encode_float16(f64::from_bits(mid.to_bits() + 1)), bits + 1);
        }
        assert_eq!(encode_float16(65519.99999), 0x7bff);
        assert_eq!(encode_float16(-65520.0), 0xfc00);
    }
}
