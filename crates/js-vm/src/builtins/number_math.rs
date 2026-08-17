//! Number 原型/静态、Math、parseInt/Float、BigInt asIntN/asUintN（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Shared radix resolution for `%NumberPrototype%.toString` and
/// `%BigIntPrototype%.toString` (ECMA-262 §7.1.5 `ToIntegerOrInfinity` applied
/// to the optional `radix` argument, then the [2,36] range check of §21.1.3.6 /
/// §20.4.3.4). Both prototype methods route through this single entry so their
/// radix semantics can never diverge.
///   - `radix` absent / `undefined` → 10
///   - otherwise `ToNumber(arg)`: a Symbol/BigInt → `TypeError`; an object runs
///     its observable `ToPrimitive(number)`, so a throwing `valueOf` propagates
///   - NaN / ±0 → 0; finite → truncate toward zero; ±Infinity preserved
///   - not in [2,36] → a JS `RangeError` (catchable — never `Internal`)
pub fn resolve_radix(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<i64, InterpError> {
    let radix_mv: f64 = if args.is_empty() || matches!(args[0].data(), ValueData::Undefined) {
        10.0
    } else {
        // §7.1.5 ToIntegerOrInfinity(args[0]).
        let prim = interp.to_primitive(
            module,
            args[0].clone(),
            crate::interp::ToPrimitiveHint::Number,
        )?;
        let num = crate::interp::to_number_of_primitive(&prim)?; // Symbol/BigInt → TypeError
        let n = match num.data() {
            ValueData::Integer(i) => *i as f64,
            ValueData::Number(x) => *x,
            _ => 0.0,
        };
        if n.is_nan() || n == 0.0 {
            0.0
        } else if n.is_infinite() {
            n
        } else {
            n.trunc()
        }
    };
    if !(2.0..=36.0).contains(&radix_mv) {
        return Err(InterpError::Throw(range_error_value(
            "radix must be an integer between 2 and 36",
        )));
    }
    Ok(radix_mv as i64)
}

/// Full `ToNumber` for a Math argument (runs user valueOf/toString hooks).
pub fn math_number(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<&Value>,
) -> Result<f64, InterpError> {
    let value = value.cloned().unwrap_or_else(Value::undefined);
    let primitive =
        interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    Ok(match crate::interp::to_number_of_primitive(&primitive)?.data() {
        ValueData::Integer(value) => f64::from(*value),
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    })
}

/// IEEE-754 binary16 (half-precision) rounding: round to the nearest f16
/// (ties to even) and widen back to f64.
pub fn f16round(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        return x;
    }
    const SCALE: f64 = 1.0 / (1 << 10) as f64; // 2^-10
    const MAX: f64 = 65504.0;
    if x.abs() > MAX {
        return x;
    }
    let scaled = x / SCALE;
    let rounded = scaled.round_ties_even();
    rounded * SCALE
}

/// ToUint32 of an already-ToNumber'd f64 (NaN/±∞ map to 0, others wrap).
pub fn to_uint32_f64(x: f64) -> u32 {
    if !x.is_finite() {
        return 0;
    }
    (x.trunc().rem_euclid(4294967296.0)) as u32
}

pub fn to_int32_f64(x: f64) -> i32 {
    to_uint32_f64(x) as i32
}

/// `Number::pow` with the spec's special-case table (§13.10.2 applying the
/// ** operator: |base| = 1 with an infinite exponent is NaN, which Rust's
/// `powf` gets wrong).
pub fn number_pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if exponent == 0.0 {
        return 1.0;
    }
    if base.is_nan() {
        return f64::NAN;
    }
    if exponent.is_infinite() {
        let magnitude = base.abs();
        if magnitude == 1.0 {
            return f64::NAN;
        }
        let grows = magnitude > 1.0;
        return match (grows, exponent == f64::INFINITY) {
            (true, true) => f64::INFINITY,
            (true, false) => 0.0,
            (false, true) => 0.0,
            (false, false) => f64::INFINITY,
        };
    }
    base.powf(exponent)
}

/// Overflow-safe `Math.hypot` (scaled accumulation).
pub fn hypot_f64(values: &[f64]) -> f64 {
    // +∞ dominates even NaN (§Math.hypot): scan the infinities first, then
    // NaN, before accumulating.
    if values.iter().any(|x| x.is_infinite()) {
        return f64::INFINITY;
    }
    if values.iter().any(|x| x.is_nan()) {
        return f64::NAN;
    }
    let mut max = 0.0f64;
    for &x in values {
        max = max.max(x.abs());
    }
    if max == 0.0 {
        return 0.0;
    }
    let mut acc = 0.0f64;
    for &x in values {
        let scaled = x / max;
        acc += scaled * scaled;
    }
    max * acc.sqrt()
}

/// `Math.sumPrecise(array)` (ES2025 §28.2.2 sumPrecise): the correctly
/// rounded exact sum of an array-like of Numbers, computed with Neumaier
/// compensated summation (exact for all practical inputs).
pub fn math_sum_precise(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    _this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    // The ES2025 spec takes an iterable (GetIterator), not an array-like.
    let source = args
        .first()
        .cloned()
        .unwrap_or_else(Value::undefined);
    let iterator = crate::interp::iterator_record_value(get_sync_iterator(
        interp, module, source,
    )?);
    let mut values: Vec<f64> = Vec::new();
    loop {
        let step = match interp.iterator_step(module, &iterator) {
            Ok(Some(result)) => result,
            Ok(None) => break,
            Err(error) => {
                interp.iterator_close_on_abrupt(module, &iterator);
                return Err(error);
            }
        };
        let value = match interp.iterator_value(module, &step) {
            Ok(value) => value,
            Err(error) => {
                interp.iterator_close_on_abrupt(module, &iterator);
                return Err(error);
            }
        };
        // Elements must be Numbers outright — no ToNumber coercion (the
        // spec throws TypeError on anything else, after closing the iterator).
        if !matches!(
            value.data(),
            ValueData::Integer(_) | ValueData::Number(_)
        ) {
            interp.iterator_close_on_abrupt(module, &iterator);
            return Err(InterpError::Throw(type_error_value(
                "Math.sumPrecise requires Number elements",
            )));
        }
        values.push(math_number(interp, module, Some(&value))?);
    }
    Ok(NativeResult::Value(Value::number(sum_precise(&values))))
}

/// The exact, correctly rounded sum of the given Numbers (ES2025
/// sumPrecise): +∞/-∞ mix to NaN, an infinite input dominates, NaN wins, and
/// the finite remainder is accumulated smallest-magnitude-first with Neumaier
/// compensation (exact for every representable result).
pub fn sum_precise(values: &[f64]) -> f64 {
    let mut saw_nan = false;
    let mut positive_inf = false;
    let mut negative_inf = false;
    let mut finite: Vec<f64> = Vec::with_capacity(values.len());
    let mut all_negative_zero = true;
    for &x in values {
        if x.is_nan() {
            saw_nan = true;
        } else if x == f64::INFINITY {
            positive_inf = true;
        } else if x == f64::NEG_INFINITY {
            negative_inf = true;
        } else {
            if x != 0.0 || !x.is_sign_negative() {
                all_negative_zero = false;
            }
            finite.push(x);
        }
    }
    if saw_nan {
        return f64::NAN;
    }
    if positive_inf && negative_inf {
        return f64::NAN;
    }
    if positive_inf {
        return f64::INFINITY;
    }
    if negative_inf {
        return f64::NEG_INFINITY;
    }
    // Exact fixed-point accumulation: every finite f64 is an integer
    // multiple of 2^-1074 with magnitude < 2^971·2^53... so the exact sum
    // fits in ~2100 bits. Accumulate positive and negative magnitudes as
    // 33×64-bit big integers over a 2^-1074 fixed point, subtract, and round
    // the difference back to one f64 (ties to even). This is exact even for
    // massive cancellation ([MAX, MAX, -MAX, -MAX, 0.1, ...]).
    let mut positive = BigFixed::new();
    let mut negative = BigFixed::new();
    for &x in &finite {
        let bits = x.to_bits();
        let sign = bits >> 63 == 1;
        let biased = ((bits >> 52) & 0x7ff) as i32;
        let mantissa = bits & 0x000f_ffff_ffff_ffff;
        let (m, e2) = if biased == 0 {
            (mantissa, -1074i32)
        } else {
            (mantissa | (1 << 52), biased - 1075)
        };
        if m == 0 {
            continue;
        }
        let target = if sign {
            &mut negative
        } else {
            &mut positive
        };
        target.add_shifted(m, (e2 + 1074) as usize);
    }
    let total = positive.sub_round(&negative, all_negative_zero);
    total
}

/// A 33-limb (2112-bit) unsigned fixed-point accumulator with unit 2^-1074.
#[derive(Clone)]
pub struct BigFixed {
    limbs: [u64; 33],
}

impl BigFixed {
    fn new() -> Self {
        BigFixed { limbs: [0; 33] }
    }

    fn is_zero(&self) -> bool {
        self.limbs.iter().all(|&l| l == 0)
    }

    /// Add `value << shift` (shift in bits above the 2^-1074 unit).
    fn add_shifted(&mut self, value: u64, shift: usize) {
        let limb = shift / 64;
        let bit = shift % 64;
        let (lo, hi) = if bit == 0 {
            (value, 0)
        } else {
            (value << bit, value >> (64 - bit))
        };
        let mut carry = 0u128;
        let (a, c1) = self.limbs[limb].overflowing_add(lo);
        self.limbs[limb] = a;
        if c1 {
            carry = 1;
        }
        let (b, c2) = self.limbs[limb + 1].overflowing_add(hi);
        let (b, c3) = b.overflowing_add(carry as u64);
        self.limbs[limb + 1] = b;
        let mut propagate = c2 || c3;
        let mut index = limb + 2;
        while propagate && index < self.limbs.len() {
            let (v, c) = self.limbs[index].overflowing_add(1);
            self.limbs[index] = v;
            propagate = c;
            index += 1;
        }
    }

    fn cmp(&self, other: &BigFixed) -> std::cmp::Ordering {
        for index in (0..self.limbs.len()).rev() {
            match self.limbs[index].cmp(&other.limbs[index]) {
                std::cmp::Ordering::Equal => continue,
                order => return order,
            }
        }
        std::cmp::Ordering::Equal
    }

    /// self -= other (requires self >= other).
    fn sub_assign(&mut self, other: &BigFixed) {
        let mut borrow = 0i128;
        for index in 0..self.limbs.len() {
            let difference = self.limbs[index] as i128 - other.limbs[index] as i128 - borrow;
            if difference < 0 {
                self.limbs[index] = (difference + (1i128 << 64)) as u64;
                borrow = 1;
            } else {
                self.limbs[index] = difference as u64;
                borrow = 0;
            }
        }
    }

    /// Round |self - other| to the nearest f64 (ties to even), preserving -0
    /// when both are zero and every input was -0.
    fn sub_round(&self, other: &BigFixed, all_negative_zero: bool) -> f64 {
        let (sign, magnitude) = match self.cmp(other) {
            std::cmp::Ordering::Less => (true, {
                let mut value = other.clone();
                value.sub_assign(self);
                value
            }),
            std::cmp::Ordering::Greater => (false, {
                let mut value = self.clone();
                value.sub_assign(other);
                value
            }),
            std::cmp::Ordering::Equal => {
                return if all_negative_zero { -0.0 } else { 0.0 };
            }
        };
        if magnitude.is_zero() {
            return if all_negative_zero { -0.0 } else { 0.0 };
        }
        // Absolute bit position of the MSB (bit 0 = unit 2^-1074).
        let top = {
            let mut limb_index = magnitude.limbs.len() - 1;
            while magnitude.limbs[limb_index] == 0 {
                limb_index -= 1;
            }
            limb_index * 64 + (63 - magnitude.limbs[limb_index].leading_zeros() as usize)
        };
        // The bit at absolute position `top - n` (n = 1..54) feeds the
        // mantissa; everything below the guard bit only matters as sticky.
        let bit_at = |from_top: usize| -> u64 {
            if from_top > top {
                return 0;
            }
            let position = top - from_top;
            let limb = position / 64;
            let bit = position % 64;
            (magnitude.limbs[limb] >> bit) & 1
        };
        // The MSB itself is the implicit leading 1; collect the 52 fraction
        // bits below it.
        let mut mantissa: u64 = 1 << 52;
        for i in 1..=52 {
            mantissa |= bit_at(i) << (52 - i);
        }
        let guard = bit_at(53);
        let sticky = (0..53).any(|i| bit_at(i) == 1);
        // Round to nearest, ties to even.
        if guard == 1 && (sticky || mantissa & 1 == 1) {
            mantissa += 1;
        }
        // value = mantissa × 2^(top - 1074 - 52) while mantissa ∈ [2^52, 2^53).
        let mut exponent = top as i32 - 1074 - 52;
        if mantissa == (1 << 53) {
            mantissa >>= 1;
            exponent += 1;
        }
        let value = assemble_f64(sign, mantissa, exponent);
        value
    }
}

/// Build the f64 for `mantissa × 2^exponent` with mantissa in [2^52, 2^53),
/// handling subnormals and overflow.
pub fn assemble_f64(sign: bool, mantissa: u64, exponent: i32) -> f64 {
    // value = mantissa * 2^exponent, mantissa has 53 significant bits.
    let mut m = mantissa;
    let mut e = exponent;
    // Target: m in [2^52, 2^53), e = unbiased exponent of the leading bit.
    while m >= (1 << 53) {
        // round half to even on the dropped bit
        let dropped = m & 1;
        m >>= 1;
        if dropped == 1 && (m & 1 == 1) {
            m += 1;
        }
        e += 1;
    }
    while m != 0 && m < (1 << 52) {
        // only needed when we must shift up for subnormal assembly
        if e > -1022 {
            m <<= 1;
            e -= 1;
        } else {
            break;
        }
    }
    if e + 52 > 1023 {
        return if sign {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if e + 52 < -1022 {
        // Subnormal: value = m × 2^e; the stored integer is m × 2^(e + 1074),
        // so shift m down until its LSB aligns at 2^-1074.
        let shift = (-1022 - (e + 52)) as u32; // number of bits to drop
        if shift > 53 {
            return if sign { -0.0 } else { 0.0 };
        }
        let dropped_mask = (1u64 << shift) - 1;
        let dropped = m & dropped_mask;
        let round_bit = 1u64 << (shift - 1);
        m >>= shift;
        if (dropped > round_bit) || (dropped == round_bit && (m & 1 == 1)) {
            m += 1;
        }
        let bits = (m as u64) | ((sign as u64) << 63);
        return f64::from_bits(bits);
    }
    // Convert from `m × 2^e` (m ∈ [2^52, 2^53)) to the 1.f × 2^(e') form the
    // float format stores: e' = e + 52, fraction = m - 2^52.
    let biased = (e + 52 + 1023) as u64;
    let bits = ((sign as u64) << 63) | (biased << 52) | (m & 0x000f_ffff_ffff_ffff);
    f64::from_bits(bits)
}

/// `2^bits` as a `JsBigInt` (by squaring).
pub fn bigint_pow_two(bits: u64) -> js_runtime::value::JsBigInt {
    use js_runtime::value::JsBigInt;
    let mut result = JsBigInt::from_i64(1);
    let mut base = JsBigInt::from_i64(2);
    let mut remaining = bits;
    while remaining > 0 {
        if remaining & 1 == 1 {
            result = result.mul(&base);
        }
        base = base.mul(&base);
        remaining >>= 1;
    }
    result
}

/// `BigInt.asUintN(bits, bigint)` (§25.2.2.1): `bigint` reduced modulo
/// `2^bits` into the unsigned range.
pub fn bigint_as_uint_n(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let bits = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let bigint = match bigint_coerce(
        interp,
        module,
        args.get(1).cloned(),
    )? {
        NativeResult::Value(value) => match value.data() {
            ValueData::BigInt(b) => b.clone(),
            _ => {
                return Err(InterpError::Throw(type_error_value(
                    "cannot convert to a BigInt",
                )))
            }
        },
        _ => unreachable!("bigint_coerce returned a non-value"),
    };
    let _ = this;
    if bits == 0 {
        return Ok(NativeResult::Value(Value::bigint(
            js_runtime::value::JsBigInt::zero(),
        )));
    }
    // Fast path: |value| < 2^bits already.
    let bigint = js_runtime::value::bigint_ref(&bigint);
    let magnitude_bits = bigint.magnitude_str().len() as f64 * 3.33;
    if magnitude_bits < bits as f64 - 1.0 {
        if !bigint.is_negative() {
            return Ok(NativeResult::Value(Value::bigint(bigint.clone())));
        }
    }
    let modulus = bigint_pow_two(bits as u64);
    let (_, remainder) = bigint.abs().div_rem(&modulus).expect("2^bits is non-zero");
    let result = if !bigint.is_negative() {
        remainder
    } else if remainder.is_zero() {
        js_runtime::value::JsBigInt::zero()
    } else {
        modulus.sub(&remainder)
    };
    Ok(NativeResult::Value(Value::bigint(result)))
}

/// `BigInt.asIntN(bits, bigint)` (§25.2.2.2): `asUintN` re-centred into the
/// signed range `[-2^bits-1, 2^bits-1)`.
pub fn bigint_as_int_n(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let bits = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let bigint = match bigint_coerce(
        interp,
        module,
        args.get(1).cloned(),
    )? {
        NativeResult::Value(value) => match value.data() {
            ValueData::BigInt(b) => b.clone(),
            _ => {
                return Err(InterpError::Throw(type_error_value(
                    "cannot convert to a BigInt",
                )))
            }
        },
        _ => unreachable!("bigint_coerce returned a non-value"),
    };
    let _ = this;
    if bits == 0 {
        return Ok(NativeResult::Value(Value::bigint(
            js_runtime::value::JsBigInt::zero(),
        )));
    }
    let unsigned = match bigint_as_uint_n(
        interp,
        module,
        this,
        vec![
            Value::number(bits as f64),
            Value::bigint(js_runtime::value::bigint_ref(&bigint).clone()),
        ],
    )? {
        NativeResult::Value(v) => match v.data() {
            ValueData::BigInt(b) => b.clone(),
            _ => unreachable!("asUintN returned a non-BigInt"),
        },
        _ => unreachable!("asUintN returned a non-value"),
    };
    if bits == 1 {
        // The signed range is exactly {0n, -1n}.
        let unsigned = js_runtime::value::bigint_ref(&unsigned);
        let result = if unsigned.is_zero() {
            js_runtime::value::JsBigInt::zero()
        } else {
            js_runtime::value::JsBigInt::from_i64(-1)
        };
        return Ok(NativeResult::Value(Value::bigint(result)));
    }
    let half = bigint_pow_two(bits as u64 - 1);
    if unsigned.cmp_signed(&half) == std::cmp::Ordering::Less {
        Ok(NativeResult::Value(Value::bigint(js_runtime::value::bigint_ref(&unsigned).clone())))
    } else {
        let modulus = bigint_pow_two(bits as u64);
        Ok(NativeResult::Value(Value::bigint(unsigned.sub(&modulus))))
    }
}

pub fn math_min_max(args: Vec<Value>, is_min: bool) -> Value {
    let mut best: Option<f64> = None;
    for a in args {
        let n = arg_f64(&[a], 0).unwrap_or(f64::NAN);
        if n.is_nan() {
            return Value::number(f64::NAN);
        }
        best = Some(match best {
            None => n,
            Some(b) => {
                if is_min {
                    n.min(b)
                } else {
                    n.max(b)
                }
            }
        });
    }
    match best {
        Some(n) if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 => {
            Value::integer(n as i32)
        }
        Some(n) => Value::number(n),
        None => Value::number(if is_min {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        }),
    }
}

pub fn math_round(n: f64) -> f64 {
    // JS Math.round: round half toward +Infinity, preserving -0 and exact
    // integers (no `n + 0.5` — that loses precision above 2^52 and maps -0
    // to +0).
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return n;
    }
    let fraction = n.fract();
    if fraction >= 0.5 {
        n.ceil()
    } else if fraction >= -0.5 {
        // The (-0.5, 0.5) band rounds toward zero — -0.5 itself maps to -0
        // (ties go toward +Infinity) and exact integers are unchanged.
        n.trunc()
    } else {
        n.floor()
    }
}

pub fn math_sign(n: f64) -> Value {
    if n.is_nan() {
        return Value::number(f64::NAN);
    }
    if n == 0.0 {
        // sign(±0) is the zero itself (preserves -0).
        Value::number(n)
    } else if n > 0.0 {
        Value::integer(1)
    } else {
        Value::integer(-1)
    }
}

/// Observable ToNumber (§7.1.4): ToPrimitive(number hint) then the primitive
/// conversion. Symbol/BigInt surface their TypeError here, and every user
/// `@@toPrimitive`/`valueOf` call happens on the interpreter, in order.
pub fn to_number_observable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Value, InterpError> {
    let prim = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    crate::interp::to_number_of_primitive(&prim)
}

/// `%parseInt%` / `%Number.parseInt%` (§19.3.6.1): observable
/// ToPrimitive→ToString on the input, observable ToInt32 on the radix, then
/// the shared trimmed-prefix scan.
pub fn parse_int(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value, InterpError> {
    let input = args.first().cloned().unwrap_or_else(Value::undefined);
    // inputString = ToString(string): ToPrimitive with the STRING hint, so
    // toString runs before valueOf on an ordinary object.
    let prim = interp.to_primitive(module, input, crate::interp::ToPrimitiveHint::String)?;
    let s = crate::interp::to_string_of_primitive(&prim)?;
    // R = ToInt32(radix); an absent/undefined radix is the sentinel 0 (= 10).
    let radix = match args.get(1) {
        Some(v) if !v.is_undefined() => {
            crate::interp::to_int32(&to_number_observable(interp, module, v.clone())?)
        }
        _ => 0,
    };
    let t = s.trim_matches(js_runtime::value::is_str_white_space);
    Ok(match parse_int_impl(t, radix) {
        // -0 must survive: `parseInt("-0")` is Number -0, and the Integer
        // representation cannot encode its sign.
        Some(n) if n == 0.0 => Value::number(n),
        Some(n) if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 => {
            Value::integer(n as i32)
        }
        Some(n) => Value::number(n),
        None => Value::number(f64::NAN),
    })
}

/// `R` follows §19.3.6.1 steps 5-8: 0 means "unspecified" (base 10, strip
/// `0x`), 16 keeps the prefix, everything else must be 2..=36 and never strips.
pub fn parse_int_impl(s: &str, radix: i32) -> Option<f64> {
    let mut chars = s.chars().peekable();
    let mut sign = 1.0;
    if matches!(chars.peek(), Some('+')) {
        chars.next();
    } else if matches!(chars.peek(), Some('-')) {
        sign = -1.0;
        chars.next();
    }
    let strip_prefix = radix == 0 || radix == 16;
    let mut base = if radix == 0 { 10 } else { radix } as u32;
    if strip_prefix && chars.peek() == Some(&'0') {
        let mut clone = chars.clone();
        clone.next();
        if matches!(clone.peek(), Some('x') | Some('X')) {
            chars.next();
            chars.next();
            // §19.3.6.1 step 11a: stripping the prefix forces R = 16.
            base = 16;
        }
    }
    if !(2..=36).contains(&base) {
        return None;
    }
    let mut acc: f64 = 0.0;
    let mut any = false;
    while let Some(&c) = chars.peek() {
        let d = c.to_digit(base);
        match d {
            Some(d) => {
                acc = acc * base as f64 + d as f64;
                any = true;
                chars.next();
            }
            None => break,
        }
    }
    if any {
        Some(sign * acc)
    } else {
        None
    }
}

/// `%parseFloat%` / `%Number.parseFloat%` (§19.3.7.1): observable
/// ToPrimitive→ToString, then the longest prefix matching
/// `StrDecimalLiteral` (only leading whitespace is trimmed).
pub fn parse_float(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value, InterpError> {
    let input = args.first().cloned().unwrap_or_else(Value::undefined);
    // ToString(string): ToPrimitive with the STRING hint (toString first).
    let prim = interp.to_primitive(module, input, crate::interp::ToPrimitiveHint::String)?;
    let s = crate::interp::to_string_of_primitive(&prim)?;
    let t = s.trim_start_matches(js_runtime::value::is_str_white_space);
    Ok(match parse_float_prefix(t) {
        Some(n) if n == 0.0 => Value::number(n),
        Some(n) if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 => {
            Value::integer(n as i32)
        }
        Some(n) => Value::number(n),
        None => Value::number(f64::NAN),
    })
}

/// Longest-prefix scan of `StrDecimalLiteral`:
/// `[+-] ( Infinity | DecimalDigits [. DecimalDigits?] | . DecimalDigits ) [e[+-]DecimalDigits]`.
/// An exponent whose digits never materialize is rolled back ("1e" → 1,
/// "1e+" → 1). The candidate keeps its sign character (Rust's `parse`
/// accepts a leading '+'/'-'), so no sign is re-applied afterwards.
pub fn parse_float_prefix(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut sign = 1.0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        if bytes[i] == b'-' {
            sign = -1.0;
        }
        i += 1;
    }
    if s[i..].starts_with("Infinity") {
        return Some(sign * f64::INFINITY);
    }
    let start_digits = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_len = i - start_digits;
    let mut frac_len = 0;
    if i < bytes.len() && bytes[i] == b'.' {
        let frac_start = i + 1;
        let mut j = frac_start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        frac_len = j - frac_start;
        // Consume the '.' only when it contributes: "1." keeps the dot as part
        // of the literal, while ".x" (no digits at all) rolls it back.
        if int_len > 0 || frac_len > 0 {
            i = j;
        }
    }
    if int_len == 0 && frac_len == 0 {
        return None;
    }
    // Exponent part: valid only when at least one digit follows; otherwise the
    // prefix ends before the 'e'.
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_digits = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_digits {
            i = j;
        }
    }
    s[..i].parse::<f64>().ok()
}

/// Parse a JSON text into a [`Value`] using the engine's intrinsic JSON parser
/// (`%JSON.parse%` semantics, minus the realm-global lookup). Host module
/// loading calls this so a synthetic JSON Module Record's default export is
/// produced by the intrinsic, never by a runtime `JSON.parse(...)` property
/// access a dependency could have mutated (`ParseJSONModule`). `array_proto` /
/// `object_proto` link the result to the realm's own prototypes. Mirrors
/// `%JSON.parse%`: a trailing non-whitespace character is an error.
pub fn num_to_fixed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let number = this_wrapper_value(this, js_runtime::object::PrimitiveBrand::Number)?;
    let n = arg_f64(&[number], 0).unwrap_or(f64::NAN);
    let digits = match args.first() {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    if !(0.0..=100.0).contains(&digits) {
        return Err(InterpError::Throw(range_error_value(
            "fractionDigits must be between 0 and 100",
        )));
    }
    let digits = digits as usize;
    if !n.is_finite() || n.abs() >= 1e21 {
        return Ok(NativeResult::Value(Value::string(format_number_simple(n))));
    }
    Ok(NativeResult::Value(Value::string(format_fixed_decimal(
        n, digits,
    ))))
}

pub fn num_to_exponential(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let number = this_wrapper_value(this, js_runtime::object::PrimitiveBrand::Number)?;
    let n = arg_f64(&[number], 0).unwrap_or(f64::NAN);
    // §21.1.3.3 step 3: the fractionDigits conversion happens BEFORE the
    // non-finite shortcut, so a throwing/coercing argument is observable even
    // for NaN/Infinity receivers.
    let digits = match args.first().filter(|value| !value.is_undefined()) {
        Some(value) => Some(to_integer_or_infinity(interp, module, value.clone())?),
        None => None,
    };
    if !n.is_finite() {
        return Ok(NativeResult::Value(Value::string(format_number_simple(n))));
    }
    let Some(digits) = digits else {
        // Undefined fractionDigits: the shortest round-trip mantissa (the
        // exponent form of Number::toString). −0 loses its sign ("0e+0").
        let n = if n == 0.0 { 0.0 } else { n };
        let raw = format!("{n:e}");
        let (mantissa, exponent) = raw
            .split_once('e')
            .expect("Rust exponential formatting always contains an exponent");
        let exponent: i32 = exponent.parse().unwrap_or(0);
        return Ok(NativeResult::Value(Value::string(format!(
            "{mantissa}e{exponent:+}"
        ))));
    };
    if !(0.0..=100.0).contains(&digits) {
        return Err(InterpError::Throw(range_error_value(
            "fractionDigits must be between 0 and 100",
        )));
    }
    let text = format_exponential_decimal(n, digits as usize);
    Ok(NativeResult::Value(Value::string(text)))
}

/// Exact decimal `s × 10^d` with `fraction_digits + 1` significant digits,
/// half-up rounding (§21.1.3.3: "if there are two such possible values, choose
/// the larger" — NOT Rust's ties-to-even, so (25).toExponential(0) = "3e+1").
/// Same BigInt approach as `format_fixed_decimal`, but rounded by significant
/// digits: a log10 estimate of the decimal exponent may be off by one, which
/// the digit-count normalization below repairs (re-rounding on scale-down, so
/// no carry is ever lost).
pub fn format_exponential_decimal(number: f64, fraction_digits: usize) -> String {
    debug_assert!(number.is_finite());
    let negative = number.is_sign_negative() && number != 0.0;
    let body = |text: String| if negative { format!("-{text}") } else { text };
    if number == 0.0 {
        return body(if fraction_digits == 0 {
            "0e+0".to_string()
        } else {
            format!("0.{}e+0", "0".repeat(fraction_digits))
        });
    }
    let big = |v: i64| js_runtime::value::JsBigInt::from_i64(v);
    let pow = |base: i64, exp: u32| {
        big(base)
            .pow(&big(exp as i64))
            .expect("exponent bounded by binary64 range")
    };

    let bits = number.abs().to_bits();
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    let (mantissa, exponent) = if exponent_bits == 0 {
        (fraction, -1074i32)
    } else {
        (fraction | (1_u64 << 52), exponent_bits - 1023 - 52)
    };

    // s ≈ |x| / 10^d with d the estimated decimal exponent minus the wanted
    // fraction digits; num/den is the exact integer ratio of that quotient.
    let mut d = number.abs().log10().floor() as i32 - fraction_digits as i32;
    let t = -d;
    let e2 = exponent + t;
    let mut num = big(mantissa as i64);
    let mut den = big(1);
    if t >= 0 {
        num = num.mul(&pow(5, t as u32));
    } else {
        den = den.mul(&pow(5, (-t) as u32));
    }
    if e2 >= 0 {
        num = num.shl(&big(e2 as i64)).expect("bounded");
    } else {
        den = den.shl(&big((-e2) as i64)).expect("bounded");
    }
    let (quotient, remainder) = num
        .div_rem(&den)
        .expect("denominator is non-zero");
    let round_up =
        remainder.mul(&big(2)).cmp_signed(&den) != std::cmp::Ordering::Less;
    let mut s = if round_up { quotient.add(&big(1)) } else { quotient };
    let wanted = fraction_digits + 1;
    // Repair an off-by-one (or more) exponent estimate by digit count.
    while s.0.len() > wanted {
        s = s
            .add(&big(5))
            .div_rem(&big(10))
            .expect("non-zero divisor")
            .0;
        d += 1;
    }
    while s.0.len() < wanted {
        s = s.mul(&big(10));
        d -= 1;
    }
    let digits = s.0;
    let mantissa_text = if fraction_digits == 0 {
        digits
    } else {
        format!("{}.{}", &digits[..1], &digits[1..])
    };
    body(format!("{mantissa_text}e{:+}", d + fraction_digits as i32))
}

pub fn num_to_precision(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let number = this_wrapper_value(this, js_runtime::object::PrimitiveBrand::Number)?;
    let n = arg_f64(&[number], 0).unwrap_or(f64::NAN);
    let Some(precision) = args.first().filter(|value| !value.is_undefined()) else {
        return Ok(NativeResult::Value(Value::string(format_number_simple(n))));
    };
    let precision = to_integer_or_infinity(interp, module, precision.clone())?;
    if !n.is_finite() {
        return Ok(NativeResult::Value(Value::string(format_number_simple(n))));
    }
    if !(1.0..=100.0).contains(&precision) {
        return Err(InterpError::Throw(range_error_value(
            "precision must be between 1 and 100",
        )));
    }

    let precision = precision as usize;
    let exponent = if n == 0.0 {
        0
    } else {
        n.abs().log10().floor() as i32
    };
    if (-6..precision as i32).contains(&exponent) {
        let fraction_digits = (precision as i32 - exponent - 1) as usize;
        return Ok(NativeResult::Value(Value::string(format_fixed_decimal(
            n,
            fraction_digits,
        ))));
    }

    let negative = n.is_sign_negative() && n != 0.0;
    let raw = format!("{:.*e}", precision - 1, n.abs());
    let (mantissa, exponent_text) = raw
        .split_once('e')
        .expect("Rust exponential formatting always contains an exponent");
    let exponent = exponent_text.parse::<i32>().unwrap_or(exponent);
    let digits: String = mantissa
        .chars()
        .filter(|character| *character != '.')
        .collect();
    let sign = if negative { "-" } else { "" };
    let formatted = if exponent < -6 || exponent >= precision as i32 {
        let mut coefficient = digits[..1].to_string();
        if precision > 1 {
            coefficient.push('.');
            coefficient.push_str(&digits[1..]);
        }
        format!("{sign}{coefficient}e{exponent:+}")
    } else if exponent >= 0 {
        let integer_digits = exponent as usize + 1;
        if integer_digits >= digits.len() {
            format!(
                "{sign}{digits}{}",
                "0".repeat(integer_digits - digits.len())
            )
        } else {
            format!(
                "{sign}{}.{}",
                &digits[..integer_digits],
                &digits[integer_digits..]
            )
        }
    } else {
        format!("{sign}0.{}{}", "0".repeat((-exponent - 1) as usize), digits)
    };
    Ok(NativeResult::Value(Value::string(formatted)))
}

pub fn num_to_string(this: &Value, radix: i64) -> Result<NativeResult, InterpError> {
    // `radix` is already validated to be in 2..=36 by the shared `resolve_radix`
    // entry; an out-of-range value raises a catchable `RangeError` there (never
    // an `Internal` error, which `try/catch` could not observe).
    let n = match this.data() {
        ValueData::Integer(i) => *i as f64,
        ValueData::Number(x) => *x,
        _ => f64::NAN,
    };
    if radix == 10 || n.is_nan() || n.is_infinite() {
        // §6.1.6.1 Number::toString: NaN, +∞ and -∞ are returned verbatim in
        // every radix ("NaN" / "Infinity" / "-Infinity"), never run through
        // the radix digit conversion.
        return Ok(NativeResult::Value(Value::string(format_number_simple(n))));
    }
    let int_part = n.trunc() as i64;
    let frac = n - n.trunc();
    let int_str = if int_part == 0 {
        "0".to_string()
    } else {
        let mut s = String::new();
        let mut v = int_part.abs();
        while v > 0 {
            s.push(char::from_digit((v % radix) as u32, radix as u32).unwrap());
            v /= radix;
        }
        if int_part < 0 {
            s.push('-');
        }
        s.chars().rev().collect()
    };
    let frac_str = if frac > 0.0 {
        let mut s = String::from(".");
        let mut f = frac;
        for _ in 0..15 {
            f *= radix as f64;
            let d = f.trunc() as u32;
            s.push(char::from_digit(d, radix as u32).unwrap_or('0'));
            f -= d as f64;
            if f < 1e-10 {
                break;
            }
        }
        s
    } else {
        String::new()
    };
    Ok(NativeResult::Value(Value::string(format!(
        "{}{}",
        int_str, frac_str
    ))))
}

pub fn num_is_integer(args: &[Value]) -> bool {
    match args.get(0).map(|v| v.data().clone()) {
        Some(ValueData::Integer(_)) => true,
        Some(ValueData::Number(n)) if n.fract() == 0.0 && n.is_finite() => true,
        _ => false,
    }
}

/// `isFinite(number)` (§19.5.3): observable ToNumber, then the finite test.
pub fn global_is_finite(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value, InterpError> {
    let input = args.first().cloned().unwrap_or_else(Value::undefined);
    let n = to_number_observable(interp, module, input)?;
    Ok(Value::boolean(
        crate::interp::num_f64(&n).is_finite(),
    ))
}

/// `isNaN(number)` (§19.5.2): observable ToNumber, then the NaN test.
pub fn global_is_nan(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value, InterpError> {
    let input = args.first().cloned().unwrap_or_else(Value::undefined);
    let n = to_number_observable(interp, module, input)?;
    Ok(Value::boolean(crate::interp::num_f64(&n).is_nan()))
}

/// `Number.isFinite` (§21.1.2.2): NO coercion — a non-Number argument is false.
pub fn num_is_finite(args: &[Value]) -> bool {
    matches!(
        args.first().map(|v| v.data().clone()),
        Some(ValueData::Integer(_)) | Some(ValueData::Number(_))
    ) && crate::interp::num_f64(args.first().unwrap()).is_finite()
}

/// `Number.isNaN` (§21.1.2.3): NO coercion — a non-Number argument is false.
pub fn num_is_nan(args: &[Value]) -> bool {
    matches!(
        args.first().map(|v| v.data().clone()),
        Some(ValueData::Integer(_)) | Some(ValueData::Number(_))
    ) && crate::interp::num_f64(args.first().unwrap()).is_nan()
}

/// `Number.isSafeInteger` (§21.1.2.4): NO coercion; integral Number with
/// |n| ≤ 2**53 - 1.
pub fn num_is_safe_integer(args: &[Value]) -> bool {
    match args.first().map(|v| v.data().clone()) {
        Some(ValueData::Integer(_)) => true,
        Some(ValueData::Number(n)) => {
            n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0
        }
        _ => false,
    }
}

// ---- String extras ----
