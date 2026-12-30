//! 内建实现共享的通用辅助函数（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;

// ---- 参数与通用比较 -------------------------------------------------------

pub fn arg_int(args: &[Value], i: usize) -> Option<i32> {
    args.get(i).and_then(|v| match v.data() {
        ValueData::Integer(n) => Some(*n),
        ValueData::Number(n) => Some(*n as i32),
        _ => None,
    })
}

pub fn arg_f64(args: &[Value], i: usize) -> Option<f64> {
    args.get(i).and_then(|v| match v.data() {
        ValueData::Integer(n) => Some(*n as f64),
        ValueData::Number(n) => Some(*n),
        ValueData::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
        ValueData::String(s) => s.trim().parse::<f64>().ok(),
        ValueData::Null => Some(0.0),
        _ => None,
    })
}

/// Strict-equality used by indexOf/includes.
pub fn value_eq_strict(a: &Value, b: &Value) -> bool {
    match (a.data(), b.data()) {
        (ValueData::Integer(x), ValueData::Integer(y)) => x == y,
        (ValueData::Number(x), ValueData::Number(y)) => x == y,
        (ValueData::Integer(x), ValueData::Number(y)) => (*x as f64) == *y,
        (ValueData::Number(x), ValueData::Integer(y)) => *x == (*y as f64),
        (ValueData::String(x), ValueData::String(y)) => x == y,
        (ValueData::Boolean(x), ValueData::Boolean(y)) => x == y,
        (ValueData::BigInt(x), ValueData::BigInt(y)) => {
            js_runtime::value::bigint_ref(x) == js_runtime::value::bigint_ref(y)
        }
        (ValueData::Symbol(x), ValueData::Symbol(y)) => x.id == y.id,
        (ValueData::Object(x), ValueData::Object(y)) => Gc::ptr_eq(x, y),
        (ValueData::Function(x), ValueData::Function(y)) => {
            Gc::ptr_eq(
                &unsafe { x.as_immutable() }.object,
                &unsafe { y.as_immutable() }.object,
            )
        }
        (ValueData::Generator(x), ValueData::Generator(y)) => Gc::ptr_eq(x, y),
        (ValueData::Undefined, ValueData::Undefined) | (ValueData::Null, ValueData::Null) => true,
        _ => false,
    }
}

/// `Object.is` semantics (NaN equals NaN; -0 differs from +0) — what test262's
/// `assert.sameValue` checks. Numbers are normalized through `f64`.
pub fn same_value(a: &Value, b: &Value) -> bool {
    crate::interp::same_value_runtime(a, b)
}

/// SameValue identity for objects (used by the RegExp getters' `%RegExpPrototype%`
/// sentinel branch). Two objects are identical iff they share an allocation.
pub fn same_object(left: &Value, right: &Value) -> bool {
    match (left.data(), right.data()) {
        (ValueData::Object(a), ValueData::Object(b)) => Gc::ptr_eq(a, b),
        _ => false,
    }
}

pub fn is_truthy(v: &Value) -> bool {
    v.to_boolean()
}

/// Whether `value` is a primitive per test262's `isPrimitive`: not an Object
/// and not a Function. `assert.compareArray` rejects a primitive
/// actual/expected BEFORE comparing (the spec throws `Test262Error` for a
/// primitive argument rather than reading properties off it).
pub fn is_primitive(value: &Value) -> bool {
    !matches!(
        value.data(),
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..)
    )
}


// ---- this 值与原始值强转 --------------------------------------------------

pub fn string_this_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    method: &str,
) -> Result<JsString, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(format!(
                "String.prototype.{method} called on null or undefined"
            ))],
            "TypeError",
        )));
    }
    string_value(interp, module, this.clone())
}

pub fn string_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<JsString, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    match primitive.data() {
        ValueData::String(value) => Ok(value.clone()),
        _ => crate::interp::to_string_of_primitive(&primitive).map(JsString::from),
    }
}

/// `String(value)` coercion (ECMA-262 §21.1.1.1): a directly-passed Symbol
/// returns its descriptive string WITHOUT throwing (unlike ToString, which
/// throws on a bare Symbol). Any other value goes through the shared
/// ToPrimitive(string) + ToString-of-primitive trunk — a Symbol produced by the
/// conversion still throws. Shared by the `String()` call form and `new String()`.
pub fn string_coerce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Value, InterpError> {
    if let ValueData::Symbol(sym) = value.data() {
        return Ok(Value::string(format!(
            "Symbol({})",
            sym.description_text().as_deref().unwrap_or_default().to_string()
        )));
    }
    let prim = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    Ok(Value::string(crate::interp::to_string_of_primitive(&prim)?))
}

/// Map a wrapper `[[Class]]` name to its primitive family brand.
pub fn brand_for_class(class: &str) -> Option<js_runtime::object::PrimitiveBrand> {
    use js_runtime::object::PrimitiveBrand;
    Some(match class {
        "Number" => PrimitiveBrand::Number,
        "String" => PrimitiveBrand::String,
        "Boolean" => PrimitiveBrand::Boolean,
        "Symbol" => PrimitiveBrand::Symbol,
        "BigInt" => PrimitiveBrand::BigInt,
        _ => return None,
    })
}

/// The brand-checked `ThisXxxValue` abstraction shared by every wrapper
/// family's `valueOf`/`toString` (ECMA-262 §20.x.3): a primitive of `brand` is
/// returned as-is; an object carrying the matching `primitive_slot` returns the
/// slot's primitive; anything else throws TypeError. This is what makes
/// cross-family calls (`Number.prototype.valueOf.call(new Boolean(true))`) and
/// plain-object receivers (`Number.prototype.valueOf.call({})`) throw, while
/// `(5).valueOf()` (unboxed primitive) and `new Number(5).valueOf()` succeed.
pub fn this_wrapper_value(
    this: &Value,
    brand: js_runtime::object::PrimitiveBrand,
) -> Result<Value, InterpError> {
    use js_runtime::object::PrimitiveBrand;
    match this.data() {
        ValueData::Object(o) => {
            let b = o.borrow();
            match &b.primitive_slot() {
                Some(slot) if slot.brand == brand => Ok(slot.value.clone()),
                _ => Err(InterpError::Throw(type_error_value(
                    "Xxx.prototype method requires a compatible receiver",
                ))),
            }
        }
        ValueData::Integer(_) | ValueData::Number(_) if brand == PrimitiveBrand::Number => {
            Ok(this.clone())
        }
        ValueData::String(_) if brand == PrimitiveBrand::String => Ok(this.clone()),
        ValueData::Boolean(_) if brand == PrimitiveBrand::Boolean => Ok(this.clone()),
        ValueData::Symbol(_) if brand == PrimitiveBrand::Symbol => Ok(this.clone()),
        ValueData::BigInt(_) if brand == PrimitiveBrand::BigInt => Ok(this.clone()),
        _ => Err(InterpError::Throw(type_error_value(
            "Xxx.prototype method requires a compatible receiver",
        ))),
    }
}

/// `Number(value)` coercion (ECMA-262 §20.1.1.1): `ToNumeric(value)`, then a
/// BigInt result yields its Number value (no throw), so `Number(1n) === 1` and
/// `Number(Object(1n)) === 1` (the object's `valueOf` is consulted via
/// `ToPrimitive` inside `ToNumeric`), while `+1n` (which uses `ToNumber`
/// proper) throws. Shared by the call and construct paths so they never
/// diverge.
pub fn number_coerce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Value, InterpError> {
    let numeric = interp.to_numeric(module, value)?;
    match numeric.data() {
        ValueData::BigInt(b) => Ok(Value::number(js_runtime::value::bigint_ref(b).to_f64())),
        _ => Ok(numeric),
    }
}

/// `%BigInt%(value)` (§21.2.1.1). The call path shares the exact
/// decimal `JsBigInt` domain with the abstract operation ToBigInt and
/// performs observable ToPrimitive(number) before applying the constructor's
/// special allowance for integral Number values.
pub fn bigint_coerce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<Value>,
) -> Result<NativeResult, InterpError> {
    let bigint = to_bigint(interp, module, value, true)?;
    Ok(NativeResult::Value(Value::bigint(bigint)))
}

/// ToBigInt (§7.1.13). Only a call to BigInt itself permits Number primitives.
pub(super) fn to_bigint(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<Value>,
    allow_number: bool,
) -> Result<js_runtime::value::JsBigInt, InterpError> {
    let value = value.unwrap_or_else(Value::undefined);
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let bigint = match primitive.data() {
        ValueData::Integer(_) | ValueData::Number(_) if !allow_number => {
            return Err(InterpError::Throw(type_error_value(
                "cannot convert a Number to BigInt",
            )));
        }
        ValueData::BigInt(value) => js_runtime::value::bigint_ref(value).clone(),
        ValueData::Boolean(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
        ValueData::Integer(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
        ValueData::Number(value) if value.is_finite() && value.fract() == 0.0 => {
            crate::interp::integer_f64_to_bigint(*value)
        }
        ValueData::Number(_) => {
            return Err(InterpError::Throw(range_error_value(
                "BigInt requires an integral Number",
            )))
        }
        ValueData::String(value) => {
            js_runtime::value::JsBigInt::parse(value.as_str()).ok_or_else(|| {
                InterpError::Throw(error_ctor(
                    &Value::undefined(),
                    &[Value::string("invalid BigInt string")],
                    "SyntaxError",
                ))
            })?
        }
        _ => {
            return Err(InterpError::Throw(type_error_value(
                "value cannot be converted to BigInt",
            )))
        }
    };
    Ok(bigint)
}

/// ToPropertyKey the property-key argument (at `index`) of a builtin that
/// receives `[..., key, ...]` (e.g. `Object.defineProperty(O, P, Desc)`), so the
/// builtin runs user `toString`/`valueOf` exactly once via the shared trunk and
/// every downstream `prop_name` site sees an already-converted String/Symbol key.
/// Returns the args vec with the converted key in place.
pub fn to_property_key_arg(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    mut args: Vec<Value>,
    index: usize,
) -> Result<Vec<Value>, InterpError> {
    if args.len() > index {
        let key = std::mem::replace(&mut args[index], Value::undefined());
        args[index] = interp.to_property_key_value(module, key)?;
    }
    Ok(args)
}


// ---- 错误值构造 ---------------------------------------------------------

/// Construct a fresh `%ThrowTypeError%` function object — a native function that
/// throws `TypeError` on any invocation. ECMA-262 specifies a single shared
/// intrinsic; the engine mints a fresh one per unmapped arguments object (the
/// observable contract — read/write/call throws — is preserved, and minting
/// keeps `ArgumentsData` self-contained).
pub fn make_throw_type_error() -> Value {
    native_fn("", id::THROW_TYPE_ERROR)
}

/// Apply §10.2.1.3's invariants to the realm's `%ThrowTypeError%` singleton:
/// non-extensible, `length`/`name` are non-writable AND non-configurable, and
/// [[Prototype]] is the realm's %FunctionPrototype% (so it IS frozen —
/// `Object.isFrozen(%ThrowTypeError%)` is observably true).
pub fn freeze_throw_type_error(thrower: &Value, function_proto: Option<&Value>) {
    let object = thrower
        .as_function()
        .expect("TTE is a function")
        .object
        .clone();
    let mut data = object.borrow_mut();
    data.set_non_extensible(true);
    if let Some(proto) = function_proto {
        data.proto = Some(proto.clone());
    }
    let frozen = Attribute {
        writable: false,
        enumerable: false,
        configurable: false,
    };
    data.insert_string_property(
        "length".to_string(),
        PropertyDescriptor::Data {
            value: Value::integer(0),
            attr: frozen,
        },
    );
    data.insert_string_property(
        "name".to_string(),
        PropertyDescriptor::Data {
            value: Value::string(""),
            attr: frozen,
        },
    );
}

pub fn reference_error_value(message: &str) -> Value {
    error_ctor(
        &Value::undefined(),
        &[Value::string(message)],
        "ReferenceError",
    )
}

pub fn type_error_value(message: &str) -> Value {
    error_ctor(&Value::undefined(), &[Value::string(message)], "TypeError")
}

/// Construct a fresh `RangeError` value (a catchable JS error, used by
/// `toString` radix validation in place of an `Internal` error which cannot be
/// caught by user `try/catch`).
pub fn range_error_value(message: &str) -> Value {
    error_ctor(&Value::undefined(), &[Value::string(message)], "RangeError")
}


// ---- 选项对象 ----------------------------------------------------------

/// GetOptionsObject + the `alphabet` read. Returns `(url, opts)` where `opts`
/// is kept for the subsequent `lastChunkHandling`/`omitPadding` reads.
pub fn get_options_object<'v>(
    _interp: &mut Interpreter,
    _module: &BytecodeGraph<'_>,
    options: Option<&'v Value>,
) -> Result<Option<&'v Value>, InterpError> {
    match options {
        None => Ok(None),
        Some(value) if matches!(value.data(), ValueData::Undefined) => Ok(None),
        Some(value) if value.is_object() => Ok(Some(value)),
        Some(_) => Err(InterpError::Throw(type_error_value(
            "options must be an object",
        ))),
    }
}


// ---- native 函数与 namespace 工厂 ---------------------------------------

/// Build a native function value for builtin `id`.
/// Builtins installed after Function.prototype has been created must
/// inherit the function prototype of the realm in which they are defined.
pub fn native_method(
    realm: &js_runtime::Realm,
    name: &str,
    native: u16,
    length: u16,
) -> Value {
    let value = native_fn_with_length(name, native, length);
    if let Some(f) = value.as_function() {
        f.object.borrow_mut().proto = realm.function_proto.clone();
    }
    value
}

pub fn native_fn(name: &str, id: u16) -> Value {
    native_fn_with_length(name, id, 0)
}

pub fn native_fn_with_length(name: &str, id: u16, length: u16) -> Value {
    let mut f = JsFunction::new_with_length(name, 0, length, length);
    f.native = Some(id);
    f.is_constructor = native_has_construct(id);
    // `%Proxy%` is constructable but deliberately has no own `prototype`.
    // A class heritage expression therefore rejects it after observing
    // `undefined`, while `new Proxy(target, handler)` remains valid.
    if !f.is_constructor || id == id::PROXY_CTOR {
        f.object.borrow_mut().remove_string_property("prototype");
    } else if let Some(PropertyDescriptor::Data { attr, .. }) =
        f.object.borrow_mut().properties.get_mut("prototype")
    {
        *attr = Attribute::read_only();
    }
    Value::function(f)
}

pub fn native_has_construct(id: u16) -> bool {
    use self::id::*;
    matches!(
        id,
        INTL_LOCALE_CTOR..=INTL_LAST_CTOR
            | NUMBER_FN
            | STRING_FN
            | BOOLEAN_FN
            | SYMBOL_FN
            | BIGINT_FN
            | ERROR_CTOR
            | TYPE_ERROR_CTOR
            | RANGE_ERROR_CTOR
            | SYNTAX_ERROR_CTOR
            | REF_ERROR_CTOR
            | URI_ERROR_CTOR
            | EVAL_ERROR_CTOR
            | DATE_CTOR
            | TEST262_ERROR_CTOR
            | PROMISE_CTOR
            | ARRAY_CTOR
            | MAP_CTOR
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
            | FLOAT16_ARRAY_CTOR
            | FLOAT32_ARRAY_CTOR
            | FLOAT64_ARRAY_CTOR
            | BIGINT64_ARRAY_CTOR
            | BIGUINT64_ARRAY_CTOR
            | TYPED_ARRAY_CTOR
            | OBJECT_CTOR
            | FUNCTION_CTOR
            | GENERATOR_FUNCTION_CTOR
            | ASYNC_FUNCTION_CTOR
            | ASYNC_GENERATOR_FUNCTION_CTOR
            | PROXY_CTOR
            | REGEXP_CTOR
            | ABSTRACT_MODULE_SOURCE_CTOR
            | SUPPRESSED_ERROR_CTOR
            | AGGREGATE_ERROR_CTOR
            | WEAK_REF_CTOR
            | FINALIZATION_REGISTRY_CTOR
            | ITERATOR_CTOR
            | TEMPORAL_PLAIN_DATE_CTOR
            | TEMPORAL_PLAIN_MONTH_DAY_CTOR
            | TEMPORAL_PLAIN_YEAR_MONTH_CTOR
            | TEMPORAL_DURATION_CTOR
            | TEMPORAL_PLAIN_DATE_TIME_CTOR
            | TEMPORAL_PLAIN_TIME_CTOR
            | TEMPORAL_INSTANT_CTOR
            | TEMPORAL_ZONED_DATE_TIME_CTOR
            | DISPOSABLE_STACK_CTOR
            | ASYNC_DISPOSABLE_STACK_CTOR
            | SHADOW_REALM_CTOR
    )
}

/// Construct a namespace object (Math/console/Object/...) with given properties.
pub fn namespace(props: Vec<(&str, Value)>) -> Value {
    let o = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = o.borrow_mut();
        for (k, v) in props {
            b.properties.insert(k.to_string(), intrinsic_method(v));
        }
    }
    Value::object(o)
}

pub fn intrinsic_method(value: Value) -> PropertyDescriptor {
    PropertyDescriptor::Data {
        value,
        attr: Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        },
    }
}

pub fn tagged_namespace(tag: &'static str, props: Vec<(&str, Value)>) -> Value {
    let value = namespace(props);
    let object = obj_as_object(&value).expect("namespace must be an object");
    let mut object = object.borrow_mut();
    object.class = tag;
    object.symbol_properties.insert(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Data {
            value: Value::string(tag),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    drop(object);
    value
}

/// Construct a namespace whose named constant properties use intrinsic
/// read-only attributes instead of ordinary assignment attributes.
pub fn namespace_with_read_only_constants(props: Vec<(&str, Value)>, read_only: &[&str]) -> Value {
    let o = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = o.borrow_mut();
        for (key, value) in props {
            let descriptor = if read_only.contains(&key) {
                PropertyDescriptor::data_with(value, Attribute::read_only())
            } else {
                intrinsic_method(value)
            };
            b.properties.insert(key.to_string(), descriptor);
        }
    }
    Value::object(o)
}

pub fn native_function_namespace(name: &str, native: u16, props: Vec<(&str, Value)>) -> Value {
    let mut value = native_fn(name, native);
    // 克隆 object 句柄(Gc 指针拷贝,廉价)而非持有 RefMut guard 跨循环,
    // 这样函数末尾可以 move `value` 返回。
    let object = value
        .as_function_mut()
        .expect("native function namespace must be callable")
        .object
        .clone();
    for (key, property) in props {
        let descriptor = if key == "prototype" {
            PropertyDescriptor::data_with(property, Attribute::read_only())
        } else {
            intrinsic_method(property)
        };
        object
            .borrow_mut()
            .properties
            .insert(key.to_string(), descriptor);
    }
    value
}

pub fn install_native_static_methods(constructor: &Value, methods: &[(&str, u16, u16)]) {
    let function = constructor
        .as_function()
        .expect("native static methods require a function constructor");
    let mut object = function.object.borrow_mut();
    for &(name, native, length) in methods {
        object.insert_string_property(
            name.to_owned(),
            PropertyDescriptor::Data {
                value: native_fn_with_length(name, native, length),
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
}
