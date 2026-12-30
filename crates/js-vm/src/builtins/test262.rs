//! test262 harness 原生（$262/assert）（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Build a fresh Test262Error object carrying `message`.
pub fn test262_error(msg: &str) -> Value {
    let error = error_ctor(&Value::undefined(), &[Value::string(msg)], "Test262Error");
    crate::interp::set_property(&error, &Value::string("name"), Value::string("Test262Error"));
    error
}

/// `assert.sameValue` / `assert.notSameValue`. `negate` selects the latter.
pub fn assert_same_value(args: &[Value], negate: bool) -> Result<NativeResult, InterpError> {
    let actual = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let expected = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let same = same_value(&actual, &expected);
    let ok = if negate { !same } else { same };
    if ok {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let op = if negate { "not " } else { "" };
    let detail = args
        .get(2)
        .filter(|v| matches!(v.data(), ValueData::String(_)));
    let msg = match detail {
        Some(v) => to_string(v),
        None => format!(
            "Expected {}SameValue({:?}, {:?}) to be true",
            op, actual, expected
        ),
    };
    Err(InterpError::Throw(test262_error(&msg)))
}

pub fn assert_truthy(args: &[Value]) -> Result<NativeResult, InterpError> {
    if args.first().is_some_and(is_truthy) {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let message = args
        .get(1)
        .map(to_string)
        .unwrap_or_else(|| "Expected value to be truthy".into());
    Err(InterpError::Throw(test262_error(&message)))
}

/// `assert.throws(constructor, callable[, message])` — call `callable`, expect it
/// to throw a value whose error name matches `constructor`'s. Also accepts the
/// `(ctor, callable, predicateFn)` shape: the predicate must return truthy for
/// the thrown value. Throws Test262Error if nothing is thrown or the type/predicate
/// is wrong.
pub fn assert_throws(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let ctor = args.get(0).cloned().unwrap_or_else(Value::undefined);
    // The callable is the first function-valued argument after the constructor.
    let callable = args
        .iter()
        .skip(1)
        .find(|v| v.as_function().is_some())
        .cloned();
    let callable = match callable {
        Some(f) => f,
        None => {
            return Err(InterpError::Throw(test262_error(
                "assert.throws expects a function argument",
            )))
        }
    };
    // A second function (if any) is a predicate over the thrown value.
    let predicate = args
        .iter()
        .skip(1)
        .filter(|v| v.as_function().is_some())
        .skip(1)
        .next()
        .cloned();

    let expected_name = ctor.as_function().map(|f| f.name.clone());
    let thrown = match interp.call_value(module, callable, Vec::new(), Value::undefined()) {
        Ok(_) => {
            let nm = expected_name.as_deref().unwrap_or("Error");
            let msg = format!("Expected a {nm} exception to be thrown but no exception was thrown");
            return Err(InterpError::Throw(test262_error(&msg)));
        }
        Err(InterpError::Throw(v)) => v,
        Err(other) => return Err(other),
    };
    // Test262 compares the thrown object's constructor by identity. A
    // same-named error from a different realm must not satisfy the check.
    let type_ok = thrown.is_object() && !thrown.is_function() && {
        let actual = interp.get_property_value(
            module,
            &thrown,
            &Value::string("constructor"),
            &thrown,
        )?;
        crate::interp::eq_strict(actual, ctor.clone())
    };
    if !type_ok {
        let want = expected_name.as_deref().unwrap_or("Error");
        let got = thrown_name(&thrown).unwrap_or_else(|| to_string(&thrown));
        return Err(InterpError::Throw(test262_error(&format!(
            "Expected {want} but threw {got}"
        ))));
    }
    if let Some(pred) = predicate {
        let verdict = interp.call_value(module, pred, vec![thrown.clone()], Value::undefined())?;
        if !is_truthy(&verdict) {
            return Err(InterpError::Throw(test262_error(
                "assert.throws predicate returned falsy",
            )));
        }
    }
    Ok(NativeResult::Value(thrown))
}

/// Read the `.name` property of a thrown value as a `String`.
pub fn thrown_name(v: &Value) -> Option<String> {
    let name_val = crate::interp::get_property(v, &Value::string("name"));
    if let ValueData::String(s) = name_val.data() {
        Some(s.as_str().to_string())
    } else {
        None
    }
}

/// `$DONE([error])` — async completion callback. With no argument (or
/// `undefined`) it signals success; any other argument is a failure, surfaced
/// as a throw so the runner observes it. (Async scheduling itself isn't
/// supported, but synchronous `$DONE(value)` rejection paths still matter.)
pub fn done(interp: &mut Interpreter, args: &[Value]) -> Result<NativeResult, InterpError> {
    // `$DONE` with a non-undefined argument signals an async failure. Record
    // the value on the realm BEFORE throwing: the throw occurs inside a Promise
    // reaction and is otherwise lost, which previously let failing async tests
    // be classified as PASS.
    let error = args
        .get(0)
        .filter(|v| !matches!(v.data(), ValueData::Undefined))
        .cloned();
    interp.mark_test262_done(error.clone());
    match error {
        Some(v) => Err(InterpError::Throw(v)),
        None => Ok(NativeResult::Value(Value::undefined())),
    }
}

/// JS `ToNumber` for a (primitive) `length` value: Integer/Number as-is,
/// Boolean → 1/0, String trimmed then parsed (`""`/whitespace → 0, else the
/// parsed f64 or NaN), `null` → 0, `undefined`/everything else → NaN. A `length`
/// is a primitive in practice, so this skips the `valueOf` branch of full
/// `ToNumber` (no test262 `compareArray` passes an object `length`).
pub fn length_to_number(value: &Value) -> f64 {
    match value.data() {
        ValueData::Integer(i) => *i as f64,
        ValueData::Number(n) => *n,
        ValueData::Boolean(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        ValueData::String(s) => {
            let t = s.as_str().trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        ValueData::Null => 0.0,
        _ => f64::NAN,
    }
}

/// The `compareArray` loop bound — the count of non-negative integers `i` with
/// `i < ToNumber(length)` (mirroring upstream's `for (var i = 0; i < a.length;
/// i++)`). A string `"1"` therefore yields 1 (NOT 0); a numeric `1.5` yields 2;
/// `NaN`, negative, or non-finite yields 0 (the loop never runs). Used for both
/// the comparison loop and the diagnostic format.
pub fn length_to_bound(length: &Value) -> usize {
    let n = length_to_number(length);
    if n.is_finite() && n > 0.0 {
        n.ceil() as usize
    } else {
        0
    }
}

/// `compareArray(actual, expected)` (test262 harness) — mirrors upstream
/// `assert.js`:
///   function compareArray(a, b) {            // a = actual, b = expected
///     if (b.length !== a.length) return false;   // STRICT; reads b.length then a.length
///     for (var i = 0; i < a.length; i++)
///       if (!assert._isSameValue(b[i], a[i])) return false;   // reads b[i] then a[i]
///     return true;
///   }
/// Lengths are compared with strict equality (`{length:1}` vs `{length:"1"}`
/// differ → `false`); the loop bound is `ToNumber(actual.length)` (a string
/// `"1"` → 1, not 0). Property reads go through the real `[[Get]]`, so getter
/// throws, Proxy `get` traps, and `null`/`undefined` TypeErrors propagate
/// rather than being swallowed. Read order matches upstream (expected before
/// actual) so getter side-effects observe the same sequence.
pub fn compare_array_values(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    actual: &Value,
    expected: &Value,
) -> Result<bool, InterpError> {
    // Upstream reads expected.length (b) BEFORE actual.length (a), once, for the
    // strict length check.
    let expected_len =
        interp.get_property_value(module, expected, &Value::string("length"), expected)?;
    let actual_len = interp.get_property_value(module, actual, &Value::string("length"), actual)?;
    // Strict-equal length check: {length:1} differs from {length:"1"}.
    if !value_eq_strict(&expected_len, &actual_len) {
        return Ok(false);
    }
    // Upstream `for (var i = 0; i < a.length; i++)` RE-READS `actual.length` on
    // every condition check, so a dynamic `length` getter drives the loop bound
    // live — a getter that reports the strict-check length first, then grows,
    // makes the loop compare the extra indices. The `actual_len` read above is
    // intentionally discarded: caching it would bound the loop at the stale
    // value and silently pass when the live getter would not.
    let mut i: usize = 0;
    loop {
        let cur_actual_len =
            interp.get_property_value(module, actual, &Value::string("length"), actual)?;
        let bound = length_to_bound(&cur_actual_len);
        if i >= bound {
            break;
        }
        let key = Value::string(i.to_string());
        // Upstream reads expected[i] (b) BEFORE actual[i] (a).
        let b = interp.get_property_value(module, expected, &key, expected)?;
        let a = interp.get_property_value(module, actual, &key, actual)?;
        if !same_value(&b, &a) {
            return Ok(false);
        }
        i += 1;
    }
    Ok(true)
}

/// Global `compareArray(actual, expected)` — returns a Boolean. Property-access
/// exceptions propagate.
pub fn compare_array_native(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let actual = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let expected = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let eq = compare_array_values(interp, module, &actual, &expected)?;
    Ok(NativeResult::Value(Value::boolean(eq)))
}

/// `assert.compareArray(actual, expected[, message])` — throw `Test262Error`
/// unless the two array-likes have the same contents. A primitive
/// actual/expected is rejected with `Test262Error` BEFORE any property read
/// (matching upstream `assert.js`); property-access exceptions from getters /
/// Proxy traps / `null`/`undefined` propagate as-is.
pub fn assert_compare_array(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let actual = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let expected = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if is_primitive(&actual) || is_primitive(&expected) {
        let which = if is_primitive(&actual) {
            "Actual"
        } else {
            "Expected"
        };
        return Err(InterpError::Throw(test262_error(&format!(
            "{which} argument shouldn't be primitive"
        ))));
    }
    if compare_array_values(interp, module, &actual, &expected)? {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let prefix = args.get(2).map(to_string).unwrap_or_default();
    let msg = format!(
        "{prefix}Actual {} and expected {} should have the same contents",
        format_array_like(interp, module, &actual)?,
        format_array_like(interp, module, &expected)?,
    );
    Err(InterpError::Throw(test262_error(&msg)))
}

/// Install the Test262 host objects without replacing any of the
/// JavaScript support files under test. Only async tests receive $DONE.
pub fn install_test262_host(realm: &mut js_runtime::realm::Realm, async_test: bool) {
    use id::*;
    // `%AbstractModuleSource%`: host-only constructor surfaced as
    // `$262.AbstractModuleSource` per INTERPRETING.md. It is intentionally NOT
    // installed on the global object.
    // Reinstalling the harness must preserve the realm's intrinsic identity.
    let abstract_module_source = realm
        .abstract_module_source
        .get_or_insert_with(|| native_fn("AbstractModuleSource", ABSTRACT_MODULE_SOURCE_CTOR))
        .clone();
    let dollar_262 = js_runtime::object::ObjectData::new_handle();
    let mut html_dda = JsFunction::new("", 0, 0);
    html_dda.native = Some(TEST262_HTML_DDA);
    html_dda.is_html_dda = true;
    html_dda.object.borrow_mut().remove_string_property("prototype");
    dollar_262.borrow_mut().insert_string_property(
        "IsHTMLDDA".into(),
        PropertyDescriptor::data(Value::function(html_dda)),
    );
    dollar_262.borrow_mut().properties.insert(
        "AbstractModuleSource".into(),
        js_runtime::object::PropertyDescriptor::data(abstract_module_source),
    );
    dollar_262.borrow_mut().properties.insert(
        "evalScript".into(),
        js_runtime::object::PropertyDescriptor::data(native_fn_with_length(
            "evalScript",
            TEST262_EVAL_SCRIPT,
            1,
        )),
    );
    dollar_262.borrow_mut().properties.insert(
        "createRealm".into(),
        js_runtime::object::PropertyDescriptor::data(native_fn_with_length(
            "createRealm",
            TEST262_CREATE_REALM,
            0,
        )),
    );
    dollar_262.borrow_mut().properties.insert(
        "detachArrayBuffer".into(),
        js_runtime::object::PropertyDescriptor::data(native_fn_with_length(
            "detachArrayBuffer",
            TEST262_DETACH_ARRAY_BUFFER,
            1,
        )),
    );
    dollar_262.borrow_mut().properties.insert(
        "gc".into(),
        js_runtime::object::PropertyDescriptor::data(native_fn_with_length("gc", TEST262_GC, 0)),
    );
    let dollar_262_value = Value::object(dollar_262);

    let mut install = |name: &str, value: Value| {
        realm.globals.insert(name.to_owned(), value.clone());
        realm.global_object.borrow_mut().insert_string_property(
            name.into(), PropertyDescriptor::data(value),
        );
    };
    install("$262", dollar_262_value);
    install("print", native_fn("print", CONSOLE_LOG));
    if async_test {
        install("$DONE", native_fn("$DONE", DONE));
    }
}

/// Install the host plus the native assertion library for embedding and
/// conformance runs that do not exercise the harness implementation.
pub fn install_test262_harness(realm: &mut js_runtime::realm::Realm) {
    install_test262_host(realm, true);
    use id::*;
    let globals = &mut realm.globals;
    let mut assert = JsFunction::new("assert", 0, 1);
    assert.native = Some(ASSERT);
    for (name, value) in [
        ("sameValue", native_fn("sameValue", ASSERT_SAME_VALUE)),
        (
            "notSameValue",
            native_fn("notSameValue", ASSERT_NOT_SAME_VALUE),
        ),
        ("throws", native_fn("throws", ASSERT_THROWS)),
        (
            "compareArray",
            native_fn("compareArray", ASSERT_COMPARE_ARRAY),
        ),
    ] {
        assert.object.borrow_mut().properties.insert(
            name.into(),
            js_runtime::object::PropertyDescriptor::data(value),
        );
    }
    let assert_value = Value::function(assert);
    let test262_error_value = native_fn("Test262Error", TEST262_ERROR_CTOR);
    // `Test262Error.thrower` — a static function that throws a fresh
    // Test262Error. Upstream `sta.js` defines it, and Promise combinator tests
    // use it directly (`executor(resolve, Test262Error.thrower)`, `Promise.resolve
    // = Test262Error.thrower`), so the native replacement must surface it too.
    test262_error_value
        .as_function()
        .expect("Test262Error native fn")
        .object
        .borrow_mut()
        .insert_string_property(
            "thrower".into(),
            js_runtime::object::PropertyDescriptor::data(native_fn(
                "thrower",
                TEST262_ERROR_THROWER,
            )),
        );
    // Mirror the per-error setup `install_globals` does for the native error
    // constructors: back-link `Test262Error.prototype.constructor = Test262Error`
    // and register the prototype in the name→prototype cache. The `new`
    // machinery sets an instance's [[Prototype]] to the constructor's
    // `prototype` already, so without this back-link `new
    // Test262Error().constructor` falls through to `%ObjectPrototype%.constructor`
    // (`Object`) instead of `Test262Error` — which the for-await-of (and many
    // other) `assert.sameValue(e.constructor, Test262Error)` tests assert
    // against. Real test262 defines `class Test262Error extends Error`.
    if let Some(proto_value) = test262_error_value
        .as_function()
        .and_then(|f| f.object.borrow().properties.get("prototype").cloned())
    {
        if let js_runtime::object::PropertyDescriptor::Data {
            value: proto_obj, ..
        } = proto_value
        {
            if let js_runtime::value::ValueData::Object(proto_handle) = proto_obj.data() {
                proto_handle.borrow_mut().properties.insert(
                    "constructor".to_string(),
                    js_runtime::object::PropertyDescriptor::Data {
                        value: test262_error_value.clone(),
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
            }
        }
    }
    ERROR_PROTOTYPES.with(|cell| {
        let proto = crate::interp::get_property(&test262_error_value, &Value::string("prototype"));
        cell.borrow_mut().insert("Test262Error".to_string(), proto);
    });
    // Global `compareArray` (the boolean-valued helper); `assert.compareArray`
    // wraps it to throw on mismatch.
    let compare_array_value = native_fn("compareArray", COMPARE_ARRAY);
    let is_primitive_value = native_fn_with_length("isPrimitive", TEST262_IS_PRIMITIVE, 1);
    let format_simple_value =
        native_fn_with_length("formatSimpleValue", TEST262_FORMAT_SIMPLE_VALUE, 1);
    let is_negative_zero = native_fn_with_length("isNegativeZero", TEST262_IS_NEGATIVE_ZERO, 1);

    globals.insert("assert".to_string(), assert_value.clone());
    globals.insert("Test262Error".to_string(), test262_error_value.clone());
    globals.insert("compareArray".to_string(), compare_array_value.clone());
    globals.insert("isPrimitive".to_string(), is_primitive_value.clone());
    globals.insert("formatSimpleValue".to_string(), format_simple_value.clone());
    globals.insert("isNegativeZero".to_string(), is_negative_zero.clone());

    // Mirror the harness bindings onto the real global object so
    // `globalThis.assert` / `globalThis.$DONE` (used by `asyncHelpers.js`'s
    // `asyncTest` hasOwnProperty guard and `assert.throwsAsync`) resolve.
    // Identifier lookup uses `globals`; the async helpers check the object.
    let global_object = realm.global_object.clone();
    {
        let mut obj = global_object.borrow_mut();
        obj.properties.insert(
            "assert".into(),
            js_runtime::object::PropertyDescriptor::data(assert_value),
        );
        obj.properties.insert(
            "Test262Error".into(),
            js_runtime::object::PropertyDescriptor::data(test262_error_value),
        );
        obj.properties.insert(
            "isPrimitive".into(),
            js_runtime::object::PropertyDescriptor::data(is_primitive_value),
        );
        obj.properties.insert(
            "compareArray".into(),
            js_runtime::object::PropertyDescriptor::data(compare_array_value),
        );
        obj.properties.insert(
            "formatSimpleValue".into(),
            js_runtime::object::PropertyDescriptor::data(format_simple_value),
        );
        obj.properties.insert(
            "isNegativeZero".into(),
            js_runtime::object::PropertyDescriptor::data(is_negative_zero),
        );
    }
}

/// Install the allocation-heavy `regExpUtils.js` `buildString` helper as an
/// equivalent native after the include has run. The Test262 runner opts into
/// this only for tests that declare that include; ordinary realms never expose
/// this non-standard helper.
pub fn install_test262_regexp_utils(realm: &mut js_runtime::realm::Realm) {
    let value = native_fn_with_length("buildString", id::TEST262_REGEXP_BUILD_STRING, 1);
    realm
        .globals
        .insert("buildString".to_string(), value.clone());
    realm
        .global_object
        .borrow_mut()
        .insert_string_property("buildString".into(), PropertyDescriptor::data(value));
}

/// The constructor identity historically carried by ModuleSource objects for
/// the legacy `constructor_chain` `instanceof` path. The R5 rewrite links a
/// real prototype chain instead (see [`new_module_source`]), so this is
/// retained only as a documented fallback and is currently unused.
#[allow(dead_code)]
pub fn module_source_identity() -> js_runtime::object::ConstructorIdentity {
    use id::*;
    js_runtime::object::ConstructorIdentity {
        module_instance: None,
        code: js_runtime::code::CodeId::NULL,
        function_id: 0,
        native_id: Some(ABSTRACT_MODULE_SOURCE_CTOR),
    }
}

/// Expose the intrinsic prototype without allowing user code to manufacture
/// an object with a [[ModuleSourceClassName]] internal slot.
pub(crate) fn wire_module_source_prototype(
    proto: &JsObject,
    ctor: &Value,
    function_proto: Option<Value>,
) {
    let getter = native_fn_with_length("get [Symbol.toStringTag]", id::MODULE_SOURCE_TAG, 0);
    getter.as_function().unwrap().object.borrow_mut().proto = function_proto;
    let mut object = proto.borrow_mut();
    object.insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: ctor.clone(),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    object.insert_symbol_property(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Accessor {
            get: Some(getter),
            set: None,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
}

/// Only the module host creates these objects, one per Module Record.
pub fn new_module_source(proto: Option<Value>) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.proto = proto;
        data.class = "ModuleSource";
    }
    Value::object(object)
}

/// `a instanceof B` — `OrdinaryHasInstance` (ECMA-262 §7.3.21).
///
/// Walks `O.[[Prototype]]` comparing each link to `C.prototype` by identity,
/// rather than the legacy `constructor_chain` identity table. Throws
/// (signalled by returning `false` from this infallible helper; the opcode
/// performs the callable/prototype validation and raises the TypeError) when
/// `C` is not callable or `C.prototype` is not an object.
///
/// Bound functions have no own `prototype`; follow their explicit
/// `[[BoundTargetFunction]]` chain before performing OrdinaryHasInstance.
pub fn instanceof_check(a: &Value, b: &Value) -> bool {
    use id::*;
    let Some(_) = b.as_function() else {
        return false;
    };
    let mut target = b.clone();
    while let Some(bound_target) = target
        .as_function()
        .and_then(|function| function.bound_target.clone().map(|b| *b))
    {
        target = bound_target;
    }
    // C.prototype must be an object.
    let c_proto = crate::interp::get_property(&target, &Value::string("prototype"));
    let Some(target_handle) = crate::interp::obj_as_object(&c_proto).cloned() else {
        return false;
    };
    // Walk O.[[Prototype]] by identity.
    let mut current = crate::interp::obj_as_object(a).cloned();
    while let Some(object) = current {
        if Gc::ptr_eq(&object, &target_handle) {
            return true;
        }
        let next = object
            .borrow()
            .proto
            .as_ref()
            .and_then(crate::interp::obj_as_object)
            .cloned();
        current = next;
    }
    // Error objects created without the ordinary constructor path retain the
    // historical name-based check until Error prototypes are materialized.
    let target = match target.as_function().and_then(|f| f.native) {
        Some(ERROR_CTOR) => None, // base — matches any "*Error"
        Some(TYPE_ERROR_CTOR) => Some("TypeError"),
        Some(RANGE_ERROR_CTOR) => Some("RangeError"),
        Some(SYNTAX_ERROR_CTOR) => Some("SyntaxError"),
        Some(REF_ERROR_CTOR) => Some("ReferenceError"),
        Some(URI_ERROR_CTOR) => Some("URIError"),
        Some(EVAL_ERROR_CTOR) => Some("EvalError"),
        _ => return false,
    };
    if !matches!(a.data(), ValueData::Object(_)) {
        return false;
    }
    let name_val = crate::interp::get_property(a, &Value::string("name"));
    match name_val.data() {
        ValueData::String(s) => match target {
            Some(tn) => s.as_str() == tn,
            None => s.as_str().ends_with("Error"), // Error base
        },
        _ => false,
    }
}

// ---- JSON.parse ----

pub fn test262_regexp_build_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let input_value = args.first().cloned().unwrap_or_else(Value::undefined);
    let input = interp.to_object_value(&input_value)?;
    let lone =
        interp.get_property_value(module, &input, &Value::string("loneCodePoints"), &input)?;
    let ranges = interp.get_property_value(module, &input, &Value::string("ranges"), &input)?;
    let mut units = Vec::new();

    let lone_length = interp.get_property_value(module, &lone, &Value::string("length"), &lone)?;
    let lone_length = interp.to_length_value(module, lone_length)?;
    for index in 0..lone_length {
        let value = interp.get_property_value(module, &lone, &array_index_value(index), &lone)?;
        append_code_point(&mut units, code_point_value(interp, module, value)?);
    }

    let range_length =
        interp.get_property_value(module, &ranges, &Value::string("length"), &ranges)?;
    let range_length = interp.to_length_value(module, range_length)?;
    for index in 0..range_length {
        let range =
            interp.get_property_value(module, &ranges, &array_index_value(index), &ranges)?;
        let start = interp.get_property_value(module, &range, &Value::integer(0), &range)?;
        let end = interp.get_property_value(module, &range, &Value::integer(1), &range)?;
        let start = code_point_value(interp, module, start)?;
        let end = code_point_value(interp, module, end)?;
        if start <= end {
            let additional = usize::try_from(end - start + 1).unwrap_or(usize::MAX);
            units
                .try_reserve(additional.saturating_mul(2))
                .map_err(|_| {
                    InterpError::Throw(range_error_value("generated string is too large"))
                })?;
            for code_point in start..=end {
                append_code_point(&mut units, code_point);
            }
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}
