//! `JsBigInt` — ECMAScript BigInt 任意精度整数（十进制字符串存储 + 算术/位运算/类型化数组互转）。
//! 阶段 4 从原 value.rs 机械搬出。

use super::*;
/// An arbitrary-precision integer.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct JsBigInt(pub String);

impl JsBigInt {
    /// The mathematical value modulo 2^64, used by BigInt typed-array stores.
    pub fn low_u64(&self) -> u64 {
        let (negative, digits) = self
            .0
            .strip_prefix('-')
            .map_or((false, self.0.as_str()), |digits| (true, digits));
        let magnitude = digits.bytes().fold(0u64, |acc, digit| {
            acc.wrapping_mul(10)
                .wrapping_add((digit.saturating_sub(b'0')) as u64)
        });
        if negative {
            magnitude.wrapping_neg()
        } else {
            magnitude
        }
    }

    pub fn from_i64(n: i64) -> JsBigInt {
        JsBigInt(n.to_string())
    }

    /// Parse an already-validated ECMAScript BigInt literal into an exact,
    /// radix-independent decimal representation.
    pub fn from_literal(raw: &str) -> JsBigInt {
        let cleaned = raw.strip_suffix('n').unwrap_or(raw).replace('_', "");
        let (radix, digits) = if let Some(digits) = cleaned
            .strip_prefix("0x")
            .or_else(|| cleaned.strip_prefix("0X"))
        {
            (16, digits)
        } else if let Some(digits) = cleaned
            .strip_prefix("0o")
            .or_else(|| cleaned.strip_prefix("0O"))
        {
            (8, digits)
        } else if let Some(digits) = cleaned
            .strip_prefix("0b")
            .or_else(|| cleaned.strip_prefix("0B"))
        {
            (2, digits)
        } else {
            (10, cleaned.as_str())
        };

        let mut decimal = vec![0u8];
        for digit in digits.chars() {
            let value = digit
                .to_digit(radix)
                .expect("BigInt literal must be validated before compilation");
            let mut carry = value;
            for place in &mut decimal {
                let next = u32::from(*place) * radix + carry;
                *place = (next % 10) as u8;
                carry = next / 10;
            }
            while carry != 0 {
                decimal.push((carry % 10) as u8);
                carry /= 10;
            }
        }
        while decimal.len() > 1 && decimal.last() == Some(&0) {
            decimal.pop();
        }
        JsBigInt(
            decimal
                .into_iter()
                .rev()
                .map(|digit| char::from(b'0' + digit))
                .collect(),
        )
    }

    /// StringToBigInt (ECMA-262 §7.1.4.1.2): parse a `StringNumericLiteral` to
    /// an exact BigInt. Accepts leading/trailing whitespace and the
    /// `0x`/`0o`/`0b`/decimal integer forms. A leading `+`/`-` sign is part of
    /// the `StrDecimalLiteral` production ONLY — the
    /// Hex/Octal/BinaryIntegerLiteral productions take no sign — so a signed
    /// `"+0x.."`/`"-0o.."` is NOT a BigInt string (→ `None`, matching V8).
    /// Returns `None` for any other input (the spec's NaN outcome), including a
    /// sign with no following digits, a bare `"-"`, or `"1e0"` (exponent syntax
    /// is not an integer literal). An empty/whitespace-only string parses to
    /// `0n`.
    pub fn parse(text: &str) -> Option<JsBigInt> {
        // StringToBigInt trims the same §11.2 `StrWhiteSpace` as StringToNumber
        // (WhiteSpace ∪ LineTerminator), which Rust's `str::trim` over-accepts
        // (it admits U+0085) and under-accepts (it leaves U+FEFF).
        let t = text.trim_matches(is_str_white_space);
        if t.is_empty() {
            return Some(Self::zero());
        }
        let (signed, neg, body) = match t.as_bytes().first() {
            Some(b'-') => (true, true, &t[1..]),
            Some(b'+') => (true, false, &t[1..]),
            _ => (false, false, t),
        };
        if body.is_empty() {
            return None;
        }
        let mag = if let Some(d) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            if signed {
                return None;
            }
            Self::parse_radix(d, 16)?
        } else if let Some(d) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            if signed {
                return None;
            }
            Self::parse_radix(d, 8)?
        } else if let Some(d) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
            if signed {
                return None;
            }
            Self::parse_radix(d, 2)?
        } else if body.bytes().all(|b| b.is_ascii_digit()) {
            body.to_string()
        } else {
            return None;
        };
        Some(Self::with_sign(mag, neg))
    }

    /// Convert a run of `digits` in `radix` to a normalized non-negative
    /// decimal magnitude string. Returns `None` on any digit outside the radix
    /// or an empty body. Shared by `parse` and the compiler's `from_literal`.
    fn parse_radix(digits: &str, radix: u32) -> Option<String> {
        if digits.is_empty() {
            return None;
        }
        let mut decimal = vec![0u8];
        for c in digits.chars() {
            let value = c.to_digit(radix)?;
            let mut carry = value;
            for place in &mut decimal {
                let next = u32::from(*place) * radix + carry;
                *place = (next % 10) as u8;
                carry = next / 10;
            }
            while carry != 0 {
                decimal.push((carry % 10) as u8);
                carry /= 10;
            }
        }
        while decimal.len() > 1 && decimal.last() == Some(&0) {
            decimal.pop();
        }
        Some(
            decimal
                .into_iter()
                .rev()
                .map(|d| char::from(b'0' + d))
                .collect(),
        )
    }

    // ---- arithmetic (the inner String is a normalized signed decimal: "0",
    // or "-" + magnitude with no leading zeros) -----------------------------

    pub fn zero() -> Self {
        JsBigInt("0".into())
    }

    pub fn is_zero(&self) -> bool {
        self.0 == "0"
    }
    pub fn is_negative(&self) -> bool {
        self.0.starts_with('-')
    }
    /// The magnitude as a non-negative decimal string (no sign, no leading
    /// zeros except `"0"`).
    pub fn magnitude_str(&self) -> &str {
        self.0.strip_prefix('-').unwrap_or(&self.0)
    }

    pub fn abs(&self) -> Self {
        JsBigInt(self.magnitude_str().to_string())
    }
    pub fn negated(&self) -> Self {
        if self.is_zero() {
            JsBigInt::zero()
        } else if self.is_negative() {
            JsBigInt(self.magnitude_str().to_string())
        } else {
            JsBigInt(format!("-{}", self.0))
        }
    }

    /// Attach a sign to a magnitude string, normalizing away "-0" and leading
    /// zeros (so every arithmetic result is canonical).
    fn with_sign(mag: String, neg: bool) -> JsBigInt {
        let mag = mag.trim_start_matches('0');
        if mag.is_empty() {
            JsBigInt::zero()
        } else if neg {
            JsBigInt(format!("-{mag}"))
        } else {
            JsBigInt(mag.to_string())
        }
    }

    /// Compare two non-negative decimal magnitude strings by numeric value.
    fn cmp_mag(a: &str, b: &str) -> std::cmp::Ordering {
        let a = a.trim_start_matches('0');
        let b = b.trim_start_matches('0');
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Equal => a.cmp(b),
            ord => ord,
        }
    }

    /// Signed comparison (`self` minus `other`).
    pub fn cmp_signed(&self, other: &JsBigInt) -> std::cmp::Ordering {
        let mag = Self::cmp_mag(self.magnitude_str(), other.magnitude_str());
        match (self.is_negative(), other.is_negative()) {
            (false, false) => mag,
            (true, true) => mag.reverse(),
            (false, true) => std::cmp::Ordering::Greater,
            (true, false) => std::cmp::Ordering::Less,
        }
    }

    /// Magnitude add of two non-negative digit strings → non-negative sum.
    fn add_mag(a: &str, b: &str) -> String {
        let a: Vec<u8> = a.bytes().map(|c| c - b'0').collect();
        let b: Vec<u8> = b.bytes().map(|c| c - b'0').collect();
        let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
        let (mut i, mut j, mut carry) = (a.len() as isize - 1, b.len() as isize - 1, 0u8);
        while i >= 0 || j >= 0 || carry > 0 {
            let da = if i >= 0 { a[i as usize] } else { 0 };
            let db = if j >= 0 { b[j as usize] } else { 0 };
            let s = da + db + carry;
            out.push(s % 10);
            carry = s / 10;
            i -= 1;
            j -= 1;
        }
        out.iter().rev().map(|d| (b'0' + d) as char).collect()
    }

    /// Magnitude subtract `b` from `a` (assumes `a >= b`, both non-negative).
    fn sub_mag(a: &str, b: &str) -> String {
        let a: Vec<u8> = a.bytes().map(|c| c - b'0').collect();
        let b: Vec<u8> = b.bytes().map(|c| c - b'0').collect();
        let mut out = Vec::with_capacity(a.len());
        let (mut i, mut j, mut borrow) = (a.len() as isize - 1, b.len() as isize - 1, 0i32);
        while i >= 0 {
            let da = a[i as usize] as i32;
            let db = if j >= 0 { b[j as usize] as i32 } else { 0 };
            let mut d = da - db - borrow;
            if d < 0 {
                d += 10;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(d as u8);
            i -= 1;
            j -= 1;
        }
        while out.len() > 1 && *out.last().unwrap() == 0 {
            out.pop();
        }
        out.iter().rev().map(|d| (b'0' + d) as char).collect()
    }

    pub fn add(&self, other: &JsBigInt) -> JsBigInt {
        if self.is_negative() == other.is_negative() {
            Self::with_sign(
                Self::add_mag(self.magnitude_str(), other.magnitude_str()),
                self.is_negative(),
            )
        } else {
            let (am, bm) = (self.magnitude_str(), other.magnitude_str());
            match Self::cmp_mag(am, bm) {
                std::cmp::Ordering::Equal => JsBigInt::zero(),
                std::cmp::Ordering::Greater => {
                    Self::with_sign(Self::sub_mag(am, bm), self.is_negative())
                }
                std::cmp::Ordering::Less => {
                    Self::with_sign(Self::sub_mag(bm, am), other.is_negative())
                }
            }
        }
    }

    pub fn sub(&self, other: &JsBigInt) -> JsBigInt {
        self.add(&other.negated())
    }

    fn mul_mag(a: &str, b: &str) -> String {
        if Self::cmp_mag(a, "0") == std::cmp::Ordering::Equal
            || Self::cmp_mag(b, "0") == std::cmp::Ordering::Equal
        {
            return "0".to_string();
        }
        let a: Vec<u8> = a.bytes().map(|c| c - b'0').collect();
        let b: Vec<u8> = b.bytes().map(|c| c - b'0').collect();
        let mut prod = vec![0u32; a.len() + b.len()];
        for i in (0..a.len()).rev() {
            let mut carry = 0u32;
            for j in (0..b.len()).rev() {
                let p = prod[i + j + 1] + a[i] as u32 * b[j] as u32 + carry;
                prod[i + j + 1] = p % 10;
                carry = p / 10;
            }
            prod[i] += carry;
        }
        let s: String = prod.iter().map(|&d| (b'0' + d as u8) as char).collect();
        s.trim_start_matches('0').to_string()
    }

    pub fn mul(&self, other: &JsBigInt) -> JsBigInt {
        Self::with_sign(
            Self::mul_mag(self.magnitude_str(), other.magnitude_str()),
            self.is_negative() != other.is_negative(),
        )
    }

    /// Quotient and remainder, truncated toward ZERO (ECMA-262 BigInt `/` and
    /// `%`); the remainder takes the sign of the dividend. Returns `None` for a
    /// zero divisor (the caller raises a RangeError).
    pub fn div_rem(&self, other: &JsBigInt) -> Option<(JsBigInt, JsBigInt)> {
        if other.is_zero() {
            return None;
        }
        let (q_mag, r_mag) = Self::divrem_mag(self.magnitude_str(), other.magnitude_str());
        let q = Self::with_sign(q_mag, self.is_negative() != other.is_negative());
        let r = Self::with_sign(r_mag, self.is_negative());
        Some((q, r))
    }

    /// Schoolbook long division of two non-negative magnitude strings.
    fn divrem_mag(a: &str, b: &str) -> (String, String) {
        if Self::cmp_mag(b, "1") == std::cmp::Ordering::Equal {
            return (a.to_string(), "0".to_string());
        }
        let mut rem = String::new();
        let mut quo = String::new();
        for ch in a.chars() {
            rem.push(ch);
            rem = rem.trim_start_matches('0').to_string();
            if rem.is_empty() {
                rem = "0".to_string();
            }
            let mut qdigit = 0u8;
            let mut prod = "0".to_string();
            for cand in 1u8..=9 {
                let p = Self::mul_mag(b, &cand.to_string());
                if Self::cmp_mag(&p, &rem) != std::cmp::Ordering::Greater {
                    qdigit = cand;
                    prod = p;
                } else {
                    break;
                }
            }
            quo.push((b'0' + qdigit) as char);
            rem = Self::sub_mag(&rem, &prod);
            if rem.is_empty() {
                rem = "0".to_string();
            }
        }
        let quo = quo.trim_start_matches('0').to_string();
        (if quo.is_empty() { "0".to_string() } else { quo }, rem)
    }

    /// `self ** exp`. Returns `None` for a negative exponent (the caller raises
    /// a RangeError); a huge exponent that does not fit a `u64` also yields
    /// `None`.
    pub fn pow(&self, exp: &JsBigInt) -> Option<JsBigInt> {
        if exp.is_negative() {
            return None;
        }
        let mut k: u64 = exp.magnitude_str().parse().ok()?;
        let mut result = JsBigInt("1".into());
        let mut base = self.clone();
        while k > 0 {
            if k & 1 == 1 {
                result = result.mul(&base);
            }
            k >>= 1;
            if k > 0 {
                base = base.mul(&base);
            }
        }
        Some(result)
    }

    /// Lossy conversion to `f64` (the value of `Number(bigint)`): huge
    /// magnitudes saturate to ±Infinity, matching IEEE-754 rounding.
    pub fn to_f64(&self) -> f64 {
        self.0.parse::<f64>().unwrap_or_else(|_| {
            if self.is_negative() {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        })
    }

    /// Radix string representation (ECMA-262 §6.1.6.2.23 /
    /// `BigInt.prototype.toString` radix algorithm) for an integer radix in
    /// `2..=36`. Pure integer arithmetic on the decimal magnitude — it NEVER
    /// goes through `f64`, so values far beyond `Number.MAX_SAFE_INTEGER` render
    /// exactly. Letters `a`-`z` are the digits 10-35; a negative value is
    /// prefixed with `-`; `0` renders as `"0"`. The caller validates the radix.
    pub fn to_radix(&self, radix: u32) -> String {
        debug_assert!((2..=36).contains(&radix));
        if self.is_zero() {
            return "0".to_string();
        }
        let negative = self.is_negative();
        let mut magnitude = self.abs();
        let divisor = JsBigInt::from_i64(i64::from(radix));
        let mut digits: Vec<u32> = Vec::new();
        while !magnitude.is_zero() {
            // divisor ∈ 2..=36 (never zero) → div_rem always Some; the
            // remainder is non-negative (magnitude ≥ 0) and strictly < radix.
            let (quotient, remainder) = magnitude.div_rem(&divisor).unwrap();
            digits.push(remainder.magnitude_str().parse().unwrap_or(0));
            magnitude = quotient;
        }
        let mut s: String = digits
            .iter()
            .rev()
            .map(|&d| char::from_digit(d, radix).unwrap_or('?'))
            .collect();
        if negative {
            s.insert(0, '-');
        }
        s
    }

    // ---- bitwise (two's complement of arbitrary width) --------------------

    /// Number of magnitude bits (≥1; `"0"` → 1).
    fn bit_len(&self) -> usize {
        Self::to_bits_mag(self.magnitude_str()).len()
    }

    /// Magnitude → LSB-first bit vector (non-negative value).
    fn to_bits_mag(mag: &str) -> Vec<bool> {
        let mut digits: Vec<u8> = mag.bytes().map(|c| c - b'0').collect();
        if digits.iter().all(|&d| d == 0) {
            return vec![false];
        }
        let mut bits = Vec::new();
        while !digits.iter().all(|&d| d == 0) {
            let mut rem = 0u8;
            for d in digits.iter_mut() {
                let cur = rem * 10 + *d;
                *d = cur / 2;
                rem = cur % 2;
            }
            bits.push(rem == 1);
        }
        bits
    }

    /// LSB-first bit vector → magnitude decimal string.
    fn from_bits_mag(bits: &[bool]) -> String {
        let mut val = "0".to_string();
        let mut pow2 = "1".to_string();
        for &b in bits {
            if b {
                val = Self::add_mag(&val, &pow2);
            }
            pow2 = Self::add_mag(&pow2, &pow2);
        }
        val
    }

    /// Two's-complement representation in `width` bits (LSB-first), sign-extended.
    fn to_twos_complement(&self, width: usize) -> Vec<bool> {
        let mag = Self::to_bits_mag(self.magnitude_str());
        let mut bits = vec![false; width];
        // Place the magnitude (|self|) into the low bits, zeros above.
        for (i, &b) in mag.iter().take(width).enumerate() {
            bits[i] = b;
        }
        if self.is_negative() {
            // 2^width - |self|: invert the FULL width-wide representation, then +1.
            for b in bits.iter_mut() {
                *b = !*b;
            }
            let mut carry = true;
            for b in bits.iter_mut() {
                if carry {
                    if *b {
                        *b = false;
                    } else {
                        *b = true;
                        carry = false;
                    }
                }
            }
        }
        bits
    }

    /// Interpret an LSB-first two's-complement bit vector back into a BigInt.
    fn from_twos_complement(bits: &[bool]) -> JsBigInt {
        let n = bits.len();
        if n == 0 {
            return JsBigInt::zero();
        }
        if *bits.last().unwrap() {
            // negative: |value| = invert + 1
            let mut inv: Vec<bool> = bits.iter().map(|&b| !b).collect();
            let mut carry = true;
            for b in inv.iter_mut() {
                if carry {
                    if *b {
                        *b = false;
                    } else {
                        *b = true;
                        carry = false;
                    }
                }
            }
            JsBigInt(format!("-{}", Self::from_bits_mag(&inv)))
        } else {
            JsBigInt(Self::from_bits_mag(bits))
        }
    }

    pub fn bit_and(&self, other: &JsBigInt) -> JsBigInt {
        let w = self.bit_len().max(other.bit_len()) + 1;
        let a = self.to_twos_complement(w);
        let b = other.to_twos_complement(w);
        Self::from_twos_complement(
            &a.iter()
                .zip(b.iter())
                .map(|(x, y)| *x & *y)
                .collect::<Vec<_>>(),
        )
    }
    pub fn bit_or(&self, other: &JsBigInt) -> JsBigInt {
        let w = self.bit_len().max(other.bit_len()) + 1;
        let a = self.to_twos_complement(w);
        let b = other.to_twos_complement(w);
        Self::from_twos_complement(
            &a.iter()
                .zip(b.iter())
                .map(|(x, y)| *x | *y)
                .collect::<Vec<_>>(),
        )
    }
    pub fn bit_xor(&self, other: &JsBigInt) -> JsBigInt {
        let w = self.bit_len().max(other.bit_len()) + 1;
        let a = self.to_twos_complement(w);
        let b = other.to_twos_complement(w);
        Self::from_twos_complement(
            &a.iter()
                .zip(b.iter())
                .map(|(x, y)| *x ^ *y)
                .collect::<Vec<_>>(),
        )
    }
    /// `~self = -(self + 1)`.
    pub fn bit_not(&self) -> JsBigInt {
        self.add(&JsBigInt("1".into())).negated()
    }

    /// Maximum bit length of a BigInt produced by a shift, guarding against
    /// runaway allocation (`1n << 1_000_000_000_000n` would otherwise try to
    /// allocate ~125 GB). In the spirit of V8's `kMaxBigIntBits` (1,000,000).
    pub const MAX_BIGINT_BITS: u64 = 1 << 20; // 1,048,576 bits ≈ 128 KiB

    /// `self << count` (multiply by 2^count). A negative `count` reverses
    /// direction (a left shift by `-n` is a right shift by `n`), matching
    /// ECMA-262 §13.15: `1n << -1n` is `0n`. `None` for an unbounded count or a
    /// shift that would exceed [`MAX_BIGINT_BITS`] (a runaway `1n <<
    /// 1_000_000_000_000n` must not allocate ~125 GB); the caller raises
    /// RangeError.
    pub fn shl(&self, count: &JsBigInt) -> Option<JsBigInt> {
        if count.is_negative() {
            return self.shr(&count.negated());
        }
        // `0n << anything` is `0n` regardless of the (possibly unbounded)
        // count, and avoids allocating a colossal zero buffer.
        if self.is_zero() {
            return Some(JsBigInt::zero());
        }
        // A count that overflows `u64` implies a result astronomically beyond
        // the bit cap; the caller raises RangeError.
        let n: u64 = count.magnitude_str().parse().ok()?;
        // The result's bit length is `bit_len(self) + n`; cap on the OUTPUT
        // size, not on `n` alone (a value already near the cap shifted by a
        // modest `n` would otherwise bust it).
        let self_bits = self.bit_len() as u64;
        if n > Self::MAX_BIGINT_BITS || self_bits + n > Self::MAX_BIGINT_BITS {
            return None;
        }
        let mut bits = Self::to_bits_mag(self.magnitude_str());
        let mut out = vec![false; n as usize];
        out.append(&mut bits);
        Some(Self::with_sign(
            Self::from_bits_mag(&out),
            self.is_negative(),
        ))
    }

    /// `self >> count` (arithmetic — floor division by 2^count, per ECMA-262
    /// §13.5.7.1). A negative `count` reverses direction (a right shift by
    /// `-n` is a left shift by `n`): `8n >> -1n` is `16n`. `None` only for an
    /// unbounded count.
    pub fn shr(&self, count: &JsBigInt) -> Option<JsBigInt> {
        if count.is_negative() {
            return self.shl(&count.negated());
        }
        // Arithmetic right shift on the two's-complement rep = floor(/ 2^n).
        let value_width = self.bit_len().max(1) + 1;
        // A count that overflows `usize` is, by construction, ≥ `value_width`,
        // so the shift sign-extends fully: `1n >> huge` → `0n`, `-1n >> huge`
        // → `-1n`. Parsing it into `usize` would fail and (via `?`) wrongly
        // surface as a RangeError.
        let n = match count.magnitude_str().parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                return Some(if self.is_negative() {
                    JsBigInt("-1".into())
                } else {
                    JsBigInt::zero()
                });
            }
        };
        if n == 0 {
            return Some(self.clone());
        }
        // Shifting by at least the value's width sign-extends fully: 0 for a
        // non-negative value, -1 for a negative one. Short-circuit before
        // allocating a `value_width + n` two's-complement buffer for a runaway
        // shift count (which would otherwise OOM).
        if n >= value_width {
            return Some(if self.is_negative() {
                JsBigInt("-1".into())
            } else {
                JsBigInt::zero()
            });
        }
        let w = value_width + n;
        let bits = self.to_twos_complement(w);
        let sign = *bits.last().unwrap();
        let mut out = vec![false; w];
        for i in 0..(w - n) {
            out[i] = bits[i + n];
        }
        for b in out.iter_mut().skip(w - n) {
            *b = sign;
        }
        Some(Self::from_twos_complement(&out))
    }
}

// 阶段 6:BigInt 本体进入 GC 堆(Value 变体单指针化)。String 载荷无
// GC 子引用,Trace 为空。
impl crate::gc::Trace for JsBigInt {
    fn trace(&self, _visitor: &mut dyn crate::gc::Visitor) {}
}
impl crate::gc::GcObject for JsBigInt {}
