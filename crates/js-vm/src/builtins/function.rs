//! Function 构造器家族/动态函数/@@hasInstance（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Create the realm's callable `%FunctionPrototype%` and connect `%Function%`
/// to it. Every ECMAScript and native function object uses this handle as its
/// `[[Prototype]]`; methods differ only by lacking `[[Construct]]` and an own
/// `prototype` property.
pub fn wire_function_constructor(realm: &mut js_runtime::Realm) {
    let mut prototype = JsFunction::new("", 0, 0);
    prototype.native = Some(id::FUNCTION_PROTO_CALL);
    prototype.is_constructor = false;
    prototype
        .object
        .borrow_mut()
        .remove_string_property("prototype");
    prototype.object.borrow_mut().proto = realm.object_proto.clone().map(Value::object);

    let prototype_value = Value::function(prototype.clone());
    let mut visited = HashSet::new();
    let roots: Vec<Value> = realm.globals.values().cloned().collect();
    for value in roots {
        wire_function_objects(&value, &prototype_value, &mut visited);
    }
    let Some(mut constructor) = realm.globals.get("Function").cloned() else {
        return;
    };
    if let Some(function) = constructor.as_function_mut() {
        function.object.borrow_mut().proto = Some(prototype_value.clone());
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: prototype_value.clone(),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    prototype.object.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: constructor.clone(),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    if let Some(thrower) = realm.throw_type_error.clone() {
        for name in ["caller", "arguments"] {
            prototype.object.borrow_mut().insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(thrower.clone()),
                    set: Some(thrower.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
    }
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    for (name, id, length) in [
        ("apply", id::FUNCTION_APPLY, 2),
        ("bind", id::FUNCTION_BIND, 1),
        ("call", id::FUNCTION_CALL, 1),
        ("toString", id::FUNCTION_PROTO_TO_STRING, 0),
    ] {
        let method = native_fn_with_length(name, id, length);
        if let Some(function) = method.as_function() {
            function.object.borrow_mut().proto = Some(prototype_value.clone());
        }
        prototype.object.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Data {
                value: method,
                attr: method_attr,
            },
        );
    }
    // `%FunctionPrototype%[@@hasInstance]%` (19.2.3.6): { writable: false,
    // enumerable: false, configurable: false } — the sole non-configurable
    // method slot, exactly as the spec fixes it.
    {
        let method =
            native_fn_with_length("[Symbol.hasInstance]", id::FUNCTION_HAS_INSTANCE, 1);
        if let Some(function) = method.as_function() {
            function.object.borrow_mut().proto = Some(prototype_value.clone());
        }
        prototype.object.borrow_mut().insert_symbol_property(
            js_runtime::value::JsSymbol::has_instance().id,
            PropertyDescriptor::Data {
                value: method,
                attr: Attribute::read_only(),
            },
        );
    }
    realm.globals.insert("Function".into(), constructor);
    realm.function_proto = Some(prototype_value.clone());
    if let Some(thrower) = realm.throw_type_error.clone() {
        crate::builtins::freeze_throw_type_error(&thrower, Some(&prototype_value));
    }

    // `%GeneratorPrototype%` is a genuine ordinary object. Generator values
    // inherit through their creating function's `.prototype`, which in turn
    // inherits from this realm intrinsic. The methods are ordinary unbound
    // natives: their receiver is validated at call time, so extraction and
    // `.call(...)` follow normal method semantics.
    let generator_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = generator_prototype.borrow_mut();
        prototype.class = "Generator";
        prototype.proto = realm.object_proto.clone().map(Value::object);
        for (name, native, length) in [
            ("next", crate::interp::native_id::GEN_NEXT, 1),
            ("return", crate::interp::native_id::GEN_RETURN, 1),
            ("throw", crate::interp::native_id::GEN_THROW, 1),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = realm.function_proto.clone();
            }
            prototype.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Generator"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    let generator_function_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut function_prototype = generator_function_prototype.borrow_mut();
        function_prototype.class = "Function";
        function_prototype.proto = realm.function_proto.clone();
        function_prototype.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(generator_prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        function_prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("GeneratorFunction"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let mut generator_function_constructor =
        native_fn_with_length("GeneratorFunction", id::GENERATOR_FUNCTION_CTOR, 1);
    if let Some(function) = generator_function_constructor.as_function_mut() {
        function.object.borrow_mut().set_function_realm(Some(realm.realm_id));
        // `%GeneratorFunction%` is a subclassable constructor whose
        // `[[Prototype]]` is `%Function%`, NOT `%FunctionPrototype%`
        // (is-subclass.js: Object.getPrototypeOf(GeneratorFunction) ===
        // Function). The `%GeneratorFunctionPrototype%` object above keeps
        // `%FunctionPrototype%` as ITS prototype — only the ctor redirects.
        function.object.borrow_mut().proto = realm.globals.get("Function").cloned();
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(generator_function_prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    generator_function_prototype
        .borrow_mut()
        .insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: generator_function_constructor,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    generator_prototype.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: Value::object(generator_function_prototype.clone()),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    realm.generator_proto = Some(generator_prototype);
    realm.generator_function_proto = Some(generator_function_prototype);
}

/// Create `%AsyncFunctionPrototype%`, the `[[Prototype]]` of every async
/// function in this realm, and expose `AsyncFunction` as a global constructor.
/// In the spec `%AsyncFunctionPrototype%` is an ordinary object inheriting
/// `%FunctionPrototype%`; its only own property is `constructor` plus the
/// `@@toStringTag = "AsyncFunction"` data property, and `%AsyncFunction%`
/// (async function's `.constructor`) is a constructor whose own `.prototype`
/// is `%AsyncFunctionPrototype%`. Without it async functions classify as
/// plain `[object Function]` and `async function(){}.constructor` would not
/// resolve a usable prototype. Idempotent. Runs once per realm, after
/// `wire_function_constructor` so `realm.function_proto` exists.
pub fn install_async_function_intrinsics(realm: &mut js_runtime::Realm) {
    if realm.async_function_proto.is_some() {
        return;
    }
    let function_proto = realm.function_proto.clone();
    let async_function_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = async_function_prototype.borrow_mut();
        prototype.class = "Function";
        prototype.proto = function_proto.clone();
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("AsyncFunction"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let async_function_constructor =
        native_fn_with_length("AsyncFunction", id::ASYNC_FUNCTION_CTOR, 1);
    if let Some(function) = async_function_constructor.as_function() {
        function.object.borrow_mut().set_function_realm(Some(realm.realm_id));
        // `%AsyncFunction%` is a subclassable constructor whose `[[Prototype]]`
        // is `%Function%`, NOT `%FunctionPrototype%` (AsyncFunction-is-subclass:
        // Object.getPrototypeOf(AsyncFunction) === Function). The
        // `%AsyncFunctionPrototype%` object above keeps `%FunctionPrototype%`
        // as ITS prototype — only the ctor redirects.
        function.object.borrow_mut().proto = realm.globals.get("Function").cloned();
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(async_function_prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    async_function_prototype
        .borrow_mut()
        .insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: async_function_constructor,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    realm.async_function_proto = Some(async_function_prototype);
    // `%AsyncFunction%` is NOT exposed as a global (§ is-not-a-global test):
    // like `%GeneratorFunction%`, it is reachable only through
    // `async function(){}.constructor`. No `realm.globals.insert` here.
}

/// Give every realm-owned intrinsic namespace its ordinary object prototype.
/// `install_globals` must run before `%ObjectPrototype%` is known, so namespace
/// objects such as Math/JSON/Reflect are initially created with a null internal
/// prototype. Once the Object constructor is wired, connect those direct
/// global ordinary objects to the realm's `%ObjectPrototype%`. Callable globals
/// are deliberately excluded: `wire_function_constructor` assigns those
/// `%FunctionPrototype%` instead.
pub fn wire_intrinsic_namespace_prototypes(realm: &mut js_runtime::Realm) {
    let Some(object_proto) = realm.object_proto.clone() else {
        return;
    };
    for value in realm.globals.values() {
        if value.is_function() {
            continue;
        }
        let Some(object) = crate::interp::obj_as_object(value) else {
            continue;
        };
        if object.borrow().proto.is_none() && !Gc::ptr_eq(object, &object_proto) {
            object.borrow_mut().proto = Some(Value::object(object_proto.clone()));
        }
    }
}

pub fn wire_function_objects(value: &Value, function_prototype: &Value, visited: &mut HashSet<usize>) {
    let Some(object) = crate::interp::obj_as_object(value).cloned() else {
        return;
    };
    let identity = object.addr();
    if !visited.insert(identity) {
        return;
    }

    if let Some(function) = value.as_function() {
        object.borrow_mut().proto = Some(function_prototype.clone());
        if !function.is_constructor {
            object.borrow_mut().remove_string_property("prototype");
        }
    }

    let children: Vec<Value> = {
        let data = object.borrow();
        data.properties
            .values()
            .chain(data.symbol_properties.values())
            .flat_map(|descriptor| match descriptor {
                PropertyDescriptor::Data { value, .. } => vec![value.clone()],
                PropertyDescriptor::Accessor { get, set, .. } => {
                    get.iter().chain(set.iter()).cloned().collect()
                }
            })
            .collect()
    };
    for child in children {
        wire_function_objects(&child, function_prototype, visited);
    }
}

/// `%FunctionPrototype%[@@hasInstance]%` (19.2.3.6): the observable
/// OrdinaryHasInstance(C, V). C unwraps bound functions first, V must be an
/// object, `C.prototype` is an ordinary observable Get (a poisoned getter
/// throws), and the prototype walk uses the Proxy-aware
/// `[[GetPrototypeOf]]`.
pub fn function_has_instance(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<Value, InterpError> {
    let mut constructor = this.clone();
    // A bound function delegates to its [[BoundTargetFunction]]. A
    // non-callable C does NOT throw here — OrdinaryHasInstance's first step
    // returns `false` (the `instanceof` operator raises the TypeError).
    loop {
        let Some(bound_target) = constructor
            .as_function()
            .and_then(|f| f.bound_target.clone())
        else {
            break;
        };
        constructor = *bound_target;
    }
    if !interp.is_callable_value(&constructor)? {
        return Ok(Value::boolean(false));
    }
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    // OrdinaryHasInstance returns false for a primitive before observing
    // C.prototype.
    if !value.is_object() {
        return Ok(Value::boolean(false));
    }
    let prototype = interp.get_property_value(
        module,
        &constructor,
        &Value::string("prototype"),
        &constructor,
    )?;
    let Some(target) = obj_as_object(&prototype).cloned() else {
        return Err(InterpError::Throw(type_error_value(
            "Function has non-object prototype in instanceof check",
        )));
    };
    let mut current = value;
    loop {
        current = interp.get_prototype_of_value(module, &current)?;
        if current.is_null() {
            return Ok(Value::boolean(false));
        }
        let Some(candidate) = obj_as_object(&current) else {
            return Err(InterpError::Internal(
                "GetPrototypeOf returned a non-object, non-null value".into(),
            ));
        };
        if Gc::ptr_eq(candidate, &target) {
            return Ok(Value::boolean(true));
        }
    }
}

/// Function.prototype.bind (10.2.2): observable Get of `name` and
/// `length` from the target, `L = max(ToLength(length) - boundCount, 0)`
/// (only when the target length is a Number), and the bound function's
/// name is `"bound " + targetName`.
pub fn bind_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    mut args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let target = this.as_function().map(|function| function.clone()).ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "Function.prototype.bind receiver is not callable",
        ))
    })?;
    let bound_this = if args.is_empty() {
        Value::undefined()
    } else {
        args.remove(0)
    };
    // Observable Get(Target, "name"); non-strings become the empty string.
    // BoundFunctionCreate observes [[GetPrototypeOf]] before the length
    // and name properties. Either lookup can run a Proxy trap.
    let prototype = interp.get_prototype_of_value(module, this)?;
    let bound_count = args.len() as f64;
    let length = if interp
        .get_own_property(module, this, &PropertyKey::from_str("length"))?
        .is_some()
    {
        let target_len = interp.get_property_value(module, this, &Value::string("length"), this)?;
        match target_len.data() {
            ValueData::Number(n) => {
                if n.is_infinite() && *n > 0.0 {
                    f64::INFINITY
                } else {
                    // `+ 0.0` normalizes a `-0` result to `+0`.
                    ((n.trunc() - bound_count).max(0.0)) + 0.0
                }
            }
            ValueData::Integer(n) => ((*n as f64 - bound_count).max(0.0)) + 0.0,
            _ => 0.0,
        }
    } else {
        0.0
    };
    let target_name = interp.get_property_value(module, this, &Value::string("name"), this)?;
    let name = match target_name.data() {
        ValueData::String(s) => format!("bound {s}"),
        _ => "bound ".to_string(),
    };
    let mut bound = target;
    bound.is_html_dda = false;
    let fresh = JsFunction::new_with_length(name.clone(), bound.id, 0, 0);
    bound.object = fresh.object;
    bound
        .object
        .borrow_mut()
        .remove_string_property("prototype");
    // `SetFunctionLength`: the length is re-defined as an own data property
    // (it can exceed u16 — e.g. a target length of 2**31 or MAX_SAFE_INTEGER
    // — and may be +∞).
    bound.object.borrow_mut().insert_string_property(
        "length".into(),
        PropertyDescriptor::Data {
            value: Value::number(length),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    bound.object.borrow_mut().proto = (!prototype.is_nullish()).then_some(prototype);
    bound.name = name;
    bound.bound_target = Some(Box::new(this.clone()));
    // Binding an already-bound function cannot replace its original receiver.
    // Bound arguments, however, are concatenated in binding order.
    // Each wrapper owns only its contribution. [[Call]] and [[Construct]]
    // visit the target chain in order, including nested bound functions.
    bound.bound_this = Some(Box::new(bound_this));
    bound.bound_args = args;
    Ok(NativeResult::Value(Value::function(bound)))
}

pub fn dynamic_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::Normal)
}

pub fn dynamic_generator_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::Generator)
}

pub fn dynamic_async_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::Async)
}

pub fn dynamic_async_generator_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::AsyncGenerator)
}

#[derive(Copy, Clone)]
pub enum DynamicFunctionKind {
    Normal,
    Generator,
    Async,
    AsyncGenerator,
}

pub fn dynamic_function_kind(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
    kind: DynamicFunctionKind,
) -> Result<Value, InterpError> {
    // The source has the required spelling, but "anonymous" is only
    // the display name. Keep the parameter boundary for the parser.
    let prefix = match kind {
        DynamicFunctionKind::Normal => "function",
        DynamicFunctionKind::Generator => "function*",
        DynamicFunctionKind::Async => "async function",
        DynamicFunctionKind::AsyncGenerator => "async function*",
    };
    let mut source: Vec<u16> = format!("{prefix} anonymous(").encode_utf16().collect();
    let mut args = args.into_iter();
    let body = args.next_back();
    let mut append = |source: &mut Vec<u16>, value: Value| -> Result<(), InterpError> {
        let primitive =
            interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
        let text = crate::interp::to_js_string_of_primitive(&primitive)?;
        source.extend_from_slice(text.code_units());
        Ok(())
    };
    for (i, value) in args.enumerate() {
        if i != 0 {
            source.push(u16::from(b','));
        }
        append(&mut source, value)?;
    }
    source.push(u16::from(b'\n'));
    let params_close = String::from_utf16_lossy(&source).len();
    source.extend(") {\n".encode_utf16());
    if let Some(body) = body {
        append(&mut source, body)?;
    }
    source.extend("\n}".encode_utf16());
    interp.eval_dynamic_function(module, source, params_close)
}
