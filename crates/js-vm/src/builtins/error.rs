//! Error 构造器家族、prototype 快照、SuppressedError（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Every native Error subclass constructor has `%Error%` as its
/// `[[Prototype]]`. Run after `wire_function_constructor`, whose graph walk
/// first assigns `%FunctionPrototype%` to all native callables.
pub fn wire_error_constructor_inheritance(realm: &mut js_runtime::Realm) {
    let Some(error) = realm.globals.get("Error").cloned() else {
        return;
    };
    for name in [
        "EvalError",
        "RangeError",
        "ReferenceError",
        "SyntaxError",
        "TypeError",
        "URIError",
        "AggregateError",
        "SuppressedError",
    ] {
        let Some(constructor) = realm.globals.get(name) else {
            continue;
        };
        if let Some(function) = constructor.as_function() {
            function.object.borrow_mut().proto = Some(error.clone());
        }
    }
}

/// `Error.isError(value)` (ES2025 §20.5.2.2): whether `value` carries the
/// Error internal data slot. The engine marks error instances by their
/// `class` tag.
pub fn error_is_error(_this: &Value, args: &[Value]) -> Result<NativeResult, InterpError> {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let is_error = obj_as_object(&value).is_some_and(|object| {
        matches!(
            object.borrow().class,
            "Error"
                | "TypeError"
                | "RangeError"
                | "SyntaxError"
                | "ReferenceError"
                | "URIError"
                | "EvalError"
                | "AggregateError"
                | "SuppressedError"
        )
    });
    Ok(NativeResult::Value(Value::boolean(is_error)))
}

/// `%ObjectPrototype%.toString` tag (ECMA-262 §19.1.3.6): an own
/// `Symbol.toStringTag` (the well-known id) that is a String wins; otherwise the
/// tag is the spec `[[Class]]`-derived name (the object's `class` field, falling
/// back to `"Object"`). Direct primitive receivers map to their builtin tag, so
/// `Object.prototype.toString.call("x")` is `"[object String]"`.
/// `%ObjectPrototype%.toString` tag (ECMA-262 §19.1.3.6). The
/// `Symbol.toStringTag` of an object is read via **`[[Get]]`** (not a direct
/// own-data lookup), so an inherited tag, an accessor getter, or a Proxy trap
/// fires — and a throwing getter propagates. The tag must be a String, else
/// the object's `[[Class]]` name is used. Direct primitive receivers map to
/// their builtin tag, so `Object.prototype.toString.call("x")` is
/// `"[object String]"`.
/// `%ErrorPrototype%.toString` (ECMA-262 §20.5.3.1):
/// 1. `O = this value`; if Type(O) is not Object → TypeError (so
///    `Error.prototype.toString.call(1)` throws; unlike valueOf there is NO
///    ToObject coercion).
/// 2. `name = Get(O, "name")`; undefined → `"Error"`, else `ToString(name)`
///    (a throwing `name.toString` propagates here).
/// 3. `msg = Get(O, "message")`; undefined → `""`, else `ToString(msg)`.
///
/// The `Get` → `ToString` steps are INTERLEAVED per spec (not both-Get-then-
/// both-ToString): a throwing `ToString(name)` aborts BEFORE the `message`
/// getter runs. `Get` is observable (`get_property_value`) so accessors fire.
pub fn error_proto_to_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<Value, InterpError> {
    if !matches!(
        this.data(),
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(_, _)
    ) {
        return Err(InterpError::Throw(type_error_value(
            "Error.prototype.toString requires an object receiver",
        )));
    }
    let name_val = interp.get_property_value(module, this, &Value::string("name"), this)?;
    let name = if matches!(name_val.data(), ValueData::Undefined) {
        "Error".to_string()
    } else {
        crate::interp::to_string_of_primitive(&interp.to_primitive(
            module,
            name_val,
            crate::interp::ToPrimitiveHint::String,
        )?)?
    };
    let msg_val = interp.get_property_value(module, this, &Value::string("message"), this)?;
    let message = if matches!(msg_val.data(), ValueData::Undefined) {
        String::new()
    } else {
        crate::interp::to_string_of_primitive(&interp.to_primitive(
            module,
            msg_val,
            crate::interp::ToPrimitiveHint::String,
        )?)?
    };
    let value = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    Ok(Value::string(value))
}

/// Snapshot the currently bootstrapped realm's native Error prototype map.
/// Ownership is transferred to `Realm::error_prototypes`; the thread-local is
/// retained only as the active view used by legacy free error constructors.
pub fn snapshot_error_prototypes() -> std::collections::HashMap<String, Value> {
    ensure_error_prototype_gc_roots();
    ERROR_PROTOTYPES.with(|cell| cell.borrow().clone())
}

/// 把 thread-local 的 `ERROR_PROTOTYPES` 注册为 GC 额外精确根。这是
/// Interpreter root provider 覆盖不到的存活面:其 Value 指向的 prototype
/// 对象若不登记,minor/major GC 会把"只被该 TLS 持有"的 prototype 误回收
/// (跨 realm 引擎交替时 Realm 自身不可达,恰是这种情况)。
pub fn ensure_error_prototype_gc_roots() {
    // 每线程安装一次:GC 根表本身是 thread-local,进程级 Once(锁)会让
    // 第二个测试线程误判"已安装"而漏掉本线程的根登记。
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if INSTALLED.with(|i| i.replace(true)) {
        return;
    }
    js_runtime::gc::heap::add_extra_root_tracer(|v| {
        // 当前视图 + 全部曾激活 realm(Weak 升级成功 = 引擎仍存活)。
        ERROR_PROTOTYPES.with(|cell| {
            for value in cell.borrow().values() {
                v.visit_value(value);
            }
        });
        ROOTED_ERROR_REALMS.with(|realms| {
            for weak in realms.borrow().iter() {
                if let Some(realm) = weak.upgrade() {
                    // 完整 Realm trace(global_object/globals/全部 intrinsic
                    // 原型):挂起引擎的整个 realm 都必须是活对象。
                    let guard = realm.borrow();
                    js_runtime::gc::Trace::trace(&*guard, v);
                }
            }
        });
    });
}

/// Select one realm's Error prototype registry as the active view. The weak
/// identity guard distinguishes separate engines whose local RealmId allocators
/// both start at 1, while avoiding a HashMap clone on every VM instruction.
pub fn activate_error_prototypes(
    realm: &std::rc::Rc<std::cell::RefCell<js_runtime::realm::Realm>>,
) {
    ensure_error_prototype_gc_roots();
    let already_active = ACTIVE_ERROR_REALM.with(|active| {
        active
            .borrow()
            .as_ref()
            .and_then(std::rc::Weak::upgrade)
            .is_some_and(|current| std::rc::Rc::ptr_eq(&current, realm))
    });
    if already_active {
        return;
    }
    let prototypes = realm.borrow().error_prototypes.clone();
    ERROR_PROTOTYPES.with(|cell| *cell.borrow_mut() = prototypes);
    ACTIVE_ERROR_REALM.with(|active| {
        *active.borrow_mut() = Some(std::rc::Rc::downgrade(realm));
    });
    ROOTED_ERROR_REALMS.with(|realms| {
        let mut realms = realms.borrow_mut();
        if !realms.iter().any(|w| {
            w.upgrade()
                .is_some_and(|r| std::rc::Rc::ptr_eq(&r, realm))
        }) {
            realms.push(std::rc::Rc::downgrade(realm));
        }
    });
}

/// Create (or populate) a standard Error object.
/// Works for both `new TypeError("m")` (this=fresh obj) and `TypeError("m")`
/// (this=undefined → create a new object).
pub fn error_ctor(this: &Value, args: &[Value], name: &str) -> Value {
    let obj = if matches!(this.data(), ValueData::Object(_)) {
        this.clone()
    } else {
        Value::object(js_runtime::object::ObjectData::new_handle())
    };
    // Link the instance's [[Prototype]] to `%XxxErrorPrototype%` so
    // `err.constructor === XxxError` and `err instanceof XxxError` resolve
    // through the real prototype chain. Only when the instance was freshly
    // created here (its proto is still the realm `%ObjectPrototype%` / empty):
    // a `super()` call inside `class E extends Error {}` passes the subclass
    // instance as `this`, whose `[[Prototype]]` must stay `Subclass.prototype`.
    let is_fresh = matches!(this.data(), ValueData::Undefined)
        || !matches!(this.data(), ValueData::Object(_) | ValueData::Function(..));
    if let Some(handle) = obj_as_object_value(&obj) {
        handle.borrow_mut().class = match name {
            "TypeError" => "TypeError",
            "RangeError" => "RangeError",
            "SyntaxError" => "SyntaxError",
            "ReferenceError" => "ReferenceError",
            "URIError" => "URIError",
            "EvalError" => "EvalError",
            "Test262Error" => "Test262Error",
            _ => "Error",
        };
    }
    if is_fresh {
        ERROR_PROTOTYPES.with(|cell| {
            if let Some(proto) = cell.borrow().get(name).cloned() {
                if let Some(handle) = obj_as_object_value(&obj) {
                    handle.borrow_mut().proto = Some(proto);
                }
            }
        });
    }
    // `name` and the default empty `message` live on the intrinsic prototype.
    // An instance gets an own `message` only when the constructor received a
    // non-undefined argument. Besides matching InstallErrorCause/CreateError,
    // this keeps frequently-thrown empty errors as a prototype plus no own
    // properties rather than allocating and hashing two redundant entries.
    if let Some(message) = args.first().filter(|message| !message.is_undefined()) {
        define_non_enumerable_data(&obj, "message", Value::string(to_string(message)));
    }
    obj
}

/// Define an own data property with the spec's "non-enumerable data property"
/// attributes (`[[Writable]]: true`, `[[Enumerable]]: false`,
/// `[[Configurable]]: true`), mirroring `CreateNonEnumerableDataPropertyOrThrow`.
/// `name` is NOT an own property of a `%SuppressedError%` instance — it lives on
/// `%SuppressedError.prototype%` (installed in `install_globals`) — so it is
/// never written here. `message` becomes an own property only when the
/// constructor was given a non-undefined message (ECMA-262 SuppressedError
/// constructor step 5, `CreateMethodProperty` — same attributes).
pub fn define_non_enumerable_data(obj: &Value, key: &str, value: Value) {
    let Some(handle) = obj_as_object_value(obj) else {
        return;
    };
    handle
        .borrow_mut()
        .insert_string_property(key.to_string(), js_runtime::object::PropertyDescriptor::Data {
            value,
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        });
}

pub fn active_error_prototype(name: &str) -> Option<Value> {
    ERROR_PROTOTYPES.with(|cell| cell.borrow().get(name).cloned())
}

/// AggregateError(errors, message, options). Allocation/prototype selection is
/// performed by the caller before this algorithm when invoked through
/// [[Construct]]; a direct call supplies the active realm intrinsic prototype.
/// Observable work follows the spec order: message, cause, then IteratorToList.
pub fn aggregate_error_create(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: &[Value],
    prototype: Option<Value>,
) -> Result<Value, InterpError> {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Error";
        data.proto = prototype;
    }
    let result = Value::object(object);

    if let Some(message) = args.get(1).filter(|value| !value.is_undefined()) {
        let primitive = interp.to_primitive(
            modules,
            message.clone(),
            crate::interp::ToPrimitiveHint::String,
        )?;
        let message = crate::interp::to_string_of_primitive(&primitive)?;
        define_non_enumerable_data(&result, "message", Value::string(message));
    }

    if let Some(options) = args.get(2).filter(|value| value.is_object()) {
        let cause_key = Value::string("cause");
        if interp.has_property_observable(modules, options, &cause_key)? {
            let cause = interp.get_property_value(modules, options, &cause_key, options)?;
            define_non_enumerable_data(&result, "cause", cause);
        }
    }

    let errors = args.first().cloned().unwrap_or_else(Value::undefined);
    let errors = interp.iterable_to_list(modules, errors)?;
    define_non_enumerable_data(
        &result,
        "errors",
        make_array(errors, interp.array_prototype()),
    );
    Ok(result)
}

/// ECMA-262 `%SuppressedError%` (Explicit Resource Management). Carries the
/// disposer's error as `error` and the pre-existing completion as `suppressed`
/// (which may itself be a `SuppressedError`, forming the aggregation chain).
///
/// Per spec, `error` and `suppressed` are own, non-enumerable data properties;
/// `name`/"message" defaults come from `%SuppressedError.prototype%` (only a
/// non-undefined `message` argument creates an own `message`).
/// The user-facing Error constructor path: observable `ToString(message)`
/// (ToPrimitive first, so a `valueOf`/`toString`/`Symbol.toPrimitive` hook and
/// a Symbol message both behave), then the fast allocator, then
/// `InstallErrorCause(O, options)` — `HasProperty` + `Get` on `options.cause`.
pub fn error_ctor_observable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    mut args: Vec<Value>,
    name: &str,
) -> Result<Value, InterpError> {
    if let Some(message) = args.first().cloned() {
        if !message.is_undefined() {
            let primitive =
                interp.to_primitive(module, message, crate::interp::ToPrimitiveHint::String)?;
            args[0] = Value::string(crate::interp::to_string_of_primitive(&primitive)?);
        }
    }
    let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let value = error_ctor(this, &args, name);
    // InstallErrorCause (20.5.8.1).
    if options.is_object()
        && interp.has_property_observable(module, &options, &Value::string("cause"))?
    {
        let cause =
            interp.get_property_value(module, &options, &Value::string("cause"), &options)?;
        define_non_enumerable_data(&value, "cause", cause);
    }
    Ok(value)
}

/// `get Error.prototype.stack` (ES2025): the receiver must be an Object; a
/// receiver without the [[ErrorData]] slot yields `undefined`; otherwise an
/// implementation-defined string (`"<class>: <message>"`, or just the class
/// when there is no message).
pub fn error_stack_get(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<Value, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Error.prototype.stack getter called on a non-object",
        )));
    }
    let Some(object) = obj_as_object(this) else {
        return Ok(Value::undefined());
    };
    let object = object.clone();
    let class = object.borrow().class.clone();
    if !is_error_class(&class) {
        return Ok(Value::undefined());
    }
    let message = object
        .borrow()
        .properties
        .get("message")
        .map(|descriptor| match descriptor {
            PropertyDescriptor::Data { value, .. } => value.clone(),
            _ => Value::undefined(),
        })
        .filter(|value| !value.is_undefined())
        .map(|value| {
            let primitive =
                interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
            crate::interp::to_string_of_primitive(&primitive)
        })
        .transpose()?
        .unwrap_or_default();
    Ok(Value::string(if message.is_empty() {
        class.to_string()
    } else {
        format!("{class}: {message}")
    }))
}

/// `set Error.prototype.stack ( v )` via
/// SetterThatIgnoresPrototypeProperties(this, %Error.prototype%, "stack", v):
/// `Object` this, String `v`, a TypeError when the receiver IS `%ErrorPrototype%`
/// (assignment emulation), then an observable own-property path —
/// CreateDataPropertyOrThrow when no own `stack` exists, otherwise an
/// ordinary observable `Set` with Throw.
pub fn error_stack_set(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Error.prototype.stack setter called on a non-object",
        )));
    }
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    // Step 3: `v` must already be a String — no conversion.
    let ValueData::String(text) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Error.prototype.stack setter requires a String value",
        )));
    };
    let _ = text;
    // Step 2 of SetterThatIgnoresPrototypeProperties: the receiver IS the
    // home prototype — emulate assignment to a non-writable property.
    if let Some(home) = active_error_prototype("Error") {
        if let (Some(this_obj), Some(home_obj)) = (obj_as_object(this), obj_as_object(&home)) {
            if Gc::ptr_eq(this_obj, home_obj) {
                return Err(InterpError::Throw(type_error_value(
                    "cannot assign to Error.prototype.stack",
                )));
            }
        }
    }
    let key = PropertyKey::from_str("stack");
    let existing = interp.get_own_property(module, this, &key)?;
    if existing.is_none() {
        interp.create_data_property(module, this, &key, value)?;
    } else if !interp.set_property_value(module, this, &key.to_value(), value, this)? {
        return Err(InterpError::Throw(type_error_value(
            "cannot assign to the existing stack property",
        )));
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn is_error_class(class: &str) -> bool {
    matches!(
        class,
        "Error"
            | "TypeError"
            | "RangeError"
            | "SyntaxError"
            | "ReferenceError"
            | "URIError"
            | "EvalError"
            | "AggregateError"
            | "SuppressedError"
            | "Test262Error"
    )
}

/// The error-family name a native constructor id selects (for
/// GetPrototypeFromConstructor's realm fallback), if any.
pub fn error_ctor_name(native: u16) -> Option<&'static str> {
    use id::*;
    Some(match native {
        ERROR_CTOR => "Error",
        TYPE_ERROR_CTOR => "TypeError",
        RANGE_ERROR_CTOR => "RangeError",
        SYNTAX_ERROR_CTOR => "SyntaxError",
        REF_ERROR_CTOR => "ReferenceError",
        URI_ERROR_CTOR => "URIError",
        EVAL_ERROR_CTOR => "EvalError",
        SUPPRESSED_ERROR_CTOR => "SuppressedError",
        AGGREGATE_ERROR_CTOR => "AggregateError",
        _ => return None,
    })
}

/// The user-facing SuppressedError path: observable `ToString(message)`
/// first, then own properties in spec order (`message`, `error`,
/// `suppressed`), then `InstallErrorCause(O, options)` (4th argument).
pub fn suppressed_error_ctor_observable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    mut args: Vec<Value>,
) -> Result<Value, InterpError> {
    if let Some(message) = args.get(2).cloned() {
        if !message.is_undefined() {
            let primitive =
                interp.to_primitive(module, message, crate::interp::ToPrimitiveHint::String)?;
            args[2] = Value::string(crate::interp::to_string_of_primitive(&primitive)?);
        }
    }
    let options = args.get(3).cloned().unwrap_or_else(Value::undefined);
    let value = suppressed_error_ctor(this, &args);
    if options.is_object()
        && interp.has_property_observable(module, &options, &Value::string("cause"))?
    {
        let cause =
            interp.get_property_value(module, &options, &Value::string("cause"), &options)?;
        define_non_enumerable_data(&value, "cause", cause);
    }
    Ok(value)
}

pub fn suppressed_error_ctor(this: &Value, args: &[Value]) -> Value {
    let error = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let suppressed = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let obj = if matches!(this.data(), ValueData::Object(_)) {
        this.clone()
    } else {
        Value::object(js_runtime::object::ObjectData::new_handle())
    };
    // SuppressedError instances carry [[ErrorData]] like every other error
    // (tagged via the class registry `Error.isError` consults).
    if let Some(handle) = obj_as_object_value(&obj) {
        handle.borrow_mut().class = "Error";
    }
    // Link the instance's [[Prototype]] to `%SuppressedError.prototype%` so
    // `e instanceof SuppressedError` and `e.name` resolve through the prototype
    // chain. Only when the instance was freshly created here (its proto is still
    // the realm default): a `super()` call inside `class E extends
    // SuppressedError {}` passes the subclass instance as `this`, whose
    // `[[Prototype]]` must stay `E.prototype`.
    let is_fresh = matches!(this.data(), ValueData::Undefined)
        || !matches!(this.data(), ValueData::Object(_) | ValueData::Function(..));
    if is_fresh {
        ERROR_PROTOTYPES.with(|cell| {
            if let Some(proto) = cell.borrow().get("SuppressedError").cloned() {
                if let Some(handle) = obj_as_object_value(&obj) {
                    handle.borrow_mut().proto = Some(proto);
                }
            }
        });
    }
    // Property order per spec: `message` (only when the argument is not
    // `undefined`), then `error`, then `suppressed`.
    if let Some(msg) = args.get(2) {
        if !msg.is_undefined() {
            define_non_enumerable_data(&obj, "message", Value::string(to_string(msg)));
        }
    }
    define_non_enumerable_data(&obj, "error", error);
    define_non_enumerable_data(&obj, "suppressed", suppressed);
    obj
}

/// Build a `%SuppressedError%` value wrapping `error` over `suppressed`
/// (used by the disposal aggregation path).
pub fn make_suppressed_error(error: Value, suppressed: Value) -> Value {
    suppressed_error_ctor(&Value::undefined(), &[error, suppressed])
}


#[cfg(test)]
mod suppressed_error_tests {
    use super::*;

    /// A realm whose vm-level globals (incl. `%SuppressedError%` and the
    /// name→prototype cache) are installed, matching what `Interpreter::new`
    /// does on first use.
    fn install_vm_globals() -> std::collections::HashMap<String, Value> {
        let mut globals = std::collections::HashMap::new();
        install_globals(&mut globals);
        globals
    }

    fn obj(v: &Value) -> js_runtime::object::JsObject {
        match v.data() {
            ValueData::Object(o) => o.clone(),
            _ => panic!("expected an object"),
        }
    }

    fn own_string_keys(v: &Value) -> Vec<String> {
        let handle = obj(v);
        let ordered = handle.borrow_mut().own_property_keys_ordered();
        ordered
            .into_iter()
            .filter_map(|k| match k {
                js_runtime::object::PropertyKey::String(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn own_properties_are_only_error_and_suppressed_and_non_enumerable() {
        let _globals = install_vm_globals();
        let e1 = Value::string("e1");
        let e2 = Value::string("e2");
        let se = make_suppressed_error(e1.clone(), e2.clone());

        // Own string keys: error + suppressed, both non-enumerable. With no
        // message argument there must be no own `message`, and `name` must NOT
        // be an own property (it lives on the prototype).
        let keys = own_string_keys(&se);
        assert!(!keys.contains(&"name".to_string()));
        assert!(!keys.contains(&"message".to_string()));
        assert!(keys.contains(&"error".to_string()));
        assert!(keys.contains(&"suppressed".to_string()));

        let handle = obj(&se);
        let b = handle.borrow();
        let error = b.properties.get("error").expect("own error");
        assert!(error.enumerable() == false);
        assert!(error.writable());
        assert!(error.configurable());
        assert!(same_value(
            &crate::interp::get_property(&se, &Value::string("error")),
            &e1
        ));
        let suppressed = b.properties.get("suppressed").expect("own suppressed");
        assert!(suppressed.enumerable() == false);
        assert!(same_value(
            &crate::interp::get_property(&se, &Value::string("suppressed")),
            &e2
        ));
    }

    #[test]
    fn message_argument_creates_own_non_enumerable_message() {
        let _globals = install_vm_globals();
        let se = make_suppressed_error(Value::integer(1), Value::integer(2));
        let with_msg = suppressed_error_ctor(
            &Value::undefined(),
            &[Value::integer(1), Value::integer(2), Value::string("boom")],
        );
        let keys = own_string_keys(&with_msg);
        assert!(keys.contains(&"message".to_string()));

        let handle = obj(&with_msg);
        let b = handle.borrow();
        let msg = b.properties.get("message").expect("own message");
        assert!(msg.enumerable() == false);
        assert!(same_value(
            &crate::interp::get_property(&with_msg, &Value::string("message")),
            &Value::string("boom")
        ));
        // Without a message argument, the prototype default "" applies.
        assert!(same_value(
            &crate::interp::get_property(&se, &Value::string("message")),
            &Value::string("")
        ));
    }

    #[test]
    fn name_reads_from_prototype_and_instanceof_resolves() {
        let globals = install_vm_globals();
        let ctor = globals.get("SuppressedError").cloned().expect("ctor");
        let se = make_suppressed_error(Value::undefined(), Value::undefined());

        // `name` and default `message` resolve through `%SuppressedError.prototype%`.
        assert!(same_value(
            &crate::interp::get_property(&se, &Value::string("name")),
            &Value::string("SuppressedError")
        ));
        assert!(same_value(
            &crate::interp::get_property(&se, &Value::string("message")),
            &Value::string("")
        ));
        // `SuppressedError.prototype.constructor === SuppressedError`.
        let proto = crate::interp::get_property(&ctor, &Value::string("prototype"));
        assert!(same_value(
            &crate::interp::get_property(&proto, &Value::string("constructor")),
            &ctor
        ));
        // The instance's [[Prototype]] chain reaches the constructor's prototype
        // (i.e. the ERROR_PROTOTYPES link ran), so `instanceof` style checks work.
        let instance_proto = obj(&se).borrow().proto.clone();
        assert!(instance_proto.is_some());
        assert!(same_value(
            &crate::interp::get_property(
                &instance_proto.clone().unwrap(),
                &Value::string("constructor")
            ),
            &ctor
        ));
    }

    #[test]
    fn prototype_has_no_own_error_or_suppressed() {
        let globals = install_vm_globals();
        let ctor = globals.get("SuppressedError").cloned().unwrap();
        let proto = crate::interp::get_property(&ctor, &Value::string("prototype"));
        let keys = own_string_keys(&proto);
        assert!(!keys.contains(&"error".to_string()));
        assert!(!keys.contains(&"suppressed".to_string()));
        // name/message/constructor live on the prototype.
        assert!(keys.contains(&"name".to_string()));
        assert!(keys.contains(&"message".to_string()));
        assert!(keys.contains(&"constructor".to_string()));
    }
}
