//! 内建调度器：`Builtin` 包装 id，`call_fallback` 巨型 match 按 id 分派到各家族实现
//!（阶段 2 从原 builtins.rs 机械搬出，调度机制不变）。

use super::*;
pub struct Builtin {
    pub(super) id: u16,
}

impl NativeFn for Builtin {
    fn call(
        &self,
        interp: &mut Interpreter,
        module: &BytecodeGraph<'_>,
        this: Value,
        _f: &JsFunction,
        args: Vec<Value>,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        use id::*;
        if let Some((kind, write)) = data_view_element_from_native(self.id) {
            return if write {
                data_view_set(interp, module, &this, &args, kind)
            } else {
                data_view_get(interp, module, &this, &args, kind)
            };
        }
        match self.id {
            ASSERT_THROWS => assert_throws(interp, module, &args),
            TYPED_ARRAY_FROM => typed_array_from(interp, module, &this, &args),
            TYPED_ARRAY_OF => typed_array_of(interp, module, &this, &args),
            ARRAY_BUFFER_PROTO_TRANSFER_TO_IMMUTABLE => {
                array_buffer_transfer_to_immutable(interp, module, &this, &args)
            }
            ARRAY_BUFFER_PROTO_SLICE_TO_IMMUTABLE => {
                array_buffer_slice_to_immutable(interp, module, &this, &args)
            }
            _ => self.call_fallback(interp, module, this, _f, args, is_construct, new_target),
        }
    }
}

impl Builtin {
    #[cold]
    fn call_fallback(
        &self,
        interp: &mut Interpreter,
        module: &BytecodeGraph<'_>,
        this: Value,
        _f: &JsFunction,
        args: Vec<Value>,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        use id::*;
        let result = match self.id {
            ARR_PUSH => return arr_push(interp, module, &this, args),
            ARR_POP => return arr_pop(interp, module, &this),
            ARR_SHIFT => return arr_shift(interp, module, &this),
            ARR_UNSHIFT => return arr_unshift(interp, module, &this, args),
            ARR_JOIN => return arr_join(interp, module, &this, &args),
            ARR_SLICE => return array_proto_slice(interp, module, &this, &args),
            ARR_CONCAT => return array_proto_concat(interp, module, &this, args),
            ARR_INDEX_OF => return arr_index_of_spec(interp, module, &this, args, false),
            ARR_LAST_INDEX_OF => return arr_index_of_spec(interp, module, &this, args, true),
            ARR_INCLUDES => return arr_includes(interp, module, &this, &args),
            ARR_REVERSE => return arr_reverse(interp, module, &this),
            // Callback methods — drive the JS callback via call_value.
            ARR_MAP => return arr_map(interp, module, &this, args),
            ARR_FILTER => return arr_filter(interp, module, &this, args),
            ARR_FOR_EACH => return arr_for_each(interp, module, &this, args),
            ARR_REDUCE => return arr_reduce(interp, module, &this, args),
            ARR_REDUCE_RIGHT => return arr_reduce_right(interp, module, &this, args),
            ARR_FIND => return arr_find_cb(interp, module, &this, args),
            ARR_SOME => return arr_some_every(interp, module, &this, args, false),
            ARR_EVERY => return arr_some_every(interp, module, &this, args, true),
            ARR_SORT => return arr_sort(interp, module, &this, args),
            ARR_TO_LOCALE_STRING => return array_to_locale_string(interp, module, &this),
            ARR_FLAT => return arr_flat(interp, module, &this, args),
            ARR_FLAT_MAP => return arr_flat_map(interp, module, &this, args),
            ARR_FILL => return arr_fill(interp, module, &this, args),
            ARR_AT => return arr_at(interp, module, &this, args),
            ARR_COPY_WITHIN => return arr_copy_within(interp, module, &this, args),
            ARR_FIND_INDEX => {
                return arr_find_indexed(interp, module, &this, args, false, false)
            }
            ARR_FIND_LAST => return arr_find_indexed(interp, module, &this, args, true, true),
            ARR_FIND_LAST_INDEX => {
                return arr_find_indexed(interp, module, &this, args, true, false)
            }
            ARR_TO_REVERSED => return arr_to_reversed(interp, module, &this),
            ARR_TO_SORTED => return arr_to_sorted(interp, module, &this, args),
            ARR_TO_SPLICED => return arr_to_spliced(interp, module, &this, args),
            ARR_WITH => return arr_with(interp, module, &this, args),
            // Annex B HTML-tagging String methods (B.2.3): all thirteen share
            // one builder over (tag, optional attribute).
            STR_ANCHOR => {
                return str_html_method(interp, module, &this, args, "a", Some("name"))
            }
            STR_BIG => return str_html_method(interp, module, &this, args, "big", None),
            STR_BLINK => return str_html_method(interp, module, &this, args, "blink", None),
            STR_BOLD => return str_html_method(interp, module, &this, args, "b", None),
            STR_FIXED => return str_html_method(interp, module, &this, args, "tt", None),
            STR_FONTCOLOR => {
                return str_html_method(interp, module, &this, args, "font", Some("color"))
            }
            STR_FONTSIZE => {
                return str_html_method(interp, module, &this, args, "font", Some("size"))
            }
            STR_ITALICS => return str_html_method(interp, module, &this, args, "i", None),
            STR_LINK => {
                return str_html_method(interp, module, &this, args, "a", Some("href"))
            }
            STR_SMALL => return str_html_method(interp, module, &this, args, "small", None),
            STR_STRIKE => return str_html_method(interp, module, &this, args, "strike", None),
            STR_SUB => return str_html_method(interp, module, &this, args, "sub", None),
            STR_SUP => return str_html_method(interp, module, &this, args, "sup", None),
            GLOBAL_ESCAPE => return global_escape(interp, module, args),
            ASYNC_ITERATOR_ASYNC_DISPOSE => {
                return async_iterator_async_dispose(interp, module, &this)
            }
            ASYNC_DISPOSE_UNWRAP => Value::undefined(),
            ASYNC_FROM_SYNC_CLOSE_REJECT => {
                // AsyncFromSyncIteratorContinuation's rejected handler: close
                // the underlying sync iterator (the bound_object carries the
                // AFS WRAPPER — its `async_from_sync` slot restores the sync
                // iterator as the original Value, preserving a generator's
                // ValueData::Generator identity), then rethrow the reason so
                // the same reaction rejects its result promise.
                let sync_iterator = _f
                    .bound_object
                    .clone()
                    .map(Value::object)
                    .and_then(|wrapper| async_from_sync_record(&wrapper).ok())
                    .map(|record| record.iterator);
                if let Some(iterator) = &sync_iterator {
                    crate::builtins::afs_close_sync_iterator(interp, module, iterator);
                }
                let reason = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Err(InterpError::Throw(reason));
            }
            ASYNC_GEN_AWAIT_RETURN_HANDLER => {
                // bound_object carries the request promise; the argument is
                // the awaited return value.
                let Some(promise) = _f.bound_object.clone() else {
                    return Err(InterpError::Internal(
                        "await-return handler without its bound request promise".into(),
                    ));
                };
                let value = args.into_iter().next().unwrap_or_else(Value::undefined);
                crate::builtins::fulfill_promise(
                    interp,
                    promise,
                    crate::interp::iter_result(value, true),
                );
                Value::undefined()
            }
            GLOBAL_UNESCAPE => return global_unescape(interp, module, args),
            STR_SUBSTR => return str_substr(interp, module, &this, args),
            ARRAY_OF => return array_of(interp, module, &this, args),
            BIGINT_AS_INT_N => return bigint_as_int_n(interp, module, &this, args),
            BIGINT_AS_UINT_N => return bigint_as_uint_n(interp, module, &this, args),
            OBJECT_FROM_ENTRIES => return object_from_entries(interp, module, &this, args),
            STRING_RAW => return string_raw(interp, module, &this, args),
            MAP_GET_OR_INSERT => return map_get_or_insert(&this, args, false),
            MAP_GET_OR_INSERT_COMPUTED => {
                return map_get_or_insert_computed(interp, module, &this, args)
            }
            MAP_GROUP_BY => return group_by(interp, module, &this, args, true),
            OBJECT_GROUP_BY => return group_by(interp, module, &this, args, false),
            ERROR_IS_ERROR => return error_is_error(&this, &args),
            SET_UNION => return set_operation(interp, module, &this, args, SetOp::Union),
            SET_INTERSECTION => {
                return set_operation(interp, module, &this, args, SetOp::Intersection)
            }
            SET_DIFFERENCE => return set_operation(interp, module, &this, args, SetOp::Difference),
            SET_SYMMETRIC_DIFFERENCE => {
                return set_operation(interp, module, &this, args, SetOp::SymmetricDifference)
            }
            SET_IS_DISJOINT_FROM => {
                return set_operation(interp, module, &this, args, SetOp::IsDisjointFrom)
            }
            SET_IS_SUBSET_OF => {
                return set_operation(interp, module, &this, args, SetOp::IsSubsetOf)
            }
            SET_IS_SUPERSET_OF => {
                return set_operation(interp, module, &this, args, SetOp::IsSupersetOf)
            }
            U8_TO_BASE64 => return u8_to_base64(interp, module, &this, &args),
            U8_TO_HEX => return u8_to_hex(&this),
            U8_SET_FROM_BASE64 => return u8_set_from_base64(interp, module, &this, &args),
            U8_SET_FROM_HEX => return u8_set_from_hex(interp, module, &this, &args),
            U8_FROM_BASE64 => return u8_from_base64(interp, module, &args),
            U8_FROM_HEX => return u8_from_hex(interp, module, &args),
            PROMISE_ALL_KEYED => {
                let promises = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(
                    interp.perform_promise_all_keyed(module, this, promises, false)?,
                ));
            }
            PROMISE_ALL_SETTLED_KEYED => {
                let promises = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(
                    interp.perform_promise_all_keyed(module, this, promises, true)?,
                ));
            }
            PROMISE_ALL_KEYED_FULFILLED | PROMISE_ALL_KEYED_REJECTED => {
                return promise_all_keyed_element(interp, module, _f, args)
            }
            ARRAY_FROM_ASYNC => return array_from_async(interp, module, &this, &args),
            FROM_ASYNC_ON_FULFILLED => return from_async_resume(interp, module, _f, args, false),
            FROM_ASYNC_ON_REJECTED => return from_async_resume(interp, module, _f, args, true),
            JSON_RAW_JSON => return json_raw_json(interp, module, &args),
            JSON_IS_RAW_JSON => {
                return Ok(NativeResult::Value(Value::boolean(
                    crate::interp::obj_as_object(args.first().unwrap_or(&Value::undefined()))
                        .is_some_and(|object| object.borrow().is_raw_json()),
                )))
            }
            REGEXP_LEGACY_GETTER => return regexp_legacy_getter(interp, &this, _f),
            REGEXP_LEGACY_INPUT_SETTER => {
                return regexp_legacy_input_setter(interp, module, &this, args, _f)
            }
            ARRAY_PROTO_SPLICE => return array_proto_splice(interp, module, &this, &args),
            ARRAY_BUFFER_IS_VIEW => Value::boolean(
                args.first()
                    .and_then(crate::interp::obj_as_object)
                    .is_some_and(|object| {
                        let object = object.borrow();
                        object.typed_array().is_some() || object.data_view().is_some()
                    }),
            ),
            ARRAY_BUFFER_SPECIES => this,
            TEST262_FORMAT_SIMPLE_VALUE => format_simple_value(&args),
            TEST262_IS_NEGATIVE_ZERO => {
                Value::boolean(args.first().is_some_and(|value| match value.data() {
                    ValueData::Number(number) => *number == 0.0 && number.is_sign_negative(),
                    _ => false,
                }))
            }
            STR_CHAR_AT => return str_char_at(interp, module, &this, &args),
            STR_CHAR_CODE_AT => return str_char_code_at(interp, module, &this, &args),
            STR_SLICE => return str_slice(interp, module, &this, &args),
            STR_SUBSTRING => return str_substring(interp, module, &this, &args),
            STR_INDEX_OF => return str_index_of(interp, module, &this, args, false, false),
            STR_LAST_INDEX_OF => return str_index_of(interp, module, &this, args, true, false),
            STR_INCLUDES => {
                let NativeResult::Value(index) =
                    str_index_of(interp, module, &this, args, false, true)?
                else {
                    unreachable!("string search never suspends")
                };
                Value::boolean(!matches!(index.data(), ValueData::Integer(-1)))
            }
            STR_UPPER => return str_change_case(interp, module, &this, true),
            STR_LOWER => return str_change_case(interp, module, &this, false),
            STR_TRIM => return str_trim(interp, module, &this, true, true),
            STR_REPEAT => return str_repeat(interp, module, &this, &args),
            STR_SPLIT => {
                return str_split(interp, module, &this, args, interp.array_prototype(), true)
                    .map(NativeResult::Value);
            }
            STR_CONCAT => return str_concat(interp, module, &this, &args),
            STR_PAD_START => return str_pad(interp, module, &this, &args, true),
            STR_PAD_END => return str_pad(interp, module, &this, &args, false),
            STR_STARTS_WITH => return str_starts_ends(interp, module, &this, args, true),
            STR_ENDS_WITH => return str_starts_ends(interp, module, &this, args, false),
            STR_REPLACE => return str_replace(interp, module, &this, args),
            STR_REPLACE_ALL => return str_replace_all(interp, module, &this, args),
            STR_AT => return str_at(interp, module, &this, &args),
            STR_IS_WELL_FORMED => return str_is_well_formed(interp, module, &this),
            STR_TO_WELL_FORMED => return str_to_well_formed(interp, module, &this),
            STR_NORMALIZE => return str_normalize(interp, module, &this, &args),
            STR_MATCH_ALL => return str_match_all(interp, module, &this, &args),
            // ---- globals ----
            CONSOLE_LOG | CONSOLE_ERROR | CONSOLE_WARN => {
                let parts: Vec<String> = args.iter().map(to_string).collect();
                println!("{}", parts.join(" "));
                Value::undefined()
            }
            MATH_MAX => {
                // Every argument is ToNumber'd (observable), NaN wins the
                // result but does not short-circuit the coercion loop.
                let mut best = f64::NEG_INFINITY;
                let mut saw_nan = false;
                for arg in &args {
                    let x = math_number(interp, module, Some(arg))?;
                    if x.is_nan() {
                        saw_nan = true;
                    } else if !saw_nan
                        && (x > best || (x == 0.0 && best == 0.0 && !x.is_sign_negative()))
                    {
                        best = x;
                    }
                }
                Value::number(if saw_nan { f64::NAN } else { best })
            }
            MATH_MIN => {
                let mut best = f64::INFINITY;
                let mut saw_nan = false;
                for arg in &args {
                    let x = math_number(interp, module, Some(arg))?;
                    if x.is_nan() {
                        saw_nan = true;
                    } else if !saw_nan
                        && (x < best || (x == 0.0 && best == 0.0 && x.is_sign_negative()))
                    {
                        best = x;
                    }
                }
                Value::number(if saw_nan { f64::NAN } else { best })
            }
            MATH_ABS => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.abs())
            }
            MATH_FLOOR => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.floor())
            }
            MATH_CEIL => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.ceil())
            }
            MATH_ROUND => {
                let x = math_number(interp, module, args.first())?;
                Value::number(math_round(x))
            }
            MATH_TRUNC => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let primitive =
                    interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
                let number = crate::interp::to_number_of_primitive(&primitive)?;
                Value::number(match number.data() {
                    ValueData::Integer(value) => f64::from(*value),
                    ValueData::Number(value) => value.trunc(),
                    _ => unreachable!("ToNumber returned a non-number"),
                })
            }
            MATH_SQRT => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.sqrt())
            }
            MATH_CBRT => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.cbrt())
            }
            MATH_CLZ32 => {
                let x = math_number(interp, module, args.first())?;
                // ToUint32: NaN/±∞/out-of-range wrap through modulo 2^32.
                let uint = to_uint32_f64(x);
                Value::integer(uint.leading_zeros() as i32)
            }
            MATH_COSH => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.cosh())
            }
            MATH_SINH => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.sinh())
            }
            MATH_TANH => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.tanh())
            }
            MATH_ACOSH => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.acosh())
            }
            MATH_F16ROUND => {
                let x = math_number(interp, module, args.first())?;
                Value::number(f16round(x))
            }
            MATH_ASINH => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.asinh())
            }
            MATH_ATANH => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.atanh())
            }
            MATH_EXPM1 => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.exp_m1())
            }
            MATH_LOG1P => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.ln_1p())
            }
            MATH_LOG2 => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.log2())
            }
            MATH_FROUND => {
                let x = math_number(interp, module, args.first())?;
                Value::number((x as f32) as f64)
            }
            MATH_IMUL => {
                let a = to_int32_f64(math_number(interp, module, args.first())?);
                let b = to_int32_f64(math_number(interp, module, args.get(1))?);
                Value::number(a.wrapping_mul(b) as f64)
            }
            MATH_HYPOT => {
                let mut values = Vec::with_capacity(args.len());
                for arg in &args {
                    values.push(math_number(interp, module, Some(arg))?);
                }
                Value::number(hypot_f64(&values))
            }
            MATH_SUM_PRECISE => {
                return math_sum_precise(interp, module, &this, &args)
            }
            MATH_SIN => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).sin()),
            MATH_EXP => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).exp()),
            MATH_ACOS => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).acos()),
            MATH_ASIN => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).asin()),
            MATH_ATAN => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).atan()),
            MATH_ATAN2 => Value::number(
                arg_f64(&args, 0)
                    .unwrap_or(f64::NAN)
                    .atan2(arg_f64(&args, 1).unwrap_or(f64::NAN)),
            ),
            MATH_COS => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).cos()),
            MATH_LOG => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).ln()),
            MATH_LOG10 => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let primitive =
                    interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
                let number = crate::interp::to_number_of_primitive(&primitive)?;
                Value::number(match number.data() {
                    ValueData::Integer(value) => f64::from(*value).log10(),
                    ValueData::Number(value) => value.log10(),
                    _ => unreachable!("ToNumber returned a non-number"),
                })
            }
            MATH_RANDOM => {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.subsec_nanos())
                    .unwrap_or(0);
                Value::number(nanos as f64 / (u32::MAX as f64 + 1.0))
            }
            MATH_TAN => {
                let x = math_number(interp, module, args.first())?;
                Value::number(x.tan())
            }
            MATH_POW => {
                let base = math_number(interp, module, args.first())?;
                let exponent =
                    math_number(interp, module, args.get(1))?;
                Value::number(number_pow(base, exponent))
            }
            MATH_SIGN => {
                let x = math_number(interp, module, args.first())?;
                math_sign(x)
            }
            OBJECT_KEYS | OBJECT_VALUES | OBJECT_ENTRIES | OBJECT_ASSIGN => match self.id {
                OBJECT_KEYS => {
                    return enumerable_own_properties(
                        interp,
                        module,
                        &args,
                        EnumerableOwnKind::Keys,
                    )
                }
                OBJECT_VALUES => {
                    return enumerable_own_properties(
                        interp,
                        module,
                        &args,
                        EnumerableOwnKind::Values,
                    )
                }
                OBJECT_ENTRIES => {
                    return enumerable_own_properties(
                        interp,
                        module,
                        &args,
                        EnumerableOwnKind::Entries,
                    )
                }
                OBJECT_ASSIGN => return object_assign(interp, module, &args),
                _ => unreachable!(),
            },
            OBJECT_CREATE => return object_create(interp, module, &args),
            JSON_STRINGIFY => return json_stringify(interp, module, &args),
            PARSE_INT => return Ok(NativeResult::Value(parse_int(interp, module, &args)?)),
            PARSE_FLOAT => return Ok(NativeResult::Value(parse_float(interp, module, &args)?)),
            IS_NAN => return Ok(NativeResult::Value(global_is_nan(interp, module, &args)?)),
            IS_FINITE => return Ok(NativeResult::Value(global_is_finite(interp, module, &args)?)),
            NUMBER_FN => {
                // Number(value) — FULL ToNumber via the shared ToPrimitive trunk,
                // so Number({valueOf(){return 7}}) === 7. A BigInt yields its
                // Number value (Number(1n) === 1, no throw). Number() → +0.
                let value = match args.into_iter().next() {
                    Some(v) => number_coerce(interp, module, v)?,
                    None => Value::integer(0),
                };
                return Ok(NativeResult::Value(value));
            }
            STRING_FN => {
                // String(value) — ToPrimitive(string) + ToString, with the bare
                // `String(Symbol())` descriptive-string special case (no throw).
                // String() with no arg → "".
                let value = match args.into_iter().next() {
                    None => Value::string(String::new()),
                    Some(v) => string_coerce(interp, module, v)?,
                };
                return Ok(NativeResult::Value(value));
            }
            BOOLEAN_FN => Value::boolean(args.get(0).map(|v| is_truthy(v)).unwrap_or(false)),
            BIGINT_FN => return bigint_coerce(interp, module, args.first().cloned()),
            DECODE_URI => return uri_decode(interp, module, &args, false),
            DECODE_URI_COMPONENT => return uri_decode(interp, module, &args, true),
            ENCODE_URI => return uri_encode(interp, module, &args, false),
            ENCODE_URI_COMPONENT => return uri_encode(interp, module, &args, true),
            ARRAY_CTOR => {
                return array_constructor(&args, interp.array_prototype()).map(NativeResult::Value);
            }
            REGEXP_CTOR => {
                return regexp_constructor(
                    interp,
                    module,
                    &args,
                    interp.regexp_prototype(),
                    Some(_f),
                )
                .map(NativeResult::Value);
            }
            REGEXP_ESCAPE => return regexp_escape(&args).map(NativeResult::Value),
            MAP_CTOR
            | SET_CTOR
            | WEAK_MAP_CTOR
            | WEAK_SET_CTOR
            | ARRAY_BUFFER_CTOR
            | SHARED_ARRAY_BUFFER_CTOR
            | DATA_VIEW_CTOR
            | INT8_ARRAY_CTOR
            | UINT8_ARRAY_CTOR
            | UINT8_CLAMPED_ARRAY_CTOR
            | INT16_ARRAY_CTOR
            | UINT16_ARRAY_CTOR
            | INT32_ARRAY_CTOR
            | UINT32_ARRAY_CTOR
            | FLOAT32_ARRAY_CTOR
            | FLOAT64_ARRAY_CTOR
            | BIGINT64_ARRAY_CTOR
            | BIGUINT64_ARRAY_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "constructor requires 'new'",
                )))
            }
            WRAPPER_VALUE_OF | WRAPPER_PROTO_VALUE_OF => {
                // Legacy generic valueOf (no longer installed on any prototype;
                // the per-family *_PROTO_VALUE_OF natives below are). Kept
                // correct for safety: returns the `primitive_slot` of a wrapper
                // receiver (boxing a primitive first), else TypeError.
                let receiver = interp.to_object(&this)?;
                let v = match receiver.data() {
                    ValueData::Object(o) => {
                        o.borrow().primitive_slot().map(|s| s.value.clone())
                    }
                    _ => None,
                };
                match v {
                    Some(value) => value,
                    None => {
                        return Err(InterpError::Throw(type_error_value(
                            "valueOf requires a wrapper receiver",
                        )))
                    }
                }
            }
            NUMBER_PROTO_VALUE_OF => {
                return this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Number)
                    .map(NativeResult::Value);
            }
            BOOLEAN_PROTO_VALUE_OF => {
                return this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Boolean)
                    .map(NativeResult::Value);
            }
            STRING_PROTO_VALUE_OF => {
                return this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::String)
                    .map(NativeResult::Value);
            }
            BIGINT_PROTO_VALUE_OF => {
                return this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::BigInt)
                    .map(NativeResult::Value);
            }
            SYMBOL_PROTO_VALUE_OF => {
                return this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Symbol)
                    .map(NativeResult::Value);
            }
            WRAPPER_PROTO_TO_STRING => {
                // Legacy generic toString (no longer installed): ToString of the
                // receiver's `primitive_slot` (boxing a primitive first).
                let receiver = interp.to_object(&this)?;
                let prim = match receiver.data() {
                    ValueData::Object(o) => o
                        .borrow()
                        .primitive_slot()
                        .as_ref()
                        .map(|s| s.value.clone())
                        .unwrap_or(receiver.clone()),
                    _ => receiver.clone(),
                };
                Value::string(to_string(&prim))
            }
            NUMBER_PROTO_TO_STRING => {
                let n = this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Number)?;
                let radix = resolve_radix(interp, module, &args)?;
                return num_to_string(&n, radix);
            }
            BOOLEAN_PROTO_TO_STRING => {
                let b = this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Boolean)?;
                Value::string(to_string(&b))
            }
            STRING_PROTO_TO_STRING => {
                let s = this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::String)?;
                s
            }
            BIGINT_PROTO_TO_STRING => {
                let b = this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::BigInt)?;
                let radix = resolve_radix(interp, module, &args)?;
                let s = if let ValueData::BigInt(bi) = b.data() {
                    // Base 10 is the stored canonical signed decimal; any other
                    // base is pure-integer radix conversion (never via f64).
                    if radix == 10 {
                        js_runtime::value::bigint_ref(bi).0.clone()
                    } else {
                        js_runtime::value::bigint_ref(bi).to_radix(radix as u32)
                    }
                } else {
                    unreachable!("this_wrapper_value(BigInt) yielded a non-BigInt")
                };
                return Ok(NativeResult::Value(Value::string(s)));
            }
            SYMBOL_PROTO_TO_STRING => {
                let s = this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Symbol)?;
                Value::string(to_string(&s))
            }
            SYMBOL_PROTO_DESCRIPTION => {
                // §19.4.3.4.2: the `description` getter. `ThisSymbolValue` is
                // lenient (accepts a Symbol primitive or a Symbol wrapper);
                // a missing description yields `undefined`.
                let s = this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Symbol)?;
                let ValueData::Symbol(symbol) = s.data() else {
                    unreachable!("ThisSymbolValue yielded a non-Symbol")
                };
                match symbol.description_text() {
                    Some(description) => Value::string(description),
                    None => Value::undefined(),
                }
            }
            OBJECT_PROTO_VALUE_OF => {
                // §20.1.3.7: ToObject(this) — a primitive receiver boxes to a
                // wrapper object, so `typeof Object.prototype.valueOf.call(1)`
                // is "object" (not "number").
                return Ok(NativeResult::Value(interp.to_object(&this)?));
            }
            OBJECT_PROTO_TO_STRING => {
                let tag = object_to_string_tag_value(interp, module, &this)?;
                return Ok(NativeResult::Value(Value::string(format!(
                    "[object {}]",
                    tag
                ))));
            }
            OBJECT_PROTO_TO_LOCALE_STRING => {
                if this.is_nullish() {
                    return Err(InterpError::Throw(type_error_value(
                        "Object.prototype.toLocaleString receiver is null or undefined",
                    )));
                }
                let method =
                    interp.get_property_value(module, &this, &Value::string("toString"), &this)?;
                if !interp.is_callable_value(&method)? {
                    return Err(InterpError::Throw(type_error_value(
                        "receiver toString is not callable",
                    )));
                }
                return interp
                    .call_value(module, method, Vec::new(), this)
                    .map(NativeResult::Value);
            }
            OBJECT_PROTO_IS_PROTOTYPE_OF => {
                return Ok(NativeResult::Value(Value::boolean(
                    object_proto_is_prototype_of(interp, &this, args.first())?,
                )));
            }
            OBJECT_PROTO_PROTO_GET => {
                if this.is_nullish() {
                    return Err(InterpError::Throw(type_error_value(
                        "Object.prototype.__proto__ getter receiver is null or undefined",
                    )));
                }
                let object = interp.to_object(&this)?;
                // [[GetPrototypeOf]] so a Proxy's getPrototypeOf trap (and its
                // throws / invariant checks) is observable.
                let prototype = interp.get_prototype_of_value(module, &object)?;
                return Ok(NativeResult::Value(prototype));
            }
            OBJECT_PROTO_PROTO_SET => {
                // §B.2.2.1.1: RequireObjectCoercible, then non-object proto is
                // a no-op, then a non-object receiver is a no-op, then
                // [[SetPrototypeOf]] — a `false` result (cycle / non-extensible
                // ordinary object / refused trap) throws TypeError.
                if this.is_nullish() {
                    return Err(InterpError::Throw(type_error_value(
                        "Object.prototype.__proto__ setter receiver is null or undefined",
                    )));
                }
                let prototype = args.first().cloned().unwrap_or_else(Value::undefined);
                if !prototype.is_null() && !prototype.is_object() {
                    return Ok(NativeResult::Value(Value::undefined()));
                }
                if crate::interp::obj_as_object(&this).is_none() {
                    return Ok(NativeResult::Value(Value::undefined()));
                }
                let status = interp.set_prototype_of_value(module, &this, prototype)?;
                if !status {
                    return Err(InterpError::Throw(type_error_value(
                        "cannot set prototype: cyclic or non-extensible",
                    )));
                }
                return Ok(NativeResult::Value(Value::undefined()));
            }
            ARRAY_PROTO_TO_STRING => {
                return array_to_string(interp, module, &this).map(NativeResult::Value);
            }
            ERROR_PROTO_TO_STRING => {
                return error_proto_to_string(interp, module, &this).map(NativeResult::Value);
            }
            THROW_TYPE_ERROR => {
                // `%ThrowTypeError%`: every invocation (as a function, a getter,
                // or a setter) throws TypeError (ECMA-262 §10.4.4.6 /
                // OrdinaryCallBindArguments).
                return Err(InterpError::Throw(type_error_value(
                    "'callee' and 'caller' cannot be accessed in strict or unmapped arguments",
                )));
            }
            SYMBOL_FN => {
                // `%Symbol%` has [[Construct]] so it is a valid class heritage,
                // but every actual construction attempt throws (ECMA-262
                // §20.4.1).
                if is_construct {
                    return Err(InterpError::Throw(type_error_value(
                        "Symbol is not intended to be used as a constructor",
                    )));
                }
                let description = match args.first() {
                    None => None,
                    Some(v) if v.is_undefined() => None,
                    Some(v) => {
                        let primitive = interp.to_primitive(
                            module, v.clone(), crate::interp::ToPrimitiveHint::String,
                        )?;
                        Some(crate::interp::to_string_of_primitive(&primitive)?)
                    }
                };
                Value::symbol(js_runtime::value::JsSymbol::new(description))
            }
            SYMBOL_FOR => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let primitive =
                    interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
                let key = crate::interp::to_string_of_primitive(&primitive)?;
                Value::symbol(interp.symbol_for(key))
            }
            SYMBOL_KEY_FOR => {
                let Some(ValueData::Symbol(symbol)) = args.first().map(Value::data) else {
                    return Err(InterpError::Throw(type_error_value(
                        "Symbol.keyFor requires a Symbol",
                    )));
                };
                interp
                    .symbol_key_for(symbol.id)
                    .map(Value::string)
                    .unwrap_or_else(Value::undefined)
            }
            SYMBOL_TO_STRING => Value::string(to_string(&this)),
            SYMBOL_TO_PRIMITIVE => {
                // §19.4.3.4.1 `ThisSymbolValue`: a Symbol primitive OR a Symbol
                // wrapper (object carrying the Symbol `primitive_slot`) returns
                // the symbol; anything else throws. So `Object(s)[@@toPrimitive]()`
                // returns the symbol (does NOT throw) — the throw for
                // `String(Object(Symbol()))` happens later, at ToString(symbol),
                // not here.
                return this_wrapper_value(&this, js_runtime::object::PrimitiveBrand::Symbol)
                    .map(NativeResult::Value);
            }
            FUNCTION_CALL => {
                let receiver = args.first().cloned().unwrap_or_else(Value::undefined);
                return interp
                    .call_value(module, this, args.into_iter().skip(1).collect(), receiver)
                    .map(NativeResult::Value);
            }
            FUNCTION_APPLY => {
                if !this.is_function() {
                    return Err(InterpError::Throw(type_error_value(
                        "Function.prototype.apply receiver is not callable",
                    )));
                }
                let receiver = args.first().cloned().unwrap_or_else(Value::undefined);
                let arguments = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let values = if arguments.is_nullish() {
                    Vec::new()
                } else {
                    interp.create_list_from_array_like(module, arguments)?
                };
                return interp
                    .call_value(module, this, values, receiver)
                    .map(NativeResult::Value);
            }
            FUNCTION_BIND => return bind_function(interp, module, &this, args),
            FUNCTION_HAS_INSTANCE => {
                return function_has_instance(interp, module, &this, &args)
                    .map(NativeResult::Value);
            }
            FUNCTION_CTOR => {
                return dynamic_function(interp, module, args).map(NativeResult::Value)
            }
            GENERATOR_FUNCTION_CTOR => {
                return dynamic_generator_function(interp, module, args).map(NativeResult::Value)
            }
            ASYNC_FUNCTION_CTOR => {
                return dynamic_async_function(interp, module, args).map(NativeResult::Value)
            }
            ASYNC_GENERATOR_FUNCTION_CTOR => {
                return dynamic_async_generator_function(interp, module, args)
                    .map(NativeResult::Value)
            }
            FUNCTION_PROTO_CALL => Value::undefined(),
            FUNCTION_PROTO_TO_STRING => {
                if !interp.is_callable_value(&this)? {
                    return Err(InterpError::Throw(type_error_value(
                        "Function.prototype.toString receiver is not callable",
                    )));
                }
                let name = this
                    .as_function()
                    .map(|function| function.name.clone())
                    .unwrap_or_default();
                Value::string(format!("function {name}() {{ [native code] }}"))
            }
            STR_LOCALE_COMPARE => {
                let left = string_this_value(interp, module, &this, "localeCompare")?;
                let right_value = args.first().cloned().unwrap_or_else(Value::undefined);
                let right = interp.to_primitive(
                    module,
                    right_value,
                    crate::interp::ToPrimitiveHint::String,
                )?;
                let right = match right.data() {
                    ValueData::String(string) => string.clone(),
                    _ => JsString::from(crate::interp::to_string_of_primitive(&right)?),
                };
                Value::integer(match left.code_units().cmp(right.code_units()) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            EVAL => {
                let value = args.into_iter().next().unwrap_or_else(Value::undefined);
                return interp
                    .eval_value(module, value, false, None)
                    .map(NativeResult::Value);
            }
            TEST262_EVAL_SCRIPT => {
                let value = args.into_iter().next().unwrap_or_else(Value::undefined);
                return interp
                    .eval_script_value(module, value)
                    .map(NativeResult::Value);
            }
            TEST262_CREATE_REALM => return interp.create_test262_realm().map(NativeResult::Value),
            TEST262_DETACH_ARRAY_BUFFER => return test262_detach_array_buffer(&this, &args),
            TEST262_GC => {
                // Full pass; FinalizationRegistry cleanup callbacks queued
                // by the weak-processing phase run at the next opcode boundary
                // (see `Interpreter::run_finalization_cleanups`).
                //
                // 非安全点(native 回调链内,native_depth > 1)不直接执行:
                // 外层 native 的 Rust 堆持值不在任何根里,彼时 major 会误
                // 回收 —— 记请求,由最外层 dispatch 边界代为执行。
                interp.request_gc();
                return Ok(NativeResult::Value(Value::undefined()));
            }
            OBJECT_HAS_OWN | OBJECT_PROP_ENUM => {
                return object_prototype_query(
                    interp,
                    module,
                    &this,
                    &args,
                    self.id == OBJECT_PROP_ENUM,
                )
            }
            OBJECT_HAS_OWN_STATIC => {
                let object = args.first().cloned().unwrap_or_else(Value::undefined);
                let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
                return object_has_own(interp, module, object, key);
            }
            OBJECT_LOOKUP_GETTER => {
                return object_lookup_accessor(interp, module, &this, &args, true)
                    .map(NativeResult::Value);
            }
            OBJECT_LOOKUP_SETTER => {
                return object_lookup_accessor(interp, module, &this, &args, false)
                    .map(NativeResult::Value);
            }
            OBJECT_DEFINE_GETTER => {
                let accessor = args.get(1).cloned().unwrap_or_else(Value::undefined);
                return object_define_accessor(interp, module, &this, &args, accessor, true)
                    .map(|_| NativeResult::Value(Value::undefined()));
            }
            OBJECT_DEFINE_SETTER => {
                let accessor = args.get(1).cloned().unwrap_or_else(Value::undefined);
                return object_define_accessor(interp, module, &this, &args, accessor, false)
                    .map(|_| NativeResult::Value(Value::undefined()));
            }
            OBJECT_CTOR => {
                // A constructor call (`new Object()` or `super()` in a derived
                // class) must keep the instance the construct path prepared —
                // its [[Prototype]] is already correct (Object.prototype for
                // `new Object()`, set by the construct fallback; the derived
                // class's prototype when reached via `super()`). Returning a
                // fresh object here would override that instance and break
                // subclassing (`class C extends Object {}`).
                let direct_object_construction = is_construct
                    && new_target
                        .as_ref()
                        .and_then(crate::interp::obj_as_object)
                        .is_some_and(|target| Gc::ptr_eq(target, &_f.object));
                if is_construct && !direct_object_construction {
                    return Ok(NativeResult::Value(this));
                }
                // `Object(value)` per §20.1.1: ToObject for a non-nullish value
                // (boxes primitives, returns objects unchanged), so `Object(1)`
                // is a Number wrapper whose [[Prototype]] is %NumberPrototype%.
                // `Object()`, `Object(null)`, `Object(undefined)` mint an empty
                // ordinary object.
                let value = args.first();
                let nullish = value
                    .is_some_and(|v| matches!(v.data(), ValueData::Null | ValueData::Undefined));
                if let Some(value) = value {
                    if !nullish {
                        return interp.to_object(value).map(NativeResult::Value);
                    }
                }
                let o = js_runtime::object::ObjectData::new_handle();
                o.borrow_mut().proto = interp.object_prototype();
                Value::object(o)
            }
            OBJECT_GET_PROTO => return object_get_prototype(interp, module, &args, false),
            OBJECT_IS => Value::boolean(same_value(
                args.first().unwrap_or(&Value::undefined()),
                args.get(1).unwrap_or(&Value::undefined()),
            )),
            OBJECT_SET_PROTO => return object_set_prototype(interp, module, &args, false),
            OBJECT_IS_EXTENSIBLE => return object_is_extensible(interp, module, &args, false),
            OBJECT_PREVENT_EXTENSIONS => {
                return object_prevent_extensions(interp, module, &args, false)
            }
            OBJECT_GET_OWN_DESC => {
                let mut args = args;
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                let target = interp.to_object(&target)?;
                if args.is_empty() {
                    args.push(target);
                } else {
                    args[0] = target;
                }
                let args = to_property_key_arg(interp, module, args, 1)?;
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
                interp.ensure_deferred_namespace_for_key(module, &target, &key)?;
                return object_get_own_descriptor(interp, module, &args);
            }
            OBJECT_GET_OWN_DESCS => {
                return object_get_own_descriptors(interp, module, &args);
            }
            OBJECT_DEFINE_PROP => {
                return object_define_property_value(interp, module, &args, false);
            }
            OBJECT_DEFINE_PROPS => {
                return object_define_properties(interp, module, &args);
            }
            OBJECT_GET_OWN_NAMES => {
                return object_own_keys(interp, module, &args, OwnKeyKind::Strings, false);
            }
            OBJECT_GET_OWN_SYMBOLS => {
                return object_own_keys(interp, module, &args, OwnKeyKind::Symbols, false);
            }
            OBJECT_FREEZE => return object_freeze(interp, module, &args, true),
            OBJECT_IS_FROZEN => {
                return Ok(NativeResult::Value(Value::boolean(
                    object_is_frozen(interp, module, &args, true),
                )))
            }
            OBJECT_SEAL => return object_freeze(interp, module, &args, false),
            OBJECT_IS_SEALED => {
                return Ok(NativeResult::Value(Value::boolean(
                    object_is_frozen(interp, module, &args, false),
                )))
            }
            REFLECT_DEFINE_PROP => {
                return object_define_property_value(interp, module, &args, true);
            }
            REFLECT_DELETE_PROP => {
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                reflect_require_object(&target)?;
                let args = to_property_key_arg(interp, module, args, 1)?;
                let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
                interp.ensure_deferred_namespace_for_key(module, &target, &key)?;
                return interp
                    .delete_property_value(module, &target, &key)
                    .map(|deleted| NativeResult::Value(Value::boolean(deleted)));
            }
            REFLECT_GET => {
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                reflect_require_object(&target)?;
                let args = to_property_key_arg(interp, module, args, 1)?;
                let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let receiver = args.get(2).cloned().unwrap_or_else(|| target.clone());
                return interp
                    .get_property_value(module, &target, &key, &receiver)
                    .map(NativeResult::Value);
            }
            REFLECT_GET_OWN_DESC => {
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                reflect_require_object(&target)?;
                let args = to_property_key_arg(interp, module, args, 1)?;
                let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
                interp.ensure_deferred_namespace_for_key(module, &target, &key)?;
                return object_get_own_descriptor(interp, module, &args);
            }
            REFLECT_CONSTRUCT => {
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                let arguments = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let new_target = args.get(2).cloned().unwrap_or_else(|| target.clone());
                // IsConstructor checks precede the observable
                // CreateListFromArrayLike operation (§28.1.2 steps 1-4).
                if !target
                    .as_function()
                    .is_some_and(|function| function.is_constructor)
                    || !new_target
                        .as_function()
                        .is_some_and(|function| function.is_constructor)
                {
                    return Err(InterpError::Throw(type_error_value(
                        "value is not a constructor",
                    )));
                }
                let values = interp.create_list_from_array_like(module, arguments)?;
                return interp
                    .construct_value(module, target, values, new_target)
                    .map(NativeResult::Value);
            }
            REFLECT_APPLY => {
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                // IsCallable precedes CreateListFromArrayLike (§28.1.1), so a
                // non-callable target must not observe argumentsList getters.
                if !target.is_function() {
                    return Err(InterpError::Throw(type_error_value(
                        "Reflect.apply target is not callable",
                    )));
                }
                let receiver = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let arguments = args.get(2).cloned().unwrap_or_else(Value::undefined);
                let values = interp.create_list_from_array_like(module, arguments)?;
                return interp
                    .call_value(module, target, values, receiver)
                    .map(NativeResult::Value);
            }
            REFLECT_HAS => {
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                reflect_require_object(&target)?;
                let args = to_property_key_arg(interp, module, args, 1)?;
                let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
                return interp
                    .has_property_observable(module, &target, &key)
                    .map(|value| NativeResult::Value(Value::boolean(value)));
            }
            REFLECT_GET_PROTO => return object_get_prototype(interp, module, &args, true),
            REFLECT_IS_EXTENSIBLE => return object_is_extensible(interp, module, &args, true),
            REFLECT_PREVENT_EXTENSIONS => {
                return object_prevent_extensions(interp, module, &args, true)
            }
            REFLECT_SET => {
                let target = args.first().cloned().unwrap_or_else(Value::undefined);
                reflect_require_object(&target)?;
                let args = to_property_key_arg(interp, module, args, 1)?;
                let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let value = args.get(2).cloned().unwrap_or_else(Value::undefined);
                let receiver = args.get(3).cloned().unwrap_or_else(|| target.clone());
                return interp
                    .set_property_value(module, &target, &key, value, &receiver)
                    .map(|written| NativeResult::Value(Value::boolean(written)));
            }
            REFLECT_OWN_KEYS => {
                return object_own_keys(interp, module, &args, OwnKeyKind::All, true);
            }
            REFLECT_SET_PROTO => return object_set_prototype(interp, module, &args, true),
            ARRAY_IS_ARRAY => {
                // §23.1.2.2 IsArray: a Proxy unwraps to its target (a proxy of
                // an array IS an array) and a REVOKED proxy throws TypeError.
                let argument = args
                    .first()
                    .cloned()
                    .unwrap_or_else(Value::undefined);
                match interp.is_array_value(&argument) {
                    Ok(result) => Value::boolean(result),
                    Err(error) => return Err(error),
                }
            }
            ERROR_STACK_GET => {
                return error_stack_get(interp, module, &this).map(NativeResult::Value);
            }
            ERROR_STACK_SET => return error_stack_set(interp, module, &this, &args),
            SUPPRESSED_ERROR_CTOR => {
                return suppressed_error_ctor_observable(interp, module, &this, args)
                    .map(NativeResult::Value);
            }
            ERROR_CTOR
            | TYPE_ERROR_CTOR
            | RANGE_ERROR_CTOR
            | SYNTAX_ERROR_CTOR
            | REF_ERROR_CTOR
            | URI_ERROR_CTOR
            | EVAL_ERROR_CTOR => {
                let name = match self.id {
                    TYPE_ERROR_CTOR => "TypeError",
                    RANGE_ERROR_CTOR => "RangeError",
                    SYNTAX_ERROR_CTOR => "SyntaxError",
                    REF_ERROR_CTOR => "ReferenceError",
                    URI_ERROR_CTOR => "URIError",
                    EVAL_ERROR_CTOR => "EvalError",
                    _ => "Error",
                };
                return error_ctor_observable(interp, module, &this, args, name)
                    .map(NativeResult::Value);
            }
            AGGREGATE_ERROR_CTOR => {
                let prototype = active_error_prototype("AggregateError");
                return aggregate_error_create(interp, module, &args, prototype)
                    .map(NativeResult::Value);
            }
            WEAK_REF_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "WeakRef constructor requires new",
                )))
            }
            WEAK_REF_DEREF => return weak_ref_deref(&this).map(NativeResult::Value),
            FINALIZATION_REGISTRY_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "FinalizationRegistry constructor requires new",
                )))
            }
            FINALIZATION_REGISTRY_REGISTER => {
                return finalization_registry_register(interp, &this, &args)
                    .map(NativeResult::Value)
            }
            FINALIZATION_REGISTRY_UNREGISTER => {
                return finalization_registry_unregister(interp, &this, &args)
                    .map(NativeResult::Value)
            }
            DATE_CTOR => Value::string(format_date_string(current_time_millis())),
            DATE_NOW => Value::number(time_clip(current_time_millis())),
            DATE_PARSE => {
                let input = args.first().cloned().unwrap_or_else(Value::undefined);
                let primitive =
                    interp.to_primitive(module, input, crate::interp::ToPrimitiveHint::String)?;
                let source = crate::interp::to_string_of_primitive(&primitive)?;
                Value::number(parse_date_string(&source).unwrap_or(f64::NAN))
            }
            DATE_UTC => Value::number(date_utc(interp, module, &args)?),
            DATE_PROTO_METHOD => {
                return date_prototype_method(interp, module, &this, &args, &_f.name)
            }
            JSON_PARSE => return json_parse(interp, module, &args),
            NUM_TO_FIXED => return num_to_fixed(interp, module, &this, &args),
            NUMBER_PROTO_TO_EXPONENTIAL => {
                return num_to_exponential(interp, module, &this, &args)
            }
            NUMBER_PROTO_TO_PRECISION => return num_to_precision(interp, module, &this, &args),
            NUM_TO_STRING => {
                let radix = resolve_radix(interp, module, &args)?;
                return num_to_string(&this, radix);
            }
            NUM_IS_INTEGER => Value::boolean(num_is_integer(&args)),
            NUM_IS_FINITE => Value::boolean(num_is_finite(&args)),
            NUM_IS_NAN => Value::boolean(num_is_nan(&args)),
            NUM_IS_SAFE_INTEGER => Value::boolean(num_is_safe_integer(&args)),
            // Number.parseInt/parseFloat ARE the global intrinsics (same
            // %parseInt%/%parseFloat% object); keep one implementation.
            NUM_PARSE_INT => return Ok(NativeResult::Value(parse_int(interp, module, &args)?)),
            NUM_PARSE_FLOAT => return Ok(NativeResult::Value(parse_float(interp, module, &args)?)),
            STR_TRIM_START => {
                return str_trim(interp, module, &this, true, false);
            }
            STR_TRIM_END => {
                return str_trim(interp, module, &this, false, true);
            }
            STR_FROM_CHAR_CODE => return str_from_char_code(interp, module, &args),
            STR_FROM_CODE_POINT => return str_from_code_point(interp, module, &args),
            TEST262_REGEXP_BUILD_STRING => {
                return test262_regexp_build_string(interp, module, &args)
            }
            STR_CODE_POINT_AT => return str_code_point_at(interp, module, &this, &args),
            REGEX_TEST => return regex_test(interp, module, &this, &args),
            REGEX_EXEC => {
                let array_prototype = interp.array_prototype();
                return regex_exec(interp, module, &this, &args, array_prototype);
            }
            REGEX_TO_STRING => return regexp_to_string(interp, module, &this),
            STR_MATCH => {
                let array_prototype = interp.array_prototype();
                return str_match(interp, module, &this, &args, array_prototype);
            }
            STR_SEARCH => return str_search(interp, module, &this, &args),
            REGEXP_SYMBOL_MATCH => return regexp_symbol_match(interp, module, &this, &args),
            REGEXP_SYMBOL_MATCH_ALL => {
                return regexp_symbol_match_all(interp, module, &this, &args)
            }
            REGEXP_STRING_ITERATOR_NEXT => {
                return regexp_string_iterator_next(interp, module, &this)
            }
            REGEXP_PROTO_SOURCE => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::Source,
                )?))
            }
            REGEXP_PROTO_FLAGS => {
                return Ok(NativeResult::Value(regexp_flags_getter(
                    interp, module, &this,
                )?))
            }
            REGEXP_PROTO_GLOBAL => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::Global,
                )?))
            }
            REGEXP_PROTO_HAS_INDICES => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::HasIndices,
                )?))
            }
            REGEXP_PROTO_IGNORE_CASE => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::IgnoreCase,
                )?))
            }
            REGEXP_PROTO_MULTILINE => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::Multiline,
                )?))
            }
            REGEXP_PROTO_DOT_ALL => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::DotAll,
                )?))
            }
            REGEXP_PROTO_UNICODE => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::Unicode,
                )?))
            }
            REGEXP_PROTO_UNICODE_SETS => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::UnicodeSets,
                )?))
            }
            REGEXP_PROTO_STICKY => {
                return Ok(NativeResult::Value(regexp_slot_getter(
                    interp,
                    &this,
                    RegExpSlotField::Sticky,
                )?))
            }
            REGEXP_SYMBOL_SEARCH => return regexp_symbol_search(interp, module, &this, &args),
            REGEXP_SYMBOL_REPLACE => return regexp_symbol_replace(interp, module, &this, &args),
            REGEXP_SYMBOL_SPLIT => return regexp_symbol_split(interp, module, &this, &args),
            // ---- test262 harness ----
            TEST262_ERROR_CTOR => {
                return Ok(NativeResult::Value(error_ctor(
                    &this,
                    &args,
                    "Test262Error",
                )))
            }
            TEST262_ERROR_THROWER => {
                let message = args.into_iter().next().unwrap_or_else(Value::undefined);
                let thrown = error_ctor(&Value::undefined(), &[message], "Test262Error");
                return Err(InterpError::Throw(thrown));
            }
            ASSERT_SAME_VALUE => return assert_same_value(&args, false),
            ASSERT_NOT_SAME_VALUE => return assert_same_value(&args, true),
            ASSERT => return assert_truthy(&args),
            ASSERT_COMPARE_ARRAY => return assert_compare_array(interp, module, &args),
            COMPARE_ARRAY => return compare_array_native(interp, module, &args),
            DONE => return done(interp, &args),
            PROMISE_CTOR => {
                return promise_constructor(interp, module, &this, args, is_construct)
            }
            PROMISE_RESOLVE => {
                return Ok(NativeResult::Value(promise_resolve(
                    interp, module, &this, args,
                )?))
            }
            PROMISE_REJECT => {
                // reject (27.5.4.6): NewPromiseCapability(this) + observable
                // Call(reject, reason) — subclass constructors observe both.
                let reason = args.into_iter().next().unwrap_or_else(Value::undefined);
                if !this.is_object() {
                    return Err(InterpError::Throw(type_error_value(
                        "Promise.reject requires an object this",
                    )));
                }
                let (promise, _resolve, reject) = new_promise_capability(interp, module, &this)?;
                interp.call_value(module, reject, vec![reason], Value::undefined())?;
                return Ok(NativeResult::Value(promise));
            }
            PROMISE_ALL => {
                let iterable = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(
                    interp.perform_promise_all(module, this, iterable)?,
                ));
            }
            PROMISE_ALL_SETTLED => {
                let iterable = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(
                    interp.perform_promise_all_settled(module, this, iterable)?,
                ));
            }
            PROMISE_RACE => {
                let iterable = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(
                    interp.perform_promise_race(module, this, iterable)?,
                ));
            }
            PROMISE_ANY => {
                let iterable = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(
                    interp.perform_promise_any(module, this, iterable)?,
                ));
            }
            PROMISE_TRY => {
                return Ok(NativeResult::Value(
                    interp.perform_promise_try(module, this, args)?,
                ));
            }
            PROXY_CTOR => return proxy_constructor(&args, is_construct),
            PROXY_REVOCABLE => return proxy_revocable(interp, &args),
            PROXY_REVOKE => return proxy_revoke(_f),
            // Test262 `%AbstractModuleSource%` host constructor. Returns a fresh
            // ModuleSource object tagged with this constructor identity so the
            // existing `instanceof` machinery recognises it.
            ABSTRACT_MODULE_SOURCE_CTOR => {
                // `new $262.AbstractModuleSource()` mints a ModuleSource whose
                // [[Prototype]] is %AbstractModuleSourcePrototype% (linked by
                // identity to `$262.AbstractModuleSource.prototype`).
                return Ok(NativeResult::Value(new_module_source(
                    interp.abstract_module_source_prototype(),
                )));
            }
            SPECIES_GETTER => return Ok(NativeResult::Value(this.clone())),
            PROMISE_THEN => return promise_then(interp, module, &this, args),
            PROMISE_CATCH => {
                // catch (27.5.5.1) is Invoke(promise, "then", « undefined,
                // onRejected ») — the `then` lookup itself is observable, and
                // no IsPromise brand check happens here.
                let on_rejected = args.into_iter().next().unwrap_or_else(Value::undefined);
                let then = interp.get_property_value(module, &this, &Value::string("then"), &this)?;
                if !then.is_function() {
                    return Err(InterpError::Throw(type_error_value(
                        "Promise.prototype.catch requires a callable then",
                    )));
                }
                let result = interp.call_value(
                    module,
                    then,
                    vec![Value::undefined(), on_rejected],
                    this.clone(),
                )?;
                return Ok(NativeResult::Value(result));
            }
            PROMISE_WITH_RESOLVERS => {
                return promise_with_resolvers(interp, module, &this).map(NativeResult::Value)
            }
            PROMISE_CAPABILITY_EXECUTOR => return promise_capability_executor(_f, args),
            PROMISE_ALL_RESOLVE_ELEMENT => {
                return promise_all_resolve_element(interp, module, _f, args)
            }
            PROMISE_ALL_SETTLED_RESOLVE_ELEMENT => {
                return promise_all_settled_resolve_element(interp, module, _f, args)
            }
            PROMISE_ALL_SETTLED_REJECT_ELEMENT => {
                return promise_all_settled_reject_element(interp, module, _f, args)
            }
            PROMISE_ANY_REJECT_ELEMENT => {
                return promise_any_reject_element(interp, module, _f, args)
            }
            PROMISE_ANY_RESOLVE_ELEMENT => {
                return promise_any_resolve_element(interp, module, _f, args)
            }
            DISPOSABLE_STACK_CTOR => {
                return disposable_stack_ctor(interp, module, &this, args, is_construct, new_target)
            }
            DISPOSABLE_STACK_USE => {
                return disposable_stack_use(interp, module, &this, args, false)
            }
            DISPOSABLE_STACK_ADOPT => {
                return disposable_stack_adopt(interp, module, &this, args, false)
            }
            DISPOSABLE_STACK_DEFER => {
                return disposable_stack_defer(interp, module, &this, args, false)
            }
            DISPOSABLE_STACK_MOVE => {
                return disposable_stack_move(interp, module, &this, args, false)
            }
            DISPOSABLE_STACK_DISPOSE => {
                return disposable_stack_dispose(interp, module, &this, false)
            }
            DISPOSABLE_STACK_DISPOSED_GET => {
                return disposable_stack_disposed_get(interp, module, &this, false)
            }
            DISPOSABLE_STACK_ADOPT_DISPOSE => {
                return disposable_stack_adopt_dispose(interp, module, _f, args)
            }
            ASYNC_DISPOSABLE_STACK_CTOR => {
                return async_disposable_stack_ctor(
                    interp,
                    module,
                    &this,
                    args,
                    is_construct,
                    new_target,
                )
            }
            ASYNC_DISPOSABLE_STACK_USE => {
                return disposable_stack_use(interp, module, &this, args, true)
            }
            ASYNC_DISPOSABLE_STACK_ADOPT => {
                return disposable_stack_adopt(interp, module, &this, args, true)
            }
            ASYNC_DISPOSABLE_STACK_DEFER => {
                return disposable_stack_defer(interp, module, &this, args, true)
            }
            ASYNC_DISPOSABLE_STACK_MOVE => {
                return disposable_stack_move(interp, module, &this, args, true)
            }
            ASYNC_DISPOSABLE_STACK_DISPOSE_ASYNC => {
                return async_disposable_stack_dispose_async(interp, module, &this, args)
            }
            ASYNC_DISPOSABLE_STACK_DISPOSED_GET => {
                return disposable_stack_disposed_get(interp, module, &this, true)
            }
            SHADOW_REALM_CTOR => {
                return shadow_realm_ctor(interp, module, &this, args, is_construct, new_target)
            }
            SHADOW_REALM_EVALUATE => return shadow_realm_evaluate(interp, module, &this, args),
            SHADOW_REALM_IMPORT_VALUE => {
                return shadow_realm_import_value(interp, module, &this, args)
            }
            WRAPPED_FUNCTION_CALL => return wrapped_function_call(interp, module, _f, args),
            ATOMICS_LOAD => return atomics_load(interp, module, &this, args),
            ATOMICS_STORE => return atomics_store(interp, module, &this, args),
            ATOMICS_EXCHANGE => return atomics_exchange(interp, module, &this, args),
            ATOMICS_COMPARE_EXCHANGE => {
                return atomics_compare_exchange(interp, module, &this, args)
            }
            ATOMICS_ADD => return atomics_add(interp, module, &this, args),
            ATOMICS_SUB => return atomics_sub(interp, module, &this, args),
            ATOMICS_AND => return atomics_and(interp, module, &this, args),
            ATOMICS_OR => return atomics_or(interp, module, &this, args),
            ATOMICS_XOR => return atomics_xor(interp, module, &this, args),
            ATOMICS_NOTIFY => return atomics_notify(interp, module, &this, args),
            ATOMICS_WAIT => return atomics_wait(interp, module, &this, args),
            ATOMICS_WAIT_ASYNC => return atomics_wait_async(interp, module, &this, args),
            ATOMICS_IS_LOCK_FREE => return atomics_is_lock_free(interp, module, &this, args),
            ATOMICS_PAUSE => return atomics_pause(interp, module, &this, args),
            PROMISE_FINALLY => return promise_finally(interp, module, &this, args),
            PROMISE_FINALLY_HANDLER => return promise_finally_handler(interp, module, _f, args),
            PROMISE_FINALLY_VALUE => return promise_finally_value(_f),
            PROMISE_RESOLVING_FULFILL | PROMISE_RESOLVING_REJECT => {
                let promise = _f.bound_object.clone().ok_or_else(|| {
                    InterpError::Internal("Promise resolving function lost its promise".into())
                })?;
                // promiseOrEmpty.[[Value]] is empty → this pair already ran.
                let already_resolved = _f
                    .promise_resolving
                    .as_ref()
                    .is_some_and(|state| std::mem::replace(&mut *state.borrow_mut(), true));
                if already_resolved {
                    return Ok(NativeResult::Value(Value::undefined()));
                }
                let value = args.into_iter().next().unwrap_or_else(Value::undefined);
                if self.id == PROMISE_RESOLVING_REJECT {
                    reject_promise(interp, promise, value);
                } else {
                    resolve_promise(interp, module, promise, value)?;
                }
                return Ok(NativeResult::Value(Value::undefined()));
            }
            ARRAY_PROTO_ITERATOR => {
                return array_proto_iterator(
                    interp,
                    &this,
                    js_runtime::object::CollectionIteratorKind::Value,
                )
            }
            ARRAY_PROTO_KEYS => {
                return array_proto_iterator(
                    interp,
                    &this,
                    js_runtime::object::CollectionIteratorKind::Key,
                )
            }
            ARRAY_PROTO_ENTRIES => {
                return array_proto_iterator(
                    interp,
                    &this,
                    js_runtime::object::CollectionIteratorKind::KeyValue,
                )
            }
            ARRAY_FROM => return array_from(interp, module, &this, &args),
            STRING_PROTO_ITERATOR => return string_proto_iterator(interp, module, &this),
            INDEX_ITERATOR_NEXT => return index_iterator_next(interp, module, &this),
            ITERATOR_IDENTITY => return Ok(NativeResult::Value(this)),
            ITERATOR_CTOR => {
                return Err(InterpError::Throw(type_error_value(if is_construct {
                    "Iterator cannot be constructed directly"
                } else {
                    "Iterator cannot be called without a derived newTarget"
                })))
            }
            ITERATOR_PROTO_CONSTRUCTOR_GET => {
                return Ok(NativeResult::Value(
                    interp
                        .iterator_constructor()
                        .unwrap_or_else(Value::undefined),
                ))
            }
            ITERATOR_PROTO_TAG_GET => return Ok(NativeResult::Value(Value::string("Iterator"))),
            ITERATOR_PROTO_CONSTRUCTOR_SET | ITERATOR_PROTO_TAG_SET => {
                return iterator_prototype_setter(interp, &this, &args, self.id)
            }
            ITERATOR_PROTO_DISPOSE => return iterator_prototype_dispose(interp, module, &this),
            ITERATOR_PROTO_MAP => return iterator_prototype_map(interp, module, &this, &args),
            ITERATOR_PROTO_FILTER => {
                return iterator_prototype_filter(interp, module, &this, &args)
            }
            ITERATOR_PROTO_TAKE => {
                return iterator_prototype_limit(interp, module, &this, &args, true)
            }
            ITERATOR_PROTO_DROP => {
                return iterator_prototype_limit(interp, module, &this, &args, false)
            }
            ITERATOR_PROTO_EVERY => {
                return iterator_prototype_terminal(
                    interp,
                    module,
                    &this,
                    &args,
                    TerminalKind::Every,
                )
            }
            ITERATOR_PROTO_SOME => {
                return iterator_prototype_terminal(
                    interp,
                    module,
                    &this,
                    &args,
                    TerminalKind::Some,
                )
            }
            ITERATOR_PROTO_FIND => {
                return iterator_prototype_terminal(
                    interp,
                    module,
                    &this,
                    &args,
                    TerminalKind::Find,
                )
            }
            ITERATOR_PROTO_FOR_EACH => {
                return iterator_prototype_terminal(
                    interp,
                    module,
                    &this,
                    &args,
                    TerminalKind::ForEach,
                )
            }
            ITERATOR_PROTO_TO_ARRAY => return iterator_prototype_to_array(interp, module, &this),
            ITERATOR_PROTO_REDUCE => {
                return iterator_prototype_reduce(interp, module, &this, &args)
            }
            ITERATOR_PROTO_FLAT_MAP => {
                return iterator_prototype_flat_map(interp, module, &this, &args)
            }
            ITERATOR_FROM => return iterator_from(interp, module, &args),
            ITERATOR_WRAPPER_NEXT => return iterator_wrapper_next(interp, module, &this),
            ITERATOR_WRAPPER_RETURN => return iterator_wrapper_return(interp, module, &this),
            ITERATOR_CONCAT => return iterator_concat(interp, module, &args),
            ITERATOR_ZIP => return iterator_zip(interp, module, &args, false),
            ITERATOR_ZIP_KEYED => return iterator_zip(interp, module, &args, true),
            ITERATOR_HELPER_NEXT => return iterator_helper_next(interp, module, &this),
            ITERATOR_HELPER_RETURN => return iterator_helper_return(interp, module, &this),
            MAP_PROTO_SET => return map_set(&this, args),
            MAP_PROTO_GET => return map_get(&this, args),
            MAP_PROTO_HAS => return map_has(&this, args),
            MAP_PROTO_DELETE => return map_delete(&this, args),
            MAP_PROTO_CLEAR => return map_clear(&this),
            MAP_PROTO_KEYS => {
                return collection_iterator(interp, &this, true, CollectionIteratorKind::Key)
            }
            MAP_PROTO_VALUES => {
                return collection_iterator(interp, &this, true, CollectionIteratorKind::Value)
            }
            MAP_PROTO_ENTRIES => {
                return collection_iterator(interp, &this, true, CollectionIteratorKind::KeyValue)
            }
            MAP_PROTO_SIZE => return collection_size(&this, true),
            MAP_PROTO_FOR_EACH => return collection_for_each(interp, module, &this, args, true),
            SET_PROTO_ADD => return set_add(&this, args),
            SET_PROTO_HAS => return set_has(&this, args),
            SET_PROTO_DELETE => return set_delete(&this, args),
            SET_PROTO_CLEAR => return set_clear(&this),
            SET_PROTO_KEYS | SET_PROTO_VALUES => {
                return collection_iterator(interp, &this, false, CollectionIteratorKind::Value)
            }
            SET_PROTO_ENTRIES => {
                return collection_iterator(interp, &this, false, CollectionIteratorKind::KeyValue)
            }
            SET_PROTO_SIZE => return collection_size(&this, false),
            SET_PROTO_FOR_EACH => return collection_for_each(interp, module, &this, args, false),
            WEAK_MAP_PROTO_SET => return weak_map_set(interp, &this, args),
            WEAK_MAP_PROTO_GET => return weak_map_get(interp, &this, args),
            WEAK_MAP_PROTO_HAS => return weak_map_has(interp, &this, args),
            WEAK_MAP_PROTO_DELETE => return weak_map_delete(interp, &this, args),
            WEAK_MAP_PROTO_GET_OR_INSERT => return weak_map_get_or_insert(interp, &this, args),
            WEAK_MAP_PROTO_GET_OR_INSERT_COMPUTED => {
                return weak_map_get_or_insert_computed(interp, module, &this, args)
            }
            WEAK_SET_PROTO_ADD => return weak_set_add(interp, &this, args),
            WEAK_SET_PROTO_HAS => return weak_set_has(interp, &this, args),
            WEAK_SET_PROTO_DELETE => return weak_set_delete(interp, &this, args),
            TYPED_ARRAY_PROTO_BUFFER => return typed_array_slot_getter(&this, "buffer"),
            TYPED_ARRAY_PROTO_LENGTH => return typed_array_slot_getter(&this, "length"),
            TYPED_ARRAY_PROTO_BYTE_LENGTH => return typed_array_slot_getter(&this, "byteLength"),
            TYPED_ARRAY_PROTO_BYTE_OFFSET => return typed_array_slot_getter(&this, "byteOffset"),
            TYPED_ARRAY_PROTO_SUBARRAY => {
                return typed_array_subarray(interp, module, &this, &args)
            }
            TYPED_ARRAY_PROTO_SLICE => return typed_array_slice(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_SET => return typed_array_set(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_AT => return typed_array_at(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_INCLUDES => {
                return typed_array_search(interp, module, &this, &args, TypedArraySearch::Includes)
            }
            TYPED_ARRAY_PROTO_INDEX_OF => {
                return typed_array_search(interp, module, &this, &args, TypedArraySearch::IndexOf)
            }
            TYPED_ARRAY_PROTO_LAST_INDEX_OF => {
                return typed_array_search(
                    interp,
                    module,
                    &this,
                    &args,
                    TypedArraySearch::LastIndexOf,
                )
            }
            TYPED_ARRAY_PROTO_EVERY => {
                return typed_array_callback(
                    interp,
                    module,
                    &this,
                    &args,
                    TypedArrayCallback::Every,
                )
            }
            TYPED_ARRAY_PROTO_SOME => {
                return typed_array_callback(interp, module, &this, &args, TypedArrayCallback::Some)
            }
            TYPED_ARRAY_PROTO_FIND => {
                return typed_array_callback(interp, module, &this, &args, TypedArrayCallback::Find)
            }
            TYPED_ARRAY_PROTO_FIND_INDEX => {
                return typed_array_callback(
                    interp,
                    module,
                    &this,
                    &args,
                    TypedArrayCallback::FindIndex,
                )
            }
            TYPED_ARRAY_PROTO_FIND_LAST => {
                return typed_array_callback(
                    interp,
                    module,
                    &this,
                    &args,
                    TypedArrayCallback::FindLast,
                )
            }
            TYPED_ARRAY_PROTO_FIND_LAST_INDEX => {
                return typed_array_callback(
                    interp,
                    module,
                    &this,
                    &args,
                    TypedArrayCallback::FindLastIndex,
                )
            }
            TYPED_ARRAY_PROTO_FOR_EACH => {
                return typed_array_callback(
                    interp,
                    module,
                    &this,
                    &args,
                    TypedArrayCallback::ForEach,
                )
            }
            TYPED_ARRAY_PROTO_REDUCE => {
                return typed_array_reduce(interp, module, &this, &args, false)
            }
            TYPED_ARRAY_PROTO_REDUCE_RIGHT => {
                return typed_array_reduce(interp, module, &this, &args, true)
            }
            TYPED_ARRAY_PROTO_FILL => return typed_array_fill(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_MAP => return typed_array_map(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_FILTER => return typed_array_filter(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_COPY_WITHIN => {
                return typed_array_copy_within(interp, module, &this, &args)
            }
            TYPED_ARRAY_PROTO_REVERSE => return typed_array_reverse(&this),
            TYPED_ARRAY_PROTO_TO_REVERSED => return typed_array_to_reversed(interp, module, &this),
            TYPED_ARRAY_PROTO_VALUES => {
                return typed_array_iterator(interp, &this, CollectionIteratorKind::Value)
            }
            TYPED_ARRAY_PROTO_KEYS => {
                return typed_array_iterator(interp, &this, CollectionIteratorKind::Key)
            }
            TYPED_ARRAY_PROTO_ENTRIES => {
                return typed_array_iterator(interp, &this, CollectionIteratorKind::KeyValue)
            }
            TYPED_ARRAY_PROTO_JOIN => return typed_array_join(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_SORT => return typed_array_sort(interp, module, &this, &args, false),
            TYPED_ARRAY_PROTO_TO_SORTED => {
                return typed_array_sort(interp, module, &this, &args, true)
            }
            TYPED_ARRAY_PROTO_WITH => return typed_array_with(interp, module, &this, &args),
            TYPED_ARRAY_PROTO_TO_LOCALE_STRING => {
                return typed_array_to_locale_string(interp, module, &this)
            }
            TYPED_ARRAY_PROTO_TO_STRING_TAG => return typed_array_to_string_tag(&this),
            TEMPORAL_PLAIN_DATE_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainDate constructor requires new",
                )))
            }
            TEMPORAL_PLAIN_DATE_FROM => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
                return to_temporal_plain_date(interp, module, value, options)
                    .and_then(|date| temporal_plain_date_object(interp, date))
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_COMPARE => {
                let one = to_temporal_plain_date(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let two = to_temporal_plain_date(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let result = match one.compare_iso(&two) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                Value::integer(result)
            }
            TEMPORAL_PLAIN_DATE_YEAR
            | TEMPORAL_PLAIN_DATE_MONTH
            | TEMPORAL_PLAIN_DATE_MONTH_CODE
            | TEMPORAL_PLAIN_DATE_DAY
            | TEMPORAL_PLAIN_DATE_DAY_OF_WEEK
            | TEMPORAL_PLAIN_DATE_DAY_OF_YEAR
            | TEMPORAL_PLAIN_DATE_WEEK_OF_YEAR
            | TEMPORAL_PLAIN_DATE_YEAR_OF_WEEK
            | TEMPORAL_PLAIN_DATE_DAYS_IN_WEEK
            | TEMPORAL_PLAIN_DATE_DAYS_IN_MONTH
            | TEMPORAL_PLAIN_DATE_DAYS_IN_YEAR
            | TEMPORAL_PLAIN_DATE_MONTHS_IN_YEAR
            | TEMPORAL_PLAIN_DATE_IN_LEAP_YEAR
            | TEMPORAL_PLAIN_DATE_CALENDAR_ID
            | TEMPORAL_PLAIN_DATE_ERA
            | TEMPORAL_PLAIN_DATE_ERA_YEAR => {
                return temporal_plain_date_getter(&this, self.id).map(NativeResult::Value)
            }
            TEMPORAL_PLAIN_DATE_EQUALS => {
                let this_date = temporal_plain_date_value(&this)?;
                let other = to_temporal_plain_date(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::boolean(this_date == other)
            }
            TEMPORAL_PLAIN_DATE_ADD | TEMPORAL_PLAIN_DATE_SUBTRACT => {
                let date = temporal_plain_date_value(&this)?;
                let duration = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_DATE_ADD {
                    date.add(&duration, Some(overflow))
                } else {
                    date.subtract(&duration, Some(overflow))
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TO_STRING => {
                let date = temporal_plain_date_value(&this)?;
                let display = temporal_display_calendar_option(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                Value::string(date.to_ixdtf_string(display))
            }
            TEMPORAL_PLAIN_DATE_TO_JSON => {
                let date = temporal_plain_date_value(&this)?;
                Value::string(date.to_ixdtf_string(temporal_rs::options::DisplayCalendar::Auto))
            }
            TEMPORAL_PLAIN_DATE_VALUE_OF => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainDate cannot be converted to a primitive value",
                )))
            }
            TEMPORAL_PLAIN_DATE_TO_ZONED_DATE_TIME => {
                let date = temporal_plain_date_value(&this)?;
                let item = args.first().cloned().unwrap_or_else(Value::undefined);
                let (time_zone_like, plain_time_like) = if item.is_object() {
                    let time_zone = interp.get_property_value(
                        module,
                        &item,
                        &Value::string("timeZone"),
                        &item,
                    )?;
                    let plain_time = interp.get_property_value(
                        module,
                        &item,
                        &Value::string("plainTime"),
                        &item,
                    )?;
                    (time_zone, plain_time)
                } else {
                    (item, Value::undefined())
                };
                let time_zone = to_temporal_time_zone_identifier(interp, module, time_zone_like)?;
                let plain_time = if plain_time_like.is_undefined() {
                    None
                } else {
                    Some(to_temporal_plain_time(
                        interp,
                        module,
                        plain_time_like,
                        Value::undefined(),
                    )?)
                };
                let zoned = date
                    .to_zoned_date_time_with_provider(
                        time_zone,
                        plain_time,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, zoned).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_WITH => {
                let date = temporal_plain_date_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                temporal_reject_calendar_or_time_zone(interp, module, &fields)?;
                let day = temporal_positive_u8_field(
                    temporal_integer_field(interp, module, &fields, "day")?,
                    "day",
                )?;
                let month = temporal_positive_u8_field(
                    temporal_integer_field(interp, module, &fields, "month")?,
                    "month",
                )?;
                let month_code = temporal_month_code_field(interp, module, &fields)?;
                let year = temporal_integer_field(interp, module, &fields, "year")?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let fields = temporal_rs::fields::CalendarFields::new()
                    .with_optional_year(year)
                    .with_optional_month(month)
                    .with_optional_month_code(month_code)
                    .with_optional_day(day);
                let result = date
                    .with(fields, Some(overflow))
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_WITH_CALENDAR => {
                let date = temporal_plain_date_value(&this)?;
                let calendar = to_temporal_calendar_identifier(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                return temporal_plain_date_object(interp, date.with_calendar(calendar))
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_UNTIL | TEMPORAL_PLAIN_DATE_SINCE => {
                let date = temporal_plain_date_value(&this)?;
                let other = to_temporal_plain_date(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let settings = temporal_difference_settings(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_DATE_UNTIL {
                    date.until(&other, settings)
                } else {
                    date.since(&other, settings)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TO_PLAIN_DATE_TIME => {
                let date = temporal_plain_date_value(&this)?;
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let time = if value.is_undefined() {
                    None
                } else {
                    Some(to_temporal_plain_time(
                        interp,
                        module,
                        value,
                        Value::undefined(),
                    )?)
                };
                let result = date
                    .to_plain_date_time(time)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TO_PLAIN_MONTH_DAY => {
                let date = temporal_plain_date_value(&this)?;
                let result = date
                    .to_plain_month_day()
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_month_day_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TO_PLAIN_YEAR_MONTH => {
                let date = temporal_plain_date_value(&this)?;
                let result = date
                    .to_plain_year_month()
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_year_month_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TO_LOCALE_STRING => {
                let date = temporal_plain_date_value(&this)?;
                Value::string(date.to_ixdtf_string(temporal_rs::options::DisplayCalendar::Auto))
            }
            TEMPORAL_PLAIN_MONTH_DAY_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainMonthDay constructor requires new",
                )))
            }
            TEMPORAL_PLAIN_MONTH_DAY_FROM => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let month_day = to_temporal_plain_month_day(interp, module, value, options)?;
                return temporal_plain_month_day_object(interp, month_day).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_MONTH_DAY_MONTH_CODE
            | TEMPORAL_PLAIN_MONTH_DAY_DAY
            | TEMPORAL_PLAIN_MONTH_DAY_CALENDAR_ID => {
                let month_day = temporal_plain_month_day_value(&this)?;
                match self.id {
                    TEMPORAL_PLAIN_MONTH_DAY_MONTH_CODE => {
                        Value::string(month_day.month_code().as_str())
                    }
                    TEMPORAL_PLAIN_MONTH_DAY_DAY => Value::integer(i32::from(month_day.day())),
                    TEMPORAL_PLAIN_MONTH_DAY_CALENDAR_ID => Value::string(month_day.calendar_id()),
                    _ => unreachable!(),
                }
            }
            TEMPORAL_PLAIN_MONTH_DAY_EQUALS => {
                let month_day = temporal_plain_month_day_value(&this)?;
                let other = to_temporal_plain_month_day(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::boolean(month_day == other)
            }
            TEMPORAL_PLAIN_MONTH_DAY_TO_PLAIN_DATE => {
                let month_day = temporal_plain_month_day_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                if !fields.is_object() {
                    return Err(InterpError::Throw(type_error_value(
                        "Temporal.PlainMonthDay.toPlainDate requires an object",
                    )));
                }
                let year = temporal_integer_field(interp, module, &fields, "year")?;
                let result = month_day
                    .to_plain_date(Some(
                        temporal_rs::fields::CalendarFields::new().with_optional_year(year),
                    ))
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_MONTH_DAY_TO_STRING => {
                let month_day = temporal_plain_month_day_value(&this)?;
                let display = temporal_display_calendar_option(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                Value::string(month_day.to_ixdtf_string(display))
            }
            TEMPORAL_PLAIN_MONTH_DAY_TO_JSON | TEMPORAL_PLAIN_MONTH_DAY_TO_LOCALE_STRING => {
                let month_day = temporal_plain_month_day_value(&this)?;
                Value::string(
                    month_day.to_ixdtf_string(temporal_rs::options::DisplayCalendar::Auto),
                )
            }
            TEMPORAL_PLAIN_MONTH_DAY_VALUE_OF => {
                temporal_plain_month_day_value(&this)?;
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainMonthDay cannot be converted to a primitive value",
                )));
            }
            TEMPORAL_PLAIN_MONTH_DAY_WITH => {
                let month_day = temporal_plain_month_day_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                temporal_reject_calendar_or_time_zone(interp, module, &fields)?;
                let day = temporal_positive_u8_field(
                    temporal_integer_field(interp, module, &fields, "day")?,
                    "day",
                )?;
                let month = temporal_positive_u8_field(
                    temporal_integer_field(interp, module, &fields, "month")?,
                    "month",
                )?;
                let month_code = temporal_month_code_field(interp, module, &fields)?;
                let year = temporal_integer_field(interp, module, &fields, "year")?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let calendar_fields = temporal_rs::fields::CalendarFields::new()
                    .with_optional_year(year)
                    .with_optional_month(month)
                    .with_optional_month_code(month_code)
                    .with_optional_day(day);
                let result = month_day
                    .with(calendar_fields, Some(overflow))
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_month_day_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_YEAR_MONTH_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainYearMonth constructor requires new",
                )))
            }
            TEMPORAL_PLAIN_YEAR_MONTH_FROM => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let year_month = to_temporal_plain_year_month(interp, module, value, options)?;
                return temporal_plain_year_month_object(interp, year_month)
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_YEAR_MONTH_COMPARE => {
                let one = to_temporal_plain_year_month(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let two = to_temporal_plain_year_month(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::integer(match one.compare_iso(&two) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            TEMPORAL_PLAIN_YEAR_MONTH_YEAR
            | TEMPORAL_PLAIN_YEAR_MONTH_MONTH
            | TEMPORAL_PLAIN_YEAR_MONTH_MONTH_CODE
            | TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_MONTH
            | TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_YEAR
            | TEMPORAL_PLAIN_YEAR_MONTH_MONTHS_IN_YEAR
            | TEMPORAL_PLAIN_YEAR_MONTH_IN_LEAP_YEAR
            | TEMPORAL_PLAIN_YEAR_MONTH_CALENDAR_ID
            | TEMPORAL_PLAIN_YEAR_MONTH_ERA
            | TEMPORAL_PLAIN_YEAR_MONTH_ERA_YEAR => {
                return temporal_plain_year_month_getter(&this, self.id).map(NativeResult::Value)
            }
            TEMPORAL_PLAIN_YEAR_MONTH_EQUALS => {
                let year_month = temporal_plain_year_month_value(&this)?;
                let other = to_temporal_plain_year_month(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::boolean(year_month == other)
            }
            TEMPORAL_PLAIN_YEAR_MONTH_TO_PLAIN_DATE => {
                let year_month = temporal_plain_year_month_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                if !fields.is_object() {
                    return Err(InterpError::Throw(type_error_value(
                        "Temporal.PlainYearMonth.toPlainDate requires an object",
                    )));
                }
                let day = temporal_small_integer_field::<u8>(interp, module, &fields, "day")?;
                let result = year_month
                    .to_plain_date(Some(
                        temporal_rs::fields::CalendarFields::new().with_optional_day(day),
                    ))
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_YEAR_MONTH_TO_STRING => {
                let year_month = temporal_plain_year_month_value(&this)?;
                let display = temporal_display_calendar_option(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                Value::string(year_month.to_ixdtf_string(display))
            }
            TEMPORAL_PLAIN_YEAR_MONTH_TO_JSON | TEMPORAL_PLAIN_YEAR_MONTH_TO_LOCALE_STRING => {
                let year_month = temporal_plain_year_month_value(&this)?;
                Value::string(
                    year_month.to_ixdtf_string(temporal_rs::options::DisplayCalendar::Auto),
                )
            }
            TEMPORAL_PLAIN_YEAR_MONTH_VALUE_OF => {
                temporal_plain_year_month_value(&this)?;
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainYearMonth cannot be converted to a primitive value",
                )));
            }
            TEMPORAL_PLAIN_YEAR_MONTH_WITH => {
                let year_month = temporal_plain_year_month_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                temporal_reject_calendar_or_time_zone(interp, module, &fields)?;
                let month = temporal_positive_u8_field(
                    temporal_integer_field(interp, module, &fields, "month")?,
                    "month",
                )?;
                let month_code = temporal_month_code_field(interp, module, &fields)?;
                let year = temporal_integer_field(interp, module, &fields, "year")?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let fields = temporal_rs::fields::YearMonthCalendarFields::new()
                    .with_optional_year(year)
                    .with_optional_month(month)
                    .with_optional_month_code(month_code);
                let result = year_month
                    .with(fields, Some(overflow))
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_year_month_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_YEAR_MONTH_ADD | TEMPORAL_PLAIN_YEAR_MONTH_SUBTRACT => {
                let year_month = temporal_plain_year_month_value(&this)?;
                let duration = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_YEAR_MONTH_ADD {
                    year_month.add(&duration, overflow)
                } else {
                    year_month.subtract(&duration, overflow)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_year_month_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_YEAR_MONTH_UNTIL | TEMPORAL_PLAIN_YEAR_MONTH_SINCE => {
                let year_month = temporal_plain_year_month_value(&this)?;
                let other = to_temporal_plain_year_month(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let settings = temporal_difference_settings(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_YEAR_MONTH_UNTIL {
                    year_month.until(&other, settings)
                } else {
                    year_month.since(&other, settings)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_NOW_INSTANT => {
                let instant = temporal_now_instant()?;
                return temporal_instant_object(interp, instant).map(NativeResult::Value);
            }
            TEMPORAL_NOW_ZONED_DATE_TIME_ISO
            | TEMPORAL_NOW_PLAIN_DATE_TIME_ISO
            | TEMPORAL_NOW_PLAIN_DATE_ISO
            | TEMPORAL_NOW_PLAIN_TIME_ISO => {
                let time_zone = temporal_now_time_zone(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let instant = temporal_now_instant()?;
                let zoned = instant
                    .to_zoned_date_time_iso_with_provider(
                        time_zone,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return match self.id {
                    TEMPORAL_NOW_ZONED_DATE_TIME_ISO => {
                        temporal_zoned_date_time_object(interp, zoned).map(NativeResult::Value)
                    }
                    TEMPORAL_NOW_PLAIN_DATE_TIME_ISO => {
                        temporal_plain_date_time_object(interp, zoned.to_plain_date_time())
                            .map(NativeResult::Value)
                    }
                    TEMPORAL_NOW_PLAIN_DATE_ISO => {
                        temporal_plain_date_object(interp, zoned.to_plain_date())
                            .map(NativeResult::Value)
                    }
                    TEMPORAL_NOW_PLAIN_TIME_ISO => {
                        temporal_plain_time_object(interp, zoned.to_plain_time())
                            .map(NativeResult::Value)
                    }
                    _ => unreachable!(),
                };
            }
            TEMPORAL_NOW_TIME_ZONE_ID => {
                let time_zone = temporal_now_time_zone(interp, module, Value::undefined())?;
                let identifier = time_zone
                    .identifier_with_provider(&*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(identifier)
            }
            TEMPORAL_DURATION_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.Duration constructor requires new",
                )))
            }
            TEMPORAL_DURATION_FROM => {
                let duration = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                return temporal_duration_object(interp, duration).map(NativeResult::Value);
            }
            TEMPORAL_DURATION_COMPARE => {
                let one = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let two = to_temporal_duration(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let options = args.get(2).cloned().unwrap_or_else(Value::undefined);
                let relative_to = temporal_duration_relative_to(interp, module, options)?;
                let result = one
                    .compare_with_provider(
                        &two,
                        relative_to,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::integer(match result {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            TEMPORAL_DURATION_YEARS
            | TEMPORAL_DURATION_MONTHS
            | TEMPORAL_DURATION_WEEKS
            | TEMPORAL_DURATION_DAYS
            | TEMPORAL_DURATION_HOURS
            | TEMPORAL_DURATION_MINUTES
            | TEMPORAL_DURATION_SECONDS
            | TEMPORAL_DURATION_MILLISECONDS
            | TEMPORAL_DURATION_MICROSECONDS
            | TEMPORAL_DURATION_NANOSECONDS
            | TEMPORAL_DURATION_SIGN
            | TEMPORAL_DURATION_BLANK => {
                return temporal_duration_getter(&this, self.id).map(NativeResult::Value)
            }
            TEMPORAL_DURATION_NEGATED | TEMPORAL_DURATION_ABS => {
                let duration = temporal_duration_value(&this)?;
                let result = if self.id == TEMPORAL_DURATION_NEGATED {
                    duration.negated()
                } else {
                    duration.abs()
                };
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_DURATION_ADD | TEMPORAL_DURATION_SUBTRACT => {
                let duration = temporal_duration_value(&this)?;
                let other = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_DURATION_ADD {
                    duration.add(&other)
                } else {
                    duration.subtract(&other)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_DURATION_WITH => {
                let duration = temporal_duration_value(&this)?;
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let partial = to_partial_temporal_duration(interp, module, &value)?;
                let result = temporal_rs::Duration::new(
                    partial.years.unwrap_or_else(|| duration.years()),
                    partial.months.unwrap_or_else(|| duration.months()),
                    partial.weeks.unwrap_or_else(|| duration.weeks()),
                    partial.days.unwrap_or_else(|| duration.days()),
                    partial.hours.unwrap_or_else(|| duration.hours()),
                    partial.minutes.unwrap_or_else(|| duration.minutes()),
                    partial.seconds.unwrap_or_else(|| duration.seconds()),
                    partial
                        .milliseconds
                        .unwrap_or_else(|| duration.milliseconds()),
                    partial
                        .microseconds
                        .unwrap_or_else(|| duration.microseconds()),
                    partial
                        .nanoseconds
                        .unwrap_or_else(|| duration.nanoseconds()),
                )
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_DURATION_ROUND => {
                let duration = temporal_duration_value(&this)?;
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let (options, relative_to) =
                    temporal_duration_round_options(interp, module, value)?;
                let result = duration
                    .round_with_provider(
                        options,
                        relative_to,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_DURATION_TOTAL => {
                let duration = temporal_duration_value(&this)?;
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let (unit, relative_to) = temporal_duration_total_options(interp, module, value)?;
                let result = duration
                    .total_with_provider(
                        unit,
                        relative_to,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::number(result.as_inner())
            }
            TEMPORAL_DURATION_TO_STRING => {
                let duration = temporal_duration_value(&this)?;
                let options = temporal_options_object(
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    "Duration.toString",
                )?;
                let rounding = temporal_to_string_rounding_options(interp, module, &options)?;
                let result = duration
                    .as_temporal_string(rounding)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(result)
            }
            TEMPORAL_DURATION_TO_JSON | TEMPORAL_DURATION_TO_LOCALE_STRING => {
                let duration = temporal_duration_value(&this)?;
                Value::string(duration.to_string())
            }
            TEMPORAL_DURATION_VALUE_OF => {
                temporal_duration_value(&this)?;
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.Duration cannot be converted to a primitive value",
                )));
            }
            TEMPORAL_ZONED_DATE_TIME_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.ZonedDateTime constructor requires new",
                )))
            }
            TEMPORAL_ZONED_DATE_TIME_FROM => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let zoned =
                    to_temporal_zoned_date_time_with_options(interp, module, value, options)?;
                return temporal_zoned_date_time_object(interp, zoned).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_COMPARE => {
                let one = to_temporal_zoned_date_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let two = to_temporal_zoned_date_time(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                Value::integer(match one.epoch_nanoseconds().cmp(two.epoch_nanoseconds()) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            TEMPORAL_ZONED_DATE_TIME_EPOCH_MILLISECONDS
            | TEMPORAL_ZONED_DATE_TIME_EPOCH_NANOSECONDS
            | TEMPORAL_ZONED_DATE_TIME_TIME_ZONE_ID
            | TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID
            | TEMPORAL_ZONED_DATE_TIME_YEAR
            | TEMPORAL_ZONED_DATE_TIME_MONTH
            | TEMPORAL_ZONED_DATE_TIME_MONTH_CODE
            | TEMPORAL_ZONED_DATE_TIME_DAY
            | TEMPORAL_ZONED_DATE_TIME_HOUR
            | TEMPORAL_ZONED_DATE_TIME_MINUTE
            | TEMPORAL_ZONED_DATE_TIME_SECOND
            | TEMPORAL_ZONED_DATE_TIME_MILLISECOND
            | TEMPORAL_ZONED_DATE_TIME_MICROSECOND
            | TEMPORAL_ZONED_DATE_TIME_NANOSECOND
            | TEMPORAL_ZONED_DATE_TIME_OFFSET
            | TEMPORAL_ZONED_DATE_TIME_OFFSET_NANOSECONDS
            | TEMPORAL_ZONED_DATE_TIME_DAY_OF_WEEK
            | TEMPORAL_ZONED_DATE_TIME_DAY_OF_YEAR
            | TEMPORAL_ZONED_DATE_TIME_WEEK_OF_YEAR
            | TEMPORAL_ZONED_DATE_TIME_YEAR_OF_WEEK
            | TEMPORAL_ZONED_DATE_TIME_DAYS_IN_WEEK
            | TEMPORAL_ZONED_DATE_TIME_DAYS_IN_MONTH
            | TEMPORAL_ZONED_DATE_TIME_DAYS_IN_YEAR
            | TEMPORAL_ZONED_DATE_TIME_MONTHS_IN_YEAR
            | TEMPORAL_ZONED_DATE_TIME_IN_LEAP_YEAR
            | TEMPORAL_ZONED_DATE_TIME_HOURS_IN_DAY
            | TEMPORAL_ZONED_DATE_TIME_ERA
            | TEMPORAL_ZONED_DATE_TIME_ERA_YEAR => {
                return temporal_zoned_date_time_getter(&this, self.id).map(NativeResult::Value)
            }
            TEMPORAL_ZONED_DATE_TIME_EQUALS => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let other = to_temporal_zoned_date_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let equals = zoned
                    .equals_with_provider(&other, &*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::boolean(equals)
            }
            TEMPORAL_ZONED_DATE_TIME_ADD | TEMPORAL_ZONED_DATE_TIME_SUBTRACT => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let duration = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_ZONED_DATE_TIME_ADD {
                    zoned.add_with_provider(
                        &duration,
                        Some(overflow),
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                } else {
                    zoned.subtract_with_provider(
                        &duration,
                        Some(overflow),
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                return temporal_plain_date_object(interp, zoned.to_plain_date())
                    .map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_WITH_TIME_ZONE => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let time_zone = temporal_time_zone_from_value(&value)?;
                let result = zoned
                    .with_time_zone_with_provider(
                        time_zone,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_TO_STRING => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let options = temporal_options_object(
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    "toString",
                )?;
                let calendar = temporal_option_string(interp, module, &options, "calendarName")?
                    .map(|value| value.parse())
                    .transpose()
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?
                    .unwrap_or_default();
                let precision = temporal_fractional_second_digits(interp, module, &options)?;
                let offset = temporal_option_string(interp, module, &options, "offset")?
                    .map(|value| value.parse())
                    .transpose()
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?
                    .unwrap_or_default();
                let rounding_mode =
                    temporal_option_string(interp, module, &options, "roundingMode")?
                        .map(|value| value.parse())
                        .transpose()
                        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                let smallest_unit =
                    temporal_option_string(interp, module, &options, "smallestUnit")?
                        .map(|value| value.parse())
                        .transpose()
                        .map_err(|_| {
                            InterpError::Throw(range_error_value("invalid Temporal smallestUnit"))
                        })?;
                let time_zone = temporal_option_string(interp, module, &options, "timeZoneName")?
                    .map(|value| value.parse())
                    .transpose()
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?
                    .unwrap_or_default();
                let string = zoned
                    .to_ixdtf_string_with_provider(
                        offset,
                        time_zone,
                        calendar,
                        temporal_rs::options::ToStringRoundingOptions {
                            precision,
                            smallest_unit,
                            rounding_mode,
                        },
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_ZONED_DATE_TIME_TO_JSON | TEMPORAL_ZONED_DATE_TIME_TO_LOCALE_STRING => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let string = zoned
                    .to_string_with_provider(&*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_ZONED_DATE_TIME_VALUE_OF => {
                temporal_zoned_date_time_value(&this)?;
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.ZonedDateTime cannot be converted to a primitive value",
                )));
            }
            TEMPORAL_PLAIN_DATE_TIME_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainDateTime constructor requires new",
                )))
            }
            TEMPORAL_PLAIN_DATE_TIME_FROM => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let date_time = to_temporal_plain_date_time(interp, module, value, options)?;
                return temporal_plain_date_time_object(interp, date_time).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_COMPARE => {
                let one = to_temporal_plain_date_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let two = to_temporal_plain_date_time(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::integer(match one.compare_iso(&two) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            TEMPORAL_PLAIN_DATE_TIME_YEAR
            | TEMPORAL_PLAIN_DATE_TIME_MONTH
            | TEMPORAL_PLAIN_DATE_TIME_MONTH_CODE
            | TEMPORAL_PLAIN_DATE_TIME_DAY
            | TEMPORAL_PLAIN_DATE_TIME_HOUR
            | TEMPORAL_PLAIN_DATE_TIME_MINUTE
            | TEMPORAL_PLAIN_DATE_TIME_SECOND
            | TEMPORAL_PLAIN_DATE_TIME_MILLISECOND
            | TEMPORAL_PLAIN_DATE_TIME_MICROSECOND
            | TEMPORAL_PLAIN_DATE_TIME_NANOSECOND
            | TEMPORAL_PLAIN_DATE_TIME_CALENDAR_ID
            | TEMPORAL_PLAIN_DATE_TIME_DAY_OF_WEEK
            | TEMPORAL_PLAIN_DATE_TIME_DAY_OF_YEAR
            | TEMPORAL_PLAIN_DATE_TIME_WEEK_OF_YEAR
            | TEMPORAL_PLAIN_DATE_TIME_YEAR_OF_WEEK
            | TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_WEEK
            | TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_MONTH
            | TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_YEAR
            | TEMPORAL_PLAIN_DATE_TIME_MONTHS_IN_YEAR
            | TEMPORAL_PLAIN_DATE_TIME_IN_LEAP_YEAR
            | TEMPORAL_PLAIN_DATE_TIME_ERA
            | TEMPORAL_PLAIN_DATE_TIME_ERA_YEAR => {
                return temporal_plain_date_time_getter(&this, self.id).map(NativeResult::Value)
            }
            TEMPORAL_PLAIN_DATE_TIME_EQUALS => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let other = to_temporal_plain_date_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::boolean(date_time == other)
            }
            TEMPORAL_PLAIN_DATE_TIME_ADD | TEMPORAL_PLAIN_DATE_TIME_SUBTRACT => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let duration = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_DATE_TIME_ADD {
                    date_time.add(&duration, Some(overflow))
                } else {
                    date_time.subtract(&duration, Some(overflow))
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_DATE => {
                let date_time = temporal_plain_date_time_value(&this)?;
                return temporal_plain_date_object(interp, date_time.to_plain_date())
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_TO_STRING => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let options = temporal_options_object(
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    "toString",
                )?;
                let calendar = temporal_option_string(interp, module, &options, "calendarName")?
                    .map(|value| value.parse())
                    .transpose()
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?
                    .unwrap_or_default();
                let rounding = temporal_to_string_rounding_options(interp, module, &options)?;
                let string = date_time
                    .to_ixdtf_string(rounding, calendar)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_PLAIN_DATE_TIME_TO_JSON | TEMPORAL_PLAIN_DATE_TIME_TO_LOCALE_STRING => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let string = date_time
                    .to_ixdtf_string(
                        temporal_rs::options::ToStringRoundingOptions::default(),
                        temporal_rs::options::DisplayCalendar::Auto,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_PLAIN_DATE_TIME_VALUE_OF => {
                temporal_plain_date_time_value(&this)?;
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainDateTime cannot be converted to a primitive value",
                )));
            }
            TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE_TIME => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                return temporal_plain_date_time_object(interp, zoned.to_plain_date_time())
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_TIME_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainTime constructor requires new",
                )))
            }
            TEMPORAL_PLAIN_TIME_FROM => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let time = to_temporal_plain_time(interp, module, value, options)?;
                return temporal_plain_time_object(interp, time).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_TIME_COMPARE => {
                let one = to_temporal_plain_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let two = to_temporal_plain_time(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::integer(match one.cmp(&two) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            TEMPORAL_PLAIN_TIME_HOUR
            | TEMPORAL_PLAIN_TIME_MINUTE
            | TEMPORAL_PLAIN_TIME_SECOND
            | TEMPORAL_PLAIN_TIME_MILLISECOND
            | TEMPORAL_PLAIN_TIME_MICROSECOND
            | TEMPORAL_PLAIN_TIME_NANOSECOND => {
                return temporal_plain_time_getter(&this, self.id).map(NativeResult::Value)
            }
            TEMPORAL_PLAIN_TIME_EQUALS => {
                let time = temporal_plain_time_value(&this)?;
                let other = to_temporal_plain_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                Value::boolean(time == other)
            }
            TEMPORAL_PLAIN_TIME_ADD | TEMPORAL_PLAIN_TIME_SUBTRACT => {
                let time = temporal_plain_time_value(&this)?;
                let duration = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_TIME_ADD {
                    time.add(&duration)
                } else {
                    time.subtract(&duration)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_TIME_TO_STRING => {
                let time = temporal_plain_time_value(&this)?;
                let options = temporal_options_object(
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    "toString",
                )?;
                let rounding = temporal_to_string_rounding_options(interp, module, &options)?;
                let string = time
                    .to_ixdtf_string(rounding)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_PLAIN_TIME_TO_JSON | TEMPORAL_PLAIN_TIME_TO_LOCALE_STRING => {
                let time = temporal_plain_time_value(&this)?;
                let string = time
                    .to_ixdtf_string(temporal_rs::options::ToStringRoundingOptions::default())
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_PLAIN_TIME_VALUE_OF => {
                temporal_plain_time_value(&this)?;
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.PlainTime cannot be converted to a primitive value",
                )));
            }
            TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_TIME => {
                let date_time = temporal_plain_date_time_value(&this)?;
                return temporal_plain_time_object(interp, date_time.to_plain_time())
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_WITH_PLAIN_TIME => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let time = match args.first() {
                    None => None,
                    Some(value) if value.is_undefined() => None,
                    Some(value) => Some(to_temporal_plain_time(
                        interp,
                        module,
                        value.clone(),
                        Value::undefined(),
                    )?),
                };
                let result = date_time
                    .with_time(time)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_TIME => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                return temporal_plain_time_object(interp, zoned.to_plain_time())
                    .map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_WITH_PLAIN_TIME => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let time = match args.first() {
                    None => None,
                    Some(value) if value.is_undefined() => None,
                    Some(value) => Some(to_temporal_plain_time(
                        interp,
                        module,
                        value.clone(),
                        Value::undefined(),
                    )?),
                };
                let result = zoned
                    .with_plain_time_and_provider(
                        time,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.Instant constructor requires new",
                )))
            }
            TEMPORAL_INSTANT_FROM => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let instant = to_temporal_instant(interp, module, value)?;
                return temporal_instant_object(interp, instant).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_FROM_EPOCH_MILLISECONDS => {
                let value = args.first().cloned().unwrap_or_else(Value::undefined);
                let primitive =
                    interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
                let number = crate::interp::to_number_of_primitive(&primitive)?;
                let milliseconds = match number.data() {
                    ValueData::Integer(value) => i64::from(*value),
                    ValueData::Number(value)
                        if value.is_finite()
                            && value.fract() == 0.0
                            && *value >= i64::MIN as f64
                            && *value <= i64::MAX as f64 =>
                    {
                        *value as i64
                    }
                    _ => {
                        return Err(InterpError::Throw(range_error_value(
                            "Temporal epochMilliseconds must be an integral Number",
                        )))
                    }
                };
                let instant = temporal_rs::Instant::from_epoch_milliseconds(milliseconds)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_instant_object(interp, instant).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_FROM_EPOCH_NANOSECONDS => {
                let nanoseconds = temporal_to_bigint_i128(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let instant = temporal_rs::Instant::try_new(nanoseconds)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_instant_object(interp, instant).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_COMPARE => {
                let one_value = args.first().cloned().unwrap_or_else(Value::undefined);
                let two_value = args.get(1).cloned().unwrap_or_else(Value::undefined);
                let one = to_temporal_instant(interp, module, one_value)?;
                let two = to_temporal_instant(interp, module, two_value)?;
                Value::integer(match one.epoch_nanoseconds().cmp(two.epoch_nanoseconds()) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            TEMPORAL_INSTANT_EPOCH_MILLISECONDS | TEMPORAL_INSTANT_EPOCH_NANOSECONDS => {
                return temporal_instant_getter(&this, self.id).map(NativeResult::Value)
            }
            TEMPORAL_INSTANT_EQUALS => {
                let instant = temporal_instant_value(&this)?;
                let other_value = args.first().cloned().unwrap_or_else(Value::undefined);
                let other = to_temporal_instant(interp, module, other_value)?;
                Value::boolean(instant == other)
            }
            TEMPORAL_INSTANT_ADD | TEMPORAL_INSTANT_SUBTRACT => {
                let instant = temporal_instant_value(&this)?;
                let duration = to_temporal_duration(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_INSTANT_ADD {
                    instant.add(&duration)
                } else {
                    instant.subtract(&duration)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_instant_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_TO_ZONED_DATE_TIME_ISO => {
                let instant = temporal_instant_value(&this)?;
                let time_zone_value = args.first().cloned().unwrap_or_else(Value::undefined);
                let time_zone = temporal_time_zone_from_value(&time_zone_value)?;
                let zoned = instant
                    .to_zoned_date_time_iso_with_provider(
                        time_zone,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, zoned).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_TO_STRING => {
                let instant = temporal_instant_value(&this)?;
                let options = temporal_options_object(
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    "toString",
                )?;
                let rounding = temporal_to_string_rounding_options(interp, module, &options)?;
                let time_zone_value = interp.get_property_value(
                    module,
                    &options,
                    &Value::string("timeZone"),
                    &options,
                )?;
                let time_zone = if time_zone_value.is_undefined() {
                    None
                } else {
                    Some(temporal_time_zone_from_value(&time_zone_value)?)
                };
                let string = instant
                    .to_ixdtf_string_with_provider(
                        time_zone,
                        rounding,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_INSTANT_TO_JSON | TEMPORAL_INSTANT_TO_LOCALE_STRING => {
                let instant = temporal_instant_value(&this)?;
                let string = instant
                    .to_ixdtf_string_with_provider(
                        None,
                        temporal_rs::options::ToStringRoundingOptions::default(),
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                Value::string(string)
            }
            TEMPORAL_INSTANT_VALUE_OF => {
                temporal_instant_value(&this)?;
                return Err(InterpError::Throw(type_error_value(
                    "Temporal.Instant cannot be converted to a primitive value",
                )));
            }
            TEMPORAL_ZONED_DATE_TIME_TO_INSTANT => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                return temporal_instant_object(interp, zoned.to_instant())
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_TIME_ROUND => {
                let time = temporal_plain_time_value(&this)?;
                let options = temporal_rounding_options(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = time
                    .round(options)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_ROUND => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let options = temporal_rounding_options(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = date_time
                    .round(options)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_ROUND => {
                let instant = temporal_instant_value(&this)?;
                let options = temporal_rounding_options(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = instant
                    .round(options)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_instant_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_ROUND => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let options = temporal_rounding_options(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = zoned
                    .round_with_provider(options, &*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_TIME_UNTIL | TEMPORAL_PLAIN_TIME_SINCE => {
                let time = temporal_plain_time_value(&this)?;
                let other = to_temporal_plain_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let settings = temporal_difference_settings(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_TIME_UNTIL {
                    time.until(&other, settings)
                } else {
                    time.since(&other, settings)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_UNTIL | TEMPORAL_PLAIN_DATE_TIME_SINCE => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let other = to_temporal_plain_date_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                    Value::undefined(),
                )?;
                let settings = temporal_difference_settings(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_PLAIN_DATE_TIME_UNTIL {
                    date_time.until(&other, settings)
                } else {
                    date_time.since(&other, settings)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_INSTANT_UNTIL | TEMPORAL_INSTANT_SINCE => {
                let instant = temporal_instant_value(&this)?;
                let other = to_temporal_instant(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let settings = temporal_difference_settings(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = if self.id == TEMPORAL_INSTANT_UNTIL {
                    instant.until(&other, settings)
                } else {
                    instant.since(&other, settings)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_UNTIL | TEMPORAL_ZONED_DATE_TIME_SINCE => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let other = to_temporal_zoned_date_time(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let settings = temporal_difference_settings(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let provider = &*temporal_rs::provider::COMPILED_TZ_PROVIDER;
                let result = if self.id == TEMPORAL_ZONED_DATE_TIME_UNTIL {
                    zoned.until_with_provider(&other, settings, provider)
                } else {
                    zoned.since_with_provider(&other, settings, provider)
                }
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_duration_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_WITH_CALENDAR => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let calendar = to_temporal_calendar_identifier(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                return temporal_plain_date_time_object(interp, date_time.with_calendar(calendar))
                    .map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_WITH_CALENDAR => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let calendar = to_temporal_calendar_identifier(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                return temporal_zoned_date_time_object(interp, zoned.with_calendar(calendar))
                    .map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_TO_ZONED_DATE_TIME => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let time_zone = to_temporal_time_zone_identifier(
                    interp,
                    module,
                    args.first().cloned().unwrap_or_else(Value::undefined),
                )?;
                let options = temporal_options_object(
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                    "toZonedDateTime",
                )?;
                let disambiguation = temporal_string_option(
                    interp,
                    module,
                    &options,
                    "disambiguation",
                    temporal_rs::options::Disambiguation::Compatible,
                )?;
                let result = date_time
                    .to_zoned_date_time_with_provider(
                        time_zone,
                        disambiguation,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_START_OF_DAY => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let result = zoned
                    .start_of_day_with_provider(&*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_GET_TIME_ZONE_TRANSITION => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let argument = args.first().cloned().unwrap_or_else(Value::undefined);
                if argument.is_undefined() {
                    return Err(InterpError::Throw(type_error_value(
                        "getTimeZoneTransition requires a direction",
                    )));
                }
                let direction_value = if matches!(argument.data(), ValueData::String(_)) {
                    argument
                } else if argument.is_object() {
                    interp.get_property_value(
                        module,
                        &argument,
                        &Value::string("direction"),
                        &argument,
                    )?
                } else {
                    return Err(InterpError::Throw(type_error_value(
                        "Temporal transition options must be a string or object",
                    )));
                };
                let primitive = interp.to_primitive(
                    module,
                    direction_value,
                    crate::interp::ToPrimitiveHint::String,
                )?;
                let direction = crate::interp::to_string_of_primitive(&primitive)?
                    .parse::<temporal_rs::provider::TransitionDirection>()
                    .map_err(|_| {
                        InterpError::Throw(range_error_value(
                            "invalid Temporal transition direction",
                        ))
                    })?;
                let result = zoned
                    .get_time_zone_transition_with_provider(
                        direction,
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return match result {
                    Some(result) => {
                        temporal_zoned_date_time_object(interp, result).map(NativeResult::Value)
                    }
                    None => Ok(NativeResult::Value(Value::null())),
                };
            }
            TEMPORAL_PLAIN_TIME_WITH => {
                let time = temporal_plain_time_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                temporal_reject_calendar_or_time_zone(interp, module, &fields)?;
                let partial = temporal_partial_time_fields(interp, module, &fields)?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let result = time
                    .with(partial, Some(overflow))
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_PLAIN_DATE_TIME_WITH => {
                let date_time = temporal_plain_date_time_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                temporal_reject_calendar_or_time_zone(interp, module, &fields)?;
                let day = temporal_small_integer_field::<u8>(interp, module, &fields, "day")?;
                let hour = temporal_small_integer_field::<u8>(interp, module, &fields, "hour")?;
                let microsecond =
                    temporal_small_integer_field::<u16>(interp, module, &fields, "microsecond")?;
                let millisecond =
                    temporal_small_integer_field::<u16>(interp, module, &fields, "millisecond")?;
                let minute = temporal_small_integer_field::<u8>(interp, module, &fields, "minute")?;
                let month = temporal_small_integer_field::<u8>(interp, module, &fields, "month")?;
                let month_code_value = interp.get_property_value(
                    module,
                    &fields,
                    &Value::string("monthCode"),
                    &fields,
                )?;
                let month_code = if month_code_value.is_undefined() {
                    None
                } else {
                    Some(
                        temporal_string_field(interp, module, month_code_value, "monthCode")?
                            .parse::<temporal_rs::MonthCode>()
                            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
                    )
                };
                let nanosecond =
                    temporal_small_integer_field::<u16>(interp, module, &fields, "nanosecond")?;
                let second = temporal_small_integer_field::<u8>(interp, module, &fields, "second")?;
                let year = temporal_integer_field(interp, module, &fields, "year")?;
                let overflow = temporal_overflow_option(
                    interp,
                    module,
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                )?;
                let date_fields = temporal_rs::fields::CalendarFields::new()
                    .with_optional_year(year)
                    .with_optional_month(month)
                    .with_optional_month_code(month_code)
                    .with_optional_day(day);
                let time_fields = temporal_rs::partial::PartialTime::new()
                    .with_hour(hour)
                    .with_minute(minute)
                    .with_second(second)
                    .with_millisecond(millisecond)
                    .with_microsecond(microsecond)
                    .with_nanosecond(nanosecond);
                let result = date_time
                    .with(
                        temporal_rs::fields::DateTimeFields::new()
                            .with_partial_date(date_fields)
                            .with_partial_time(time_fields),
                        Some(overflow),
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_plain_date_time_object(interp, result).map(NativeResult::Value);
            }
            TEMPORAL_ZONED_DATE_TIME_WITH => {
                let zoned = temporal_zoned_date_time_value(&this)?;
                let fields = args.first().cloned().unwrap_or_else(Value::undefined);
                temporal_reject_calendar_or_time_zone(interp, module, &fields)?;
                let day = temporal_small_integer_field::<u8>(interp, module, &fields, "day")?;
                let hour = temporal_small_integer_field::<u8>(interp, module, &fields, "hour")?;
                let microsecond =
                    temporal_small_integer_field::<u16>(interp, module, &fields, "microsecond")?;
                let millisecond =
                    temporal_small_integer_field::<u16>(interp, module, &fields, "millisecond")?;
                let minute = temporal_small_integer_field::<u8>(interp, module, &fields, "minute")?;
                let month = temporal_small_integer_field::<u8>(interp, module, &fields, "month")?;
                let month_code_value = interp.get_property_value(
                    module,
                    &fields,
                    &Value::string("monthCode"),
                    &fields,
                )?;
                let month_code = if month_code_value.is_undefined() {
                    None
                } else {
                    Some(
                        temporal_string_field(interp, module, month_code_value, "monthCode")?
                            .parse::<temporal_rs::MonthCode>()
                            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
                    )
                };
                let nanosecond =
                    temporal_small_integer_field::<u16>(interp, module, &fields, "nanosecond")?;
                let offset_value = interp.get_property_value(
                    module,
                    &fields,
                    &Value::string("offset"),
                    &fields,
                )?;
                let offset = if offset_value.is_undefined() {
                    None
                } else {
                    let string = temporal_string_field(interp, module, offset_value, "offset")?;
                    Some(
                        temporal_rs::UtcOffset::from_utf8(string.as_bytes())
                            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
                    )
                };
                let second = temporal_small_integer_field::<u8>(interp, module, &fields, "second")?;
                let year = temporal_integer_field(interp, module, &fields, "year")?;
                let options = temporal_options_object(
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                    "with",
                )?;
                let (disambiguation, offset_option, overflow) =
                    temporal_zoned_options(interp, module, options)?;
                let result = zoned
                    .with_with_provider(
                        temporal_rs::fields::ZonedDateTimeFields {
                            calendar_fields: temporal_rs::fields::CalendarFields::new()
                                .with_optional_year(year)
                                .with_optional_month(month)
                                .with_optional_month_code(month_code)
                                .with_optional_day(day),
                            time: temporal_rs::partial::PartialTime::new()
                                .with_hour(hour)
                                .with_minute(minute)
                                .with_second(second)
                                .with_millisecond(millisecond)
                                .with_microsecond(microsecond)
                                .with_nanosecond(nanosecond),
                            offset,
                        },
                        Some(disambiguation),
                        Some(offset_option),
                        Some(overflow),
                        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
                    )
                    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                return temporal_zoned_date_time_object(interp, result).map(NativeResult::Value);
            }
            ARRAY_BUFFER_PROTO_BYTE_LENGTH => return array_buffer_slot_getter(&this, "byteLength"),
            ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH => {
                return array_buffer_slot_getter(&this, "maxByteLength")
            }
            ARRAY_BUFFER_PROTO_RESIZABLE => return array_buffer_slot_getter(&this, "resizable"),
            ARRAY_BUFFER_PROTO_IMMUTABLE => return array_buffer_slot_getter(&this, "immutable"),
            ARRAY_BUFFER_PROTO_DETACHED => return array_buffer_slot_getter(&this, "detached"),
            ARRAY_BUFFER_PROTO_RESIZE => return array_buffer_resize(interp, module, &this, &args),
            ARRAY_BUFFER_PROTO_SLICE => return array_buffer_slice(interp, module, &this, &args),
            ARRAY_BUFFER_PROTO_TRANSFER => {
                return array_buffer_transfer(interp, module, &this, &args, true)
            }
            ARRAY_BUFFER_PROTO_TRANSFER_TO_FIXED_LENGTH => {
                return array_buffer_transfer(interp, module, &this, &args, false)
            }
            SHARED_ARRAY_BUFFER_PROTO_BYTE_LENGTH => {
                return shared_array_buffer_slot_getter(&this, "byteLength")
            }
            SHARED_ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH => {
                return shared_array_buffer_slot_getter(&this, "maxByteLength")
            }
            SHARED_ARRAY_BUFFER_PROTO_GROWABLE => {
                return shared_array_buffer_slot_getter(&this, "growable")
            }
            SHARED_ARRAY_BUFFER_PROTO_GROW => {
                return shared_array_buffer_grow(interp, module, &this, &args)
            }
            SHARED_ARRAY_BUFFER_PROTO_SLICE => {
                return shared_array_buffer_slice(interp, module, &this, &args)
            }
            DATA_VIEW_PROTO_BUFFER => return data_view_slot_getter(&this, "buffer"),
            DATA_VIEW_PROTO_BYTE_LENGTH => return data_view_slot_getter(&this, "byteLength"),
            DATA_VIEW_PROTO_BYTE_OFFSET => return data_view_slot_getter(&this, "byteOffset"),
            TEST262_IS_PRIMITIVE => {
                Value::boolean(is_primitive(args.first().unwrap_or(&Value::undefined())))
            }
            TYPED_ARRAY_CTOR => {
                return Err(InterpError::Throw(type_error_value(
                    "%TypedArray% cannot be called directly",
                )))
            }
            ASYNC_FROM_SYNC_NEXT => return async_from_sync_next(interp, module, &this, args),
            ASYNC_FROM_SYNC_RETURN => return async_from_sync_return(interp, module, &this, args),
            ASYNC_FROM_SYNC_THROW => return async_from_sync_throw(interp, module, &this, args),
            ASYNC_ITERATOR_IDENTITY => return Ok(NativeResult::Value(this)),
            ASYNC_FROM_SYNC_VALUE_HANDLER => {
                // The `.then(F)` value unwrap. `done` is carried as a single
                // bound argument; `invoke` PREPENDS bound_args to the call
                // arguments, so the fulfilled value sits at index
                // `bound_args.len()`. Maps it to CreateIterResultObject(v, done)
                // — the value is the resolved valueWrapper, NOT forced to
                // undefined when done (ECMA-262 27.1.5.4 step 9: IteratorValue
                // is always read, regardless of done).
                let bound = _f.bound_args.len();
                let done = _f.bound_args.first().map(is_truthy).unwrap_or(false);
                let v = args.get(bound).cloned().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(crate::interp::iter_result(v, done)));
            }
            SYNC_DISPOSE_FALLBACK => {
                // `await using` fell back to a synchronous `@@dispose` (no
                // `@@asyncDispose`). Per GetDisposeMethod the disposer is called
                // but its return value is NEVER awaited — so a successful return
                // is replaced by `undefined` (a non-Promise, so the async
                // disposal path awaits `undefined`, not the disposer's result).
                // A SYNCHRONOUS throw is converted into a rejected Promise so
                // the async disposal state machine awaits it and aggregates the
                // reason into the `%SuppressedError%` chain. The disposer is
                // carried as the wrapper's single bound argument.
                let disposer = _f.bound_args.first().cloned().ok_or_else(|| {
                    InterpError::Internal("sync-dispose fallback lost its disposer".into())
                })?;
                let result = interp.call_value(module, disposer, Vec::new(), this);
                return match result {
                    Ok(_value) => Ok(NativeResult::Value(Value::undefined())),
                    Err(InterpError::Throw(reason)) => {
                        Ok(NativeResult::Value(promise_rejected(interp, reason)))
                    }
                    Err(error) => Err(error),
                };
            }
            _ => Value::undefined(),
        };
        Ok(NativeResult::Value(result))
    }
}
