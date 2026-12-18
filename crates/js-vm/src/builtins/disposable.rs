//! DisposableStack / AsyncDisposableStack 与显式资源管理（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Read the receiver's DisposableStack internal slots, brand-checking the
/// family. `async_family` selects `ObjectData::async_disposable_stack` over
/// `disposable_stack`, so `use.call(asyncStack)` throws for the wrong family.
pub fn disposable_stack_data(
    this: &Value,
    async_family: bool,
) -> Result<js_runtime::object::DisposableStackData, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| {
            let object = object.borrow();
            if async_family {
                object.async_disposable_stack().cloned()
            } else {
                object.disposable_stack().cloned()
            }
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "DisposableStack method called on incompatible receiver",
            ))
        })
}

/// Require the stack to be in the Pending state, else ReferenceError
/// (`dispose` on a disposed stack throws).
pub fn require_pending_stack(
    this: &Value,
    async_family: bool,
) -> Result<js_runtime::object::DisposableStackData, InterpError> {
    let data = disposable_stack_data(this, async_family)?;
    if data.state == js_runtime::object::DisposableState::Disposed {
        return Err(InterpError::Throw(reference_error_value(
            "DisposableStack is already disposed",
        )));
    }
    Ok(data)
}

/// GetDisposeMethod (§27.2.3.1): return the `key` property of `value` if
/// callable, else throw TypeError. `key` is the dispose symbol for this family.
/// `%AsyncIteratorPrototype%[Symbol.asyncDispose]` (§27.1.2.4): resolve
/// `undefined` after invoking (and awaiting) `this.return`. The capability is
/// created before anything observable, so every abrupt completion below
/// rejects the RETURNED promise instead of throwing.
pub fn async_iterator_async_dispose(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let promise_ctor = interp.promise_constructor().unwrap_or_else(|| {
        // Bootstrap ordering safety: %Promise% is wired before any user code.
        unreachable!("asyncDispose called before %Promise% exists")
    });
    let (promise, resolve, reject) =
        new_promise_capability(interp, module, &promise_ctor)?;
    let reject_with = |interp: &mut Interpreter, value: Value| -> Result<NativeResult, InterpError> {
        let _ = interp.call_value(module, reject.clone(), vec![value], Value::undefined());
        Ok(NativeResult::Value(promise.clone()))
    };
    // GetMethod(O, "return") — a throwing getter rejects.
    let return_method = match interp.get_property_value(
        module,
        this,
        &Value::string("return"),
        this,
    ) {
        Ok(method) => method,
        Err(InterpError::Throw(value)) => return reject_with(interp, value),
        Err(error) => return Err(error),
    };
    if return_method.is_undefined() {
        let _ = interp.call_value(module, resolve, vec![Value::undefined()], Value::undefined());
        return Ok(NativeResult::Value(promise));
    }
    if !interp.is_callable_value(&return_method)? {
        return reject_with(
            interp,
            type_error_value("iterator return method is not callable"),
        );
    }
    let result = match interp.call_value(module, return_method, Vec::new(), this.clone()) {
        Ok(result) => result,
        Err(InterpError::Throw(value)) => return reject_with(interp, value),
        Err(error) => return Err(error),
    };
    // PromiseResolve(%Promise%, result) — a rejected result promise is folded
    // in here, so its reason surfaces through the reaction's reject path.
    let wrapper = match promise_resolve_observable(interp, module, &promise_ctor, result) {
        Ok(wrapper) => wrapper,
        Err(InterpError::Throw(value)) => return reject_with(interp, value),
        Err(error) => return Err(error),
    };
    // PerformPromiseThen(wrapper, unwrap→undefined, undefined, capability).
    let unwrap = native_fn_with_length("", id::ASYNC_DISPOSE_UNWRAP, 1);
    let target_promise = promise_object(&wrapper)
        .expect("PromiseResolve returns a native promise");
    let reaction = PromiseReaction {
        on_fulfilled: Some(unwrap),
        on_rejected: None,
        result: new_promise(interp),
        continuation: None,
        capability: Some(js_runtime::object::PromiseCapability {
            promise: promise_object(&promise).expect("capability promise"),
            resolve: resolve.clone(),
            reject: reject.clone(),
        }),
        promise_all: None,
        promise_all_settled: None,
        promise_any: None,
    };
    let state = {
        let mut object = target_promise.borrow_mut();
        let data = object.promise_slot_mut().unwrap();
        match &data.state {
            PromiseState::Pending => {
                data.reactions.push(reaction.clone());
                None
            }
            state => Some(state.clone()),
        }
    };
    if let Some(state) = state {
        let (argument, rejected) = match state {
            PromiseState::Fulfilled(value) => (value, false),
            PromiseState::Rejected(value) => (value, true),
            PromiseState::Pending => unreachable!(),
        };
        interp.enqueue_promise_job(crate::interp::PromiseJob::Reaction {
            reaction,
            argument,
            rejected,
        });
    }
    Ok(NativeResult::Value(promise))
}

pub fn get_dispose_method(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: &Value,
    key: &Value,
) -> Result<Value, InterpError> {
    let method = interp.get_property_value(modules, value, key, value)?;
    if method.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "value does not have the required dispose method",
        )));
    }
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "value's dispose method is not callable",
        )));
    }
    Ok(method)
}

/// GetPrototypeFromConstructor for the disposable-stack families: Get
/// `constructor.prototype`; if it is an object use it, else fall back to the
/// constructor realm's intrinsic default prototype.
pub fn disposable_stack_prototype_from_new_target(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    new_target: &Value,
    async_family: bool,
) -> Result<Option<Value>, InterpError> {
    let new_target = if new_target.is_nullish() {
        // Called without `new` (shouldn't happen — checked by the ctor) or a
        // direct constructor call where newTarget is the ctor itself.
        return interp.function_realm_disposable_stack_prototype(&Value::undefined(), async_family);
    } else {
        new_target
    };
    let proto =
        interp.get_property_value(modules, new_target, &Value::string("prototype"), new_target)?;
    if proto.is_object() {
        Ok(Some(proto))
    } else {
        interp.function_realm_disposable_stack_prototype(new_target, async_family)
    }
}

pub fn disposable_stack_ctor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    _this: &Value,
    _args: Vec<Value>,
    is_construct: bool,
    new_target: Option<Value>,
) -> Result<NativeResult, InterpError> {
    if !is_construct {
        return Err(InterpError::Throw(type_error_value(
            "DisposableStack must be called with new",
        )));
    }
    let prototype = disposable_stack_prototype_from_new_target(
        interp,
        modules,
        new_target.as_ref().unwrap_or(&Value::undefined()),
        false,
    )?;
    let instance = js_runtime::object::ObjectData::new_handle();
    {
        let mut object = instance.borrow_mut();
        object.class = "DisposableStack";
        object.proto = prototype;
        object.set_disposable_stack(Some(js_runtime::object::DisposableStackData::default()));
    }
    Ok(NativeResult::Value(Value::object(instance)))
}

pub fn async_disposable_stack_ctor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    _this: &Value,
    _args: Vec<Value>,
    is_construct: bool,
    new_target: Option<Value>,
) -> Result<NativeResult, InterpError> {
    if !is_construct {
        return Err(InterpError::Throw(type_error_value(
            "AsyncDisposableStack must be called with new",
        )));
    }
    let prototype = disposable_stack_prototype_from_new_target(
        interp,
        modules,
        new_target.as_ref().unwrap_or(&Value::undefined()),
        true,
    )?;
    let instance = js_runtime::object::ObjectData::new_handle();
    {
        let mut object = instance.borrow_mut();
        object.class = "AsyncDisposableStack";
        object.proto = prototype;
        object.set_async_disposable_stack(Some(js_runtime::object::DisposableStackData::default()));
    }
    Ok(NativeResult::Value(Value::object(instance)))
}

pub fn disposable_stack_use(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    async_family: bool,
) -> Result<NativeResult, InterpError> {
    let mut data = require_pending_stack(this, async_family)?;
    let value = args.into_iter().next().unwrap_or_else(Value::undefined);
    // Spec `use` step 4 appends a record UNCONDITIONALLY — even a nullish
    // value gets a record with an empty method (so `await using x = null`
    // still forces an `Await(undefined)` in the async dispose loop).
    let method = if value.is_nullish() {
        None
    } else if async_family {
        // AsyncDisposableStack.use reads @@asyncDispose first, then falls
        // back to @@dispose wrapped in SYNC_DISPOSE_FALLBACK (so the async
        // loop calls it WITHOUT awaiting).
        let async_dispose = Value::symbol(js_runtime::value::JsSymbol::async_dispose());
        Some(
            match interp.get_property_value(modules, &value, &async_dispose, &value) {
                Ok(m) if !m.is_nullish() => {
                    if !interp.is_callable_value(&m)? {
                        return Err(InterpError::Throw(type_error_value(
                            "value's @@asyncDispose is not callable",
                        )));
                    }
                    m
                }
                _ => {
                    let dispose = Value::symbol(js_runtime::value::JsSymbol::dispose());
                    let method = get_dispose_method(interp, modules, &value, &dispose)?;
                    let mut wrapper = JsFunction::new("", 0, 0);
                    wrapper.native = Some(id::SYNC_DISPOSE_FALLBACK);
                    wrapper.bound_args = vec![method];
                    let function_proto = interp.function_prototype();
                    {
                        let mut object = wrapper.object.borrow_mut();
                        object.proto = function_proto.or(object.proto.clone());
                    }
                    Value::function(wrapper)
                }
            },
        )
    } else {
        let dispose = Value::symbol(js_runtime::value::JsSymbol::dispose());
        Some(get_dispose_method(interp, modules, &value, &dispose)?)
    };
    data.resources
        .push(js_runtime::value::DisposableResourceRecord {
            resource: value.clone(),
            method,
            kind: if async_family {
                js_runtime::value::DisposeKind::Async
            } else {
                js_runtime::value::DisposeKind::Sync
            },
        });
    let obj = crate::interp::obj_as_object(this).expect("use receiver");
    let mut obj = obj.borrow_mut();
    if async_family {
        obj.set_async_disposable_stack(Some(data));
    } else {
        obj.set_disposable_stack(Some(data));
    }
    Ok(NativeResult::Value(value))
}

pub fn disposable_stack_adopt(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    async_family: bool,
) -> Result<NativeResult, InterpError> {
    let mut data = require_pending_stack(this, async_family)?;
    let mut iter = args.into_iter();
    let value = iter.next().unwrap_or_else(Value::undefined);
    let on_dispose = iter.next().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&on_dispose)? {
        return Err(InterpError::Throw(type_error_value(
            "onDispose must be callable",
        )));
    }
    let mut closure = JsFunction::new("", 0, 0);
    closure.native = Some(id::DISPOSABLE_STACK_ADOPT_DISPOSE);
    closure.bound_args = vec![value.clone(), on_dispose.clone()];
    if let Some(proto) = interp.function_prototype() {
        closure.object.borrow_mut().proto = Some(proto);
    }
    data.resources
        .push(js_runtime::value::DisposableResourceRecord {
            resource: value.clone(),
            method: Some(Value::function(closure)),
            kind: if async_family {
                js_runtime::value::DisposeKind::Async
            } else {
                js_runtime::value::DisposeKind::Sync
            },
        });
    let obj = crate::interp::obj_as_object(this).expect("adopt receiver");
    let mut obj = obj.borrow_mut();
    if async_family {
        obj.set_async_disposable_stack(Some(data));
    } else {
        obj.set_disposable_stack(Some(data));
    }
    Ok(NativeResult::Value(value))
}

pub fn disposable_stack_defer(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    async_family: bool,
) -> Result<NativeResult, InterpError> {
    let mut data = require_pending_stack(this, async_family)?;
    let on_dispose = args.into_iter().next().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&on_dispose)? {
        return Err(InterpError::Throw(type_error_value(
            "onDispose must be callable",
        )));
    }
    // `defer` records the callback as the METHOD on a `resource: undefined`
    // record; the dispose loop calls it with `this = undefined`.
    data.resources
        .push(js_runtime::value::DisposableResourceRecord {
            resource: Value::undefined(),
            method: Some(on_dispose),
            kind: if async_family {
                js_runtime::value::DisposeKind::Async
            } else {
                js_runtime::value::DisposeKind::Sync
            },
        });
    let obj = crate::interp::obj_as_object(this).expect("defer receiver");
    let mut obj = obj.borrow_mut();
    if async_family {
        obj.set_async_disposable_stack(Some(data));
    } else {
        obj.set_disposable_stack(Some(data));
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn disposable_stack_move(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    async_family: bool,
) -> Result<NativeResult, InterpError> {
    let data = require_pending_stack(this, async_family)?;
    // A fresh plain %DisposableStack% (never subclassed) receives the source's
    // resources; the source transitions to Disposed.
    let prototype = interp.function_realm_disposable_stack_prototype(this, async_family)?;
    let instance = js_runtime::object::ObjectData::new_handle();
    {
        let mut obj = instance.borrow_mut();
        obj.class = if async_family {
            "AsyncDisposableStack"
        } else {
            "DisposableStack"
        };
        obj.proto = prototype;
        let resources = std::mem::take(&mut data.clone().resources);
        if async_family {
            obj.set_async_disposable_stack(Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Pending,
                resources,
            }));
        } else {
            obj.set_disposable_stack(Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Pending,
                resources,
            }));
        }
    }
    let instance = Value::object(instance);
    // Mark the source disposed and clear its resources.
    {
        let mut obj = crate::interp::obj_as_object(this)
            .expect("move source receiver")
            .borrow_mut();
        if async_family {
            obj.set_async_disposable_stack(Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            }));
        } else {
            obj.set_disposable_stack(Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            }));
        }
    }
    Ok(NativeResult::Value(instance))
}

/// The shared synchronous LIFO disposal core. Pops records from `resources`,
/// calling each `method` with `this = resource` (a nullish resource calls the
/// method with `undefined`). Errors aggregate into a `%SuppressedError%` chain
/// (newest error = `.error`, prior = `.suppressed`); a single error is thrown
/// unwrapped. Returns the aggregated error, or `None` on clean disposal.
pub fn dispose_resources_sync(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    mut resources: Vec<js_runtime::value::DisposableResourceRecord>,
) -> Result<Option<Value>, InterpError> {
    let mut accumulated: Option<Value> = None;
    while let Some(record) = resources.pop() {
        let Some(method) = record.method else {
            continue;
        };
        let this = if record.resource.is_nullish() {
            Value::undefined()
        } else {
            record.resource.clone()
        };
        let result = interp.call_value(modules, method, Vec::new(), this);
        match result {
            Ok(_) => {}
            Err(InterpError::Throw(v)) => {
                accumulated = Some(match accumulated.take() {
                    Some(prev) => make_suppressed_error(v, prev),
                    None => v,
                });
            }
            Err(other) => return Err(other),
        }
    }
    Ok(accumulated)
}

pub fn disposable_stack_dispose(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    async_family: bool,
) -> Result<NativeResult, InterpError> {
    // RequireInternalSlot brand check (TypeError for non-stack receivers), then
    // step 3: an already-disposed stack is a no-op returning undefined.
    let data = disposable_stack_data(this, async_family)?;
    if data.state == js_runtime::object::DisposableState::Disposed {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    // Mark disposed immediately so re-entrant use / move throws.
    let obj = crate::interp::obj_as_object(this).expect("dispose receiver");
    {
        let mut obj = obj.borrow_mut();
        if async_family {
            obj.set_async_disposable_stack(Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            }));
        } else {
            obj.set_disposable_stack(Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            }));
        }
    }
    let resources = data.resources;
    if let Some(error) = dispose_resources_sync(interp, modules, resources)? {
        return Err(InterpError::Throw(error));
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn disposable_stack_disposed_get(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    async_family: bool,
) -> Result<NativeResult, InterpError> {
    let data = disposable_stack_data(this, async_family)?;
    Ok(NativeResult::Value(Value::boolean(
        data.state == js_runtime::object::DisposableState::Disposed,
    )))
}

pub fn disposable_stack_adopt_dispose(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    _args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let mut iter = function.bound_args.iter().cloned();
    let value = iter.next().unwrap_or_else(Value::undefined);
    let on_dispose = iter.next().unwrap_or_else(Value::undefined);
    interp.call_value(modules, on_dispose, vec![value], Value::undefined())?;
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn install_disposable_stack_intrinsics(realm: &mut js_runtime::realm::Realm) {
    use id::*;

    // %DisposableStackPrototype%: ordinary object, proto %ObjectPrototype%.
    let disposable_stack_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = disposable_stack_proto.borrow_mut();
        prototype.class = "DisposableStack";
        prototype.proto = realm.object_proto.clone().map(Value::object);
        let method_attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        for (name, native, length) in [
            ("use", DISPOSABLE_STACK_USE, 1),
            ("adopt", DISPOSABLE_STACK_ADOPT, 2),
            ("defer", DISPOSABLE_STACK_DEFER, 1),
            ("move", DISPOSABLE_STACK_MOVE, 0),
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
        // `dispose` and `[Symbol.dispose]` are the SAME function object
        // (spec: "The initial value of the @@dispose property is the same
        // function object as the initial value of the dispose property").
        let dispose_fn = native_fn_with_length("dispose", DISPOSABLE_STACK_DISPOSE, 0);
        if let Some(function) = dispose_fn.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        prototype.insert_string_property(
            "dispose".into(),
            PropertyDescriptor::Data {
                value: dispose_fn.clone(),
                attr: method_attr,
            },
        );
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::dispose().id,
            PropertyDescriptor::Data {
                value: dispose_fn,
                attr: method_attr,
            },
        );
        // `disposed` own accessor; getter's name must be "get disposed".
        let getter = native_fn_with_length("get disposed", DISPOSABLE_STACK_DISPOSED_GET, 0);
        if let Some(function) = getter.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        prototype.insert_string_property(
            "disposed".into(),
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
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("DisposableStack"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    // DisposableStack constructor + `.prototype` wiring.
    let ctor = native_fn("DisposableStack", DISPOSABLE_STACK_CTOR);
    if let Some(function) = ctor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(disposable_stack_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        function.object.borrow_mut().proto = realm.function_proto.clone();
    }
    disposable_stack_proto.borrow_mut().insert_string_property(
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
    realm.globals.insert("DisposableStack".into(), ctor);
    realm.disposable_stack_proto = Some(disposable_stack_proto);

    // %AsyncDisposableStackPrototype%.
    let async_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = async_proto.borrow_mut();
        prototype.class = "AsyncDisposableStack";
        prototype.proto = realm.object_proto.clone().map(Value::object);
        let method_attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        for (name, native, length) in [
            ("use", ASYNC_DISPOSABLE_STACK_USE, 1),
            ("adopt", ASYNC_DISPOSABLE_STACK_ADOPT, 2),
            ("defer", ASYNC_DISPOSABLE_STACK_DEFER, 1),
            ("move", ASYNC_DISPOSABLE_STACK_MOVE, 0),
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
        // `disposeAsync` and `[Symbol.asyncDispose]` are the SAME function
        // object (mirrors the DisposableStack rule).
        let dispose_async =
            native_fn_with_length("disposeAsync", ASYNC_DISPOSABLE_STACK_DISPOSE_ASYNC, 0);
        if let Some(function) = dispose_async.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        prototype.insert_string_property(
            "disposeAsync".into(),
            PropertyDescriptor::Data {
                value: dispose_async.clone(),
                attr: method_attr,
            },
        );
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::async_dispose().id,
            PropertyDescriptor::Data {
                value: dispose_async,
                attr: method_attr,
            },
        );
        let getter = native_fn_with_length("get disposed", ASYNC_DISPOSABLE_STACK_DISPOSED_GET, 0);
        if let Some(function) = getter.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        prototype.insert_string_property(
            "disposed".into(),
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
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("AsyncDisposableStack"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let async_ctor = native_fn("AsyncDisposableStack", ASYNC_DISPOSABLE_STACK_CTOR);
    if let Some(function) = async_ctor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(async_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        function.object.borrow_mut().proto = realm.function_proto.clone();
    }
    async_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: async_ctor.clone(),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    realm
        .globals
        .insert("AsyncDisposableStack".into(), async_ctor);
    realm.async_disposable_stack_proto = Some(async_proto);
}

// ---- ShadowRealm -----------------------------------------------------------

/// AsyncDisposableStack.prototype.disposeAsync. Requires the async-stack
/// internal slot (TypeError, rejected — not a synchronous throw — when absent),
/// returns a resolved promise when already disposed, otherwise transitions to
/// Disposed synchronously and runs the LIFO disposal loop, settling the
/// returned promise with `undefined` on clean disposal or with the aggregated
/// `%SuppressedError%` (or single error) on failure.
pub fn async_disposable_stack_dispose_async(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    _args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // Receivers without the slot (including non-objects) reject the promise.
    let data = match crate::interp::obj_as_object(this)
        .map(|o| o.borrow().async_disposable_stack().cloned())
    {
        Some(Some(data)) => data,
        _ => {
            return Ok(NativeResult::Value(promise_rejected(
                interp,
                type_error_value(
                    "AsyncDisposableStack.prototype.disposeAsync receiver is not a valid AsyncDisposableStack",
                ),
            )))
        }
    };
    if data.state == js_runtime::object::DisposableState::Disposed {
        return Ok(NativeResult::Value(promise_resolved(
            interp,
            modules,
            Value::undefined(),
        )?));
    }
    // Mark disposed synchronously (per spec) so re-entrant calls resolve.
    crate::interp::obj_as_object(this)
        .expect("valid async stack receiver")
        .borrow_mut()
        .set_async_disposable_stack(Some(js_runtime::object::DisposableStackData {
        state: js_runtime::object::DisposableState::Disposed,
        resources: Vec::new(),
    }));
    let resources = data.resources;
    // Run the LIFO loop. Each async disposer's result is awaited: a rejected
    // promise (or synchronous throw) aggregates into the `%SuppressedError%`
    // chain while later records still dispose.
    let mut accumulated: Option<Value> = None;
    // DisposeResources needsAwait/hasAwaited (spec §DisposeResources): an async
    // record with an empty method (nullish `await using` value) sets needsAwait;
    // a real Await sets hasAwaited. When only empty records were seen, a single
    // trailing `Await(undefined)` forces a microtask before the result promise
    // settles.
    let mut needs_await = false;
    let mut has_awaited = false;
    for record in resources.into_iter().rev() {
        let this = if record.resource.is_nullish() {
            Value::undefined()
        } else {
            record.resource.clone()
        };
        // Dispose the record. An async record whose method is missing (an
        // `await using x = null`) still awaits `undefined` — handled below.
        let result = match &record.method {
            Some(method) => {
                if matches!(record.kind, js_runtime::value::DisposeKind::Async) {
                    has_awaited = true;
                }
                match interp.call_value(modules, method.clone(), Vec::new(), this) {
                    Ok(value) => value,
                    Err(InterpError::Throw(v)) => {
                        accumulated = Some(match accumulated.take() {
                            Some(prev) => make_suppressed_error(v, prev),
                            None => v,
                        });
                        continue;
                    }
                    Err(other) => return Err(other),
                }
            }
            None => {
                if matches!(record.kind, js_runtime::value::DisposeKind::Async) {
                    needs_await = true;
                }
                Value::undefined()
            }
        };
        // Await the disposer result: an already-rejected promise seeds the
        // aggregation chain (its reason is used as-is; spec Dispose step 3a
        // Await propagates the rejection).
        if matches!(record.kind, js_runtime::value::DisposeKind::Async) {
            if let Some(AwaitedPromise::Rejected(reason)) = promise_result(&result) {
                accumulated = Some(match accumulated.take() {
                    Some(prev) => make_suppressed_error(reason, prev),
                    None => reason,
                });
            }
        }
    }
    // spec DisposeResources step 4: needsAwait && !hasAwaited → Await(undefined).
    // Settle a pending capability promise one microtask later so `.then`
    // callbacks observe the awaited turn.
    if needs_await && !has_awaited {
        let ctor = interp
            .promise_constructor()
            .ok_or_else(|| InterpError::Internal("missing Promise constructor".into()))?;
        let (promise, _resolve, _reject) = new_promise_capability(interp, modules, &ctor)?;
        let result = crate::interp::obj_as_object(&promise)
            .expect("capability promise is an object")
            .clone();
        let reaction = PromiseReaction {
            on_fulfilled: None,
            on_rejected: None,
            result,
            continuation: None,
            capability: None,
            promise_all: None,
            promise_all_settled: None,
            promise_any: None,
        };
        let (argument, rejected) = match accumulated {
            None => (Value::undefined(), false),
            Some(error) => (error, true),
        };
        interp.enqueue_promise_job(crate::interp::PromiseJob::Reaction {
            reaction,
            argument,
            rejected,
        });
        return Ok(NativeResult::Value(promise));
    }
    match accumulated {
        None => Ok(NativeResult::Value(promise_resolved(
            interp,
            modules,
            Value::undefined(),
        )?)),
        Some(error) => Ok(NativeResult::Value(promise_rejected(interp, error))),
    }
}
