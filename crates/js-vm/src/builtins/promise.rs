//! Promise 构造/then/组合器/capability/species（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub enum AwaitedPromise {
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

pub fn promise_object(value: &Value) -> Option<JsObject> {
    match value.data() {
        ValueData::Object(object) if object.borrow().promise_slot().is_some() => Some(object.clone()),
        _ => None,
    }
}

/// Construct a fresh Promise belonging to the CURRENT realm: its
/// `[[Prototype]]` is that realm's `%PromisePrototype%`
/// (`Interpreter::promise_prototype_value`), so `promise.constructor` and the
/// real `.then`/`.catch` methods resolve through the realm's own prototype —
/// never through per-access virtual method objects or a foreign realm.
pub fn new_promise(interp: &Interpreter) -> JsObject {
    let promise = js_runtime::object::ObjectData::promise();
    {
        let mut object = promise.borrow_mut();
        object.proto = Some(interp.promise_prototype_value());
        object
            .constructor_chain_mut()
            .push(js_runtime::object::ConstructorIdentity {
                module_instance: None,
                code: js_runtime::code::CodeId::NULL,
                function_id: 0,
                native_id: Some(id::PROMISE_CTOR),
            });
    }
    promise
}

/// Mint the realm's PER-REALM `%PromisePrototype%` (a fresh ordinary object
/// whose `[[Prototype]]` is `%ObjectPrototype%`) and cache it on
/// `realm.promise_proto`; then wire `constructor = %Promise%` and cache the
/// realm's `%Promise%` on `realm.promise_ctor`. `PromiseResolve(%Promise%, x)`
/// performs `SameValue(Get(x, "constructor"), %Promise%)` to decide whether a
/// Promise is already the right species and can be returned as-is. PER-REALM
/// (not a thread-local): each realm owns its own prototype, so wiring realm B's
/// `%Promise%` as `constructor` never rewrites realm A's — the species check and
/// the microtask-precision contract (`await` of an already-resolved same-species
/// Promise adds no extra lookup) stay correct across realms on one thread. Runs
/// once per realm; the `constructor` property is configurable so a test may
/// redefine it (the lookup is still observable, which is the point). Idempotent.
pub fn wire_promise_constructor(realm: &mut js_runtime::Realm) {
    let Some(promise_ctor) = realm.globals.get("Promise").cloned() else {
        return;
    };
    if realm.promise_proto.is_none() {
        let proto = js_runtime::object::ObjectData::new_handle();
        proto.borrow_mut().proto = realm
            .object_proto
            .as_ref()
            .map(|h| Value::object(h.clone()));
        realm.promise_proto = Some(proto);
    }
    if let Some(proto) = realm.promise_proto.as_ref() {
        let attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        let function_proto = realm.function_proto.clone();
        let mut proto = proto.borrow_mut();
        for (name, value) in [
            ("constructor", promise_ctor.clone()),
            ("then", native_fn_with_length("then", id::PROMISE_THEN, 2)),
            ("catch", native_fn_with_length("catch", id::PROMISE_CATCH, 1)),
            (
                "finally",
                native_fn_with_length("finally", id::PROMISE_FINALLY, 1),
            ),
        ] {
            if let Some(function) = value.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            proto
                .properties
                .insert(name.to_string(), PropertyDescriptor::Data { value, attr });
        }
        // `%PromisePrototype%[@@toStringTag]` is "Promise" (§27.2.5.4): a
        // non-writable, non-enumerable, CONFIGURABLE data property. Without it
        // `Object.prototype.toString.call(promise)` would be "[object Object]"
        // — the class name on the handle is NOT a spec internal slot, so it
        // must not feed the builtin tag.
        proto.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Promise"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    // `Promise[Symbol.species]` (27.5.4.10): an accessor whose getter returns
    // the this value; set accessor undefined; { enumerable: false,
    // configurable: true }.
    {
        let species_getter =
            native_fn_with_length("get [Symbol.species]", id::SPECIES_GETTER, 0);
        if let Some(function) = species_getter.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        if let Some(constructor) = promise_ctor.as_function() {
            constructor.object.borrow_mut().insert_symbol_property(
                js_runtime::value::JsSymbol::species().id,
                js_runtime::object::PropertyDescriptor::Accessor {
                    get: Some(species_getter),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
    }
    if let Some(constructor) = promise_ctor.as_function() {
        let with_resolvers = native_fn_with_length("withResolvers", id::PROMISE_WITH_RESOLVERS, 0);
        if let Some(function) = with_resolvers.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        constructor.object.borrow_mut().insert_string_property(
            "withResolvers".into(),
            PropertyDescriptor::Data {
                value: with_resolvers,
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.promise_ctor = Some(promise_ctor);
}

/// PerformPromiseThen with an intrinsic (non-species, non-observable)
/// derived promise — for VM-internal continuations (async-from-sync, await)
/// where `Promise.prototype.then`'s observable species machinery must not
/// run on the user's behalf.
pub fn perform_promise_then_internal(
    interp: &mut Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let promise = promise_object(this).ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "Promise.prototype.then receiver is not a Promise",
        ))
    })?;
    let callable = |value: Option<&Value>| value.filter(|value| value.is_function()).cloned();
    let reaction = PromiseReaction {
        on_fulfilled: callable(args.first()),
        on_rejected: callable(args.get(1)),
        result: new_promise(interp),
        continuation: None,
        capability: None,
        promise_all: None,
        promise_all_settled: None,
        promise_any: None,
    };
    let state = {
        let mut object = promise.borrow_mut();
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
            reaction: reaction.clone(),
            argument,
            rejected,
        });
    }
    Ok(NativeResult::Value(Value::object(reaction.result)))
}

pub fn promise_pending(interp: &Interpreter) -> JsObject {
    new_promise(interp)
}

pub fn promise_rejected(interp: &Interpreter, value: Value) -> Value {
    let promise = new_promise(interp);
    promise.borrow_mut().promise_slot_mut().unwrap().state = PromiseState::Rejected(value);
    Value::object(promise)
}

// ---- DisposableStack / AsyncDisposableStack --------------------------------

pub fn promise_result(value: &Value) -> Option<AwaitedPromise> {
    let promise = promise_object(value)?;
    let state = promise.borrow().promise_slot().unwrap().state.clone();
    Some(match state {
        PromiseState::Pending => AwaitedPromise::Pending,
        PromiseState::Fulfilled(value) => AwaitedPromise::Fulfilled(value),
        PromiseState::Rejected(value) => AwaitedPromise::Rejected(value),
    })
}

pub fn settle_promise(interp: &mut Interpreter, promise: JsObject, rejected: bool, value: Value) {
    let reactions = {
        let mut object = promise.borrow_mut();
        let data = object.promise_slot_mut().expect("Promise object data");
        if !matches!(data.state, PromiseState::Pending) {
            return;
        }
        data.state = if rejected {
            PromiseState::Rejected(value.clone())
        } else {
            PromiseState::Fulfilled(value.clone())
        };
        std::mem::take(&mut data.reactions)
    };
    for reaction in reactions {
        interp.enqueue_promise_job(crate::interp::PromiseJob::Reaction {
            reaction,
            argument: value.clone(),
            rejected,
        });
    }
}

pub fn fulfill_promise(interp: &mut Interpreter, promise: JsObject, value: Value) {
    settle_promise(interp, promise, false, value);
}

pub fn reject_promise(interp: &mut Interpreter, promise: JsObject, reason: Value) {
    settle_promise(interp, promise, true, reason);
}

pub fn resolve_promise(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    promise: JsObject,
    value: Value,
) -> Result<(), InterpError> {
    if matches!(value.data(), ValueData::Object(object) if Gc::ptr_eq(object, &promise)) {
        reject_promise(
            interp,
            promise,
            type_error_value("a Promise cannot resolve to itself"),
        );
        return Ok(());
    }

    // Promise Resolve Functions step 8: `Get(resolution, "then")` is
    // observable even when the resolution is a genuine Promise — a
    // user-overwritten `then` must run through the thenable job path. The
    // intrinsic adoption fast path below applies only when `then` is still
    // `%Promise.prototype.then%`.
    let is_intrinsic_then = |value: &Value| {
        crate::interp::get_property(value, &Value::string("then"))
            .as_function()
            .and_then(|function| function.native)
            == Some(id::PROMISE_THEN)
    };
    if let Some(source) = promise_object(&value).filter(|source| is_intrinsic_then(&value)) {
        let reaction = PromiseReaction {
            on_fulfilled: None,
            on_rejected: None,
            result: promise,
            continuation: None,
            capability: None,
            promise_all: None,
            promise_all_settled: None,
            promise_any: None,
        };
        let state = {
            let mut source = source.borrow_mut();
            let data = source.promise_slot_mut().unwrap();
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
        return Ok(());
    }

    if value.is_object() {
        // Read `then` through the FULL property access path (invoking an
        // accessor getter), not the sloppy `get_property` which returns a
        // getter function raw. A thenable with a `get then()` accessor must
        // have that getter CALLED to obtain the function (ECMA-262 GetMethod).
        // A throwing `then` getter REJECTS the promise (Promise Resolve
        // Functions step 8/11) — never swallowed.
        let then = match interp.get_property_value(modules, &value, &Value::string("then"), &value)
        {
            Ok(then) => then,
            Err(InterpError::Throw(reason)) => {
                reject_promise(interp, promise, reason);
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if then.is_function() {
            interp.enqueue_promise_job(crate::interp::PromiseJob::ResolveThenable {
                promise,
                thenable: value,
                then,
            });
            return Ok(());
        }
    }

    settle_promise(interp, promise, false, value);
    let _ = modules;
    Ok(())
}

/// ECMA-262 `PromiseResolve(%Promise%, value)` (25.6.4.5.1) — the shared
/// species-aware resolve used by ordinary `await`, native async iterators, and
/// the Async-from-Sync continuation. For a Promise `value`, the spec reads
/// `value.constructor` (an OBSERVABLE Get — the microtask-precision tests count
/// it) and returns `value` as-is when it is `SameValue`-identical to `%Promise%`
/// (same species); only a different-species Promise is wrapped in a fresh
/// `%Promise%` that follows it. A non-Promise value is always wrapped. An
/// abrupt `constructor` getter propagates as the caller's `Throw` (Await throws
/// at the await site; the Async-from-Sync continuation routes it to
/// IfAbruptRejectPromise).
pub fn promise_resolved(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Value, InterpError> {
    if promise_object(&value).is_some() {
        // Step 2: IsPromise(value) → Get(value, "constructor") is observable.
        let ctor =
            interp.get_property_value(modules, &value, &Value::string("constructor"), &value)?;
        // Step 2b: SameValue(ctor, %Promise%) → return value unchanged.
        let same_species = interp
            .promise_constructor()
            .as_ref()
            .is_some_and(|promise_ctor| same_value(promise_ctor, &ctor));
        if same_species {
            return Ok(value);
        }
        // Different species: wrap in a fresh %Promise% that follows `value`
        // (NewPromiseCapability(%Promise%) + [[Resolve]](value)).
        let promise = new_promise(interp);
        resolve_promise(interp, modules, promise.clone(), value)?;
        return Ok(Value::object(promise));
    }
    let promise = new_promise(interp);
    resolve_promise(interp, modules, promise.clone(), value)?;
    Ok(Value::object(promise))
}

pub fn promise_resolve(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    // 27.5.4.7 step 2: a non-Object `this` is a TypeError before anything
    // else runs.
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Promise.resolve requires an object this",
        )));
    }
    let value = args.into_iter().next().unwrap_or_else(Value::undefined);
    // `Promise.resolve(x)` is `PromiseResolve(this, x)` (ES 27.2.4.5). With a
    // plain `%Promise%` receiver this reduces to `promise_resolved`; a custom
    // receiver (Promise.resolve.call(C, x), or a combinator calling C.resolve)
    // must construct through C so subclass side effects are observable — e.g.
    // test262 capability-resolve-throws-reject where P's executor runs twice.
    let ctor = interp.promise_constructor().clone();
    if ctor.as_ref().is_some_and(|base| same_value(base, this)) {
        return promise_resolved(interp, modules, value);
    }
    if promise_object(&value).is_some() {
        // IsPromise(value) → observable constructor lookup.
        let value_ctor =
            interp.get_property_value(modules, &value, &Value::string("constructor"), &value)?;
        if same_value(&value_ctor, this) {
            return Ok(value);
        }
    }
    let (promise, resolve, _reject) = new_promise_capability(interp, modules, this)?;
    interp.call_value(modules, resolve, vec![value], Value::undefined())?;
    Ok(promise)
}

pub fn promise_constructor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    is_construct: bool,
) -> Result<NativeResult, InterpError> {
    // 27.5.3.1 step 1: NewTarget undefined (a plain call, or `Promise.call`)
    // is a TypeError — even when `this` happens to be an object.
    if !is_construct {
        return Err(InterpError::Throw(type_error_value(
            "Promise constructor requires new",
        )));
    }
    // Step 2 runs BEFORE OrdinaryCreateFromConstructor: a non-callable
    // executor is a TypeError without ever reading NewTarget.prototype.
    let executor = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&executor)? {
        return Err(InterpError::Throw(type_error_value(
            "Promise executor is not callable",
        )));
    }
    let Some(object) = (match this.data() {
        ValueData::Object(object) => Some(object.clone()),
        _ => None,
    }) else {
        return Err(InterpError::Throw(type_error_value(
            "Promise constructor requires new",
        )));
    };
    {
        let mut object_data = object.borrow_mut();
        object_data.class = "Promise";
        object_data.set_promise(Some(PromiseData {
            state: PromiseState::Pending,
            reactions: Vec::new(),
        }));
    }
    let (fulfill, reject) = resolving_functions(interp, &object);
    if let Err(error) = interp.call_value(
        modules,
        executor,
        vec![fulfill, reject.clone()],
        Value::undefined(),
    ) {
        match error {
            // 27.5.3.1 step 11: reject *through the resolving function* — an
            // already-used pair makes this a no-op (exception after resolve).
            InterpError::Throw(reason) => {
                interp.call_value(modules, reject, vec![reason], Value::undefined())?;
            }
            error => return Err(error),
        }
    }
    Ok(NativeResult::Value(Value::object(object)))
}

/// SpeciesConstructor (7.3.8) with an observable `constructor` /
/// `[@@species]` lookup pair. A nullish species selects the default
/// constructor; a non-constructor species is a TypeError.
pub fn species_constructor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    object: &Value,
    default_constructor: &Value,
) -> Result<Value, InterpError> {
    let constructor =
        interp.get_property_value(modules, object, &Value::string("constructor"), object)?;
    if constructor.is_undefined() {
        return Ok(default_constructor.clone());
    }
    let species = interp.get_property_value(
        modules,
        &constructor,
        &Value::symbol(js_runtime::value::JsSymbol::species()),
        &constructor,
    )?;
    if species.is_nullish() {
        return Ok(default_constructor.clone());
    }
    let is_constructor = species
        .as_function()
        .is_some_and(|function| function.is_constructor);
    if !is_constructor {
        return Err(InterpError::Throw(type_error_value(
            "constructor Symbol.species is not a constructor",
        )));
    }
    Ok(species)
}

pub fn promise_then(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let promise = promise_object(this).ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "Promise.prototype.then receiver is not a Promise",
        ))
    })?;
    let callable = |value: Option<&Value>| value.filter(|value| value.is_function()).cloned();
    // then (27.5.5.4): SpeciesConstructor + NewPromiseCapability +
    // PerformPromiseThen. The reaction settles through the capability's
    // user-callable resolve/reject so a custom species constructor is
    // observable (executor double-call, resolve/reject invocation).
    let default_ctor = interp.promise_constructor().unwrap_or_else(|| this.clone());
    let ctor = species_constructor(interp, modules, this, &default_ctor)?;
    let (result, resolve, reject) = new_promise_capability(interp, modules, &ctor)?;
    let Some(result_handle) = crate::interp::obj_as_object(&result).cloned() else {
        return Err(InterpError::Throw(type_error_value(
            "Promise capability promise is not an object",
        )));
    };
    let reaction = PromiseReaction {
        on_fulfilled: callable(args.first()),
        on_rejected: callable(args.get(1)),
        result: result_handle,
        continuation: None,
        capability: Some(js_runtime::object::PromiseCapability {
            promise: crate::interp::obj_as_object(&result)
                .expect("checked above")
                .clone(),
            resolve,
            reject,
        }),
        promise_all: None,
        promise_all_settled: None,
        promise_any: None,
    };
    let state = {
        let mut object = promise.borrow_mut();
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
            reaction: reaction.clone(),
            argument,
            rejected,
        });
    }
    Ok(NativeResult::Value(Value::object(reaction.result)))
}

/// NewPromiseCapability(C), exposed by `Promise.withResolvers`. The executor
/// writes its two arguments into an otherwise ordinary result object, while
/// `Construct(C, « executor »)` supplies the actual promise (including for a
/// Promise subclass).
pub fn new_promise_capability(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    constructor: &Value,
) -> Result<(Value, Value, Value), InterpError> {
    let capability = js_runtime::object::ObjectData::new_handle();
    capability.borrow_mut().proto = interp.object_prototype();

    let mut executor = JsFunction::new("", 0, 2);
    executor.native = Some(id::PROMISE_CAPABILITY_EXECUTOR);
    executor.bound_object = Some(capability.clone());
    executor.object.borrow_mut().proto = interp.function_prototype();
    executor
        .object
        .borrow_mut()
        .remove_string_property("prototype");
    let executor = Value::function(executor);
    let promise = interp.construct_value(
        modules,
        constructor.clone(),
        vec![executor],
        constructor.clone(),
    )?;

    let (resolve, reject) = {
        let capability = capability.borrow();
        let read = |name: &str| match capability.properties.get(name) {
            Some(PropertyDescriptor::Data { value, .. }) => Some(value.clone()),
            _ => None,
        };
        (read("resolve"), read("reject"))
    };
    let (Some(resolve), Some(reject)) = (resolve, reject) else {
        return Err(InterpError::Throw(type_error_value(
            "Promise capability executor was not called",
        )));
    };
    if !interp.is_callable_value(&resolve)? || !interp.is_callable_value(&reject)? {
        return Err(InterpError::Throw(type_error_value(
            "Promise capability resolve and reject must be callable",
        )));
    }
    Ok((promise, resolve, reject))
}

pub fn promise_with_resolvers(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    constructor: &Value,
) -> Result<Value, InterpError> {
    let (promise, resolve, reject) = new_promise_capability(interp, modules, constructor)?;
    let capability = js_runtime::object::ObjectData::new_handle();
    capability.borrow_mut().proto = interp.object_prototype();
    capability
        .borrow_mut()
        .insert_string_property("resolve".into(), PropertyDescriptor::data(resolve));
    capability
        .borrow_mut()
        .insert_string_property("reject".into(), PropertyDescriptor::data(reject));
    capability
        .borrow_mut()
        .insert_string_property("promise".into(), PropertyDescriptor::data(promise));
    Ok(Value::object(capability))
}

pub fn promise_all_resolve_element(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let element = function.promise_all_resolve.clone().ok_or_else(|| {
        InterpError::Internal("Promise.all resolve element lost its state".into())
    })?;
    let completed = {
        let mut state = element.state.borrow_mut();
        if state.already_called[element.index] {
            None
        } else {
            state.already_called[element.index] = true;
            state.values[element.index] = args.into_iter().next().unwrap_or_else(Value::undefined);
            state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                InterpError::Internal("Promise.all remaining count underflowed".into())
            })?;
            (state.remaining == 0).then(|| (state.resolve.clone(), state.values.clone()))
        }
    };
    if let Some((resolve, values)) = completed {
        let array = make_array(values, interp.array_prototype());
        interp.call_value(modules, resolve, vec![array], Value::undefined())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// Build the `{status, value|reason}` record a Promise.allSettled element writes
/// into the shared values list (spec: Promise.allSettled Resolve/Reject Element
/// Functions steps 9-12). `status` is "fulfilled" (value) or "rejected"
/// (reason); each property is a CreateDataProperty (writable/enumerable/
/// configurable all true), matching the ordinary data property.
pub fn make_settled_record(interp: &Interpreter, status: &str, value: Value) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    object.borrow_mut().proto = interp.object_prototype();
    object.borrow_mut().insert_string_property(
        "status".into(),
        js_runtime::object::PropertyDescriptor::data(Value::string(status)),
    );
    object.borrow_mut().insert_string_property(
        if status == "fulfilled" {
            "value"
        } else {
            "reason"
        }
        .into(),
        js_runtime::object::PropertyDescriptor::data(value),
    );
    Value::object(object)
}

/// The `Promise.allSettled` RESOLVE element function. Writes
/// `{status:"fulfilled", value:x}` into `values[index]` and settles the result
/// array once all elements are settled. Guarded by [[AlreadyCalled]].
pub fn promise_all_settled_resolve_element(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let element = function.promise_all_settled.clone().ok_or_else(|| {
        InterpError::Internal("Promise.allSettled resolve element lost its state".into())
    })?;
    let completed = {
        let mut state = element.state.borrow_mut();
        if state.already_called[element.index] {
            None
        } else {
            state.already_called[element.index] = true;
            let value = args.into_iter().next().unwrap_or_else(Value::undefined);
            state.values[element.index] = make_settled_record(interp, "fulfilled", value);
            state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                InterpError::Internal("Promise.allSettled remaining count underflowed".into())
            })?;
            (state.remaining == 0).then(|| (state.resolve.clone(), state.values.clone()))
        }
    };
    if let Some((resolve, values)) = completed {
        let array = make_array(values, interp.array_prototype());
        interp.call_value(modules, resolve, vec![array], Value::undefined())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// The `Promise.allSettled` REJECT element function. Writes
/// `{status:"rejected", reason:x}` into `values[index]` and settles the result
/// array once all elements are settled. allSettled NEVER rejects early.
pub fn promise_all_settled_reject_element(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let element = function.promise_all_settled.clone().ok_or_else(|| {
        InterpError::Internal("Promise.allSettled reject element lost its state".into())
    })?;
    let completed = {
        let mut state = element.state.borrow_mut();
        if state.already_called[element.index] {
            None
        } else {
            state.already_called[element.index] = true;
            let reason = args.into_iter().next().unwrap_or_else(Value::undefined);
            state.values[element.index] = make_settled_record(interp, "rejected", reason);
            state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                InterpError::Internal("Promise.allSettled remaining count underflowed".into())
            })?;
            (state.remaining == 0).then(|| (state.resolve.clone(), state.values.clone()))
        }
    };
    if let Some((resolve, values)) = completed {
        let array = make_array(values, interp.array_prototype());
        interp.call_value(modules, resolve, vec![array], Value::undefined())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// CreateKeyedPromiseCombinatorResultObject: a **null-prototype** object with
/// one own data property per entry, in the original OwnPropertyKeys order.
pub fn make_keyed_result_object(entries: Vec<(Value, Value)>) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    // OrdinaryObjectCreate(null): proto stays `None`.
    for (key, value) in entries {
        match key.data() {
            ValueData::Symbol(symbol) => {
                object.borrow_mut().insert_symbol_property(
                    symbol.id,
                    PropertyDescriptor::data(value),
                );
            }
            ValueData::String(name) => {
                object.borrow_mut().insert_string_property(
                    name.to_string(),
                    PropertyDescriptor::data(value),
                );
            }
            _ => {}
        }
    }
    Value::object(object)
}

/// The shared `Promise.allKeyed`/`allSettledKeyed` element function (spec:
/// PerformPromiseAllKeyed onFulfilled/onRejected). The onFulfilled element
/// writes the value (or a fulfilled `{status,value}` record in the settled
/// variant); the onRejected element — only minted by the settled variant —
/// writes a rejected `{status,reason}` record. allKeyed passes the capability
/// reject directly as onRejected instead. Both elements share one
/// [[AlreadyCalled]] guard per index.
pub fn promise_all_keyed_element(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let element = function.promise_all_keyed.clone().ok_or_else(|| {
        InterpError::Internal("Promise.allKeyed element lost its state".into())
    })?;
    let rejected = element.rejected;
    let completed = {
        let mut state = element.state.borrow_mut();
        if state.already_called[element.index] {
            None
        } else {
            state.already_called[element.index] = true;
            let value = args.into_iter().next().unwrap_or_else(Value::undefined);
            state.values[element.index] = match (state.settled_variant, rejected) {
                (false, _) => value,
                (true, false) => make_settled_record(interp, "fulfilled", value),
                (true, true) => make_settled_record(interp, "rejected", value),
            };
            state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                InterpError::Internal("Promise.allKeyed remaining count underflowed".into())
            })?;
            if state.remaining == 0 {
                let entries = state
                    .keys
                    .iter()
                    .cloned()
                    .zip(state.values.iter().cloned())
                    .collect();
                Some((state.resolve.clone(), entries))
            } else {
                None
            }
        }
    };
    if let Some((resolve, entries)) = completed {
        let result = make_keyed_result_object(entries);
        interp.call_value(modules, resolve, vec![result], Value::undefined())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// The `Promise.any` RESOLVE element function (spec
/// CreatePromiseAnyResolveElementFunction). The first fulfillment invokes the
/// capability resolve with the fulfilled value; because the result promise is
/// not yet settled this wins. If the (possibly user-supplied) capability resolve
/// throws, the abrupt completion is forwarded to the capability reject — so a
/// throwing custom resolve still rejects the result promise (test262
/// capability-resolve-throws-reject). Guarded by [[AlreadyCalled]]; a
/// rejection never routes here (its handler is the reject element).
pub fn promise_any_resolve_element(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let element = function.promise_any.clone().ok_or_else(|| {
        InterpError::Internal("Promise.any resolve element lost its state".into())
    })?;
    // The resolve element has NO [[AlreadyCalled]] guard: each invocation calls
    // the capability resolve, so a thenable whose resolve fires multiple times
    // re-invokes the executor's resolve (the real promise's own
    // [[AlreadyResolved]] dedups; a custom constructor observes every call).
    let (resolve, reject) = {
        let state = element.state.borrow();
        (state.resolve.clone(), state.reject.clone())
    };
    let value = args.into_iter().next().unwrap_or_else(Value::undefined);
    if let Err(InterpError::Throw(reason)) =
        interp.call_value(modules, resolve, vec![value], Value::undefined())
    {
        let _ = interp.call_value(modules, reject, vec![reason], Value::undefined());
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// The `Promise.any` REJECT element function. Accumulates the rejection reason
/// into `errors[index]`; when all elements have rejected (remaining == 0),
/// rejects the result promise with a fresh AggregateError. Guarded by
/// [[AlreadyCalled]]. A fulfillment never routes here (its handler is the
/// resolve element).
pub fn promise_any_reject_element(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let element = function
        .promise_any
        .clone()
        .ok_or_else(|| InterpError::Internal("Promise.any reject element lost its state".into()))?;
    let completed = {
        let mut state = element.state.borrow_mut();
        if state.already_called[element.index] {
            None
        } else {
            state.already_called[element.index] = true;
            let reason = args.into_iter().next().unwrap_or_else(Value::undefined);
            state.errors[element.index] = reason;
            state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                InterpError::Internal("Promise.any remaining count underflowed".into())
            })?;
            (state.remaining == 0).then(|| (state.reject.clone(), state.errors.clone()))
        }
    };
    if let Some((reject, errors)) = completed {
        let array = make_array(errors, interp.array_prototype());
        let aggregate_error = aggregate_error_create(
            interp,
            modules,
            &[array],
            active_error_prototype("AggregateError"),
        )?;
        interp.call_value(modules, reject, vec![aggregate_error], Value::undefined())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn promise_capability_executor(
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let capability = function.bound_object.clone().ok_or_else(|| {
        InterpError::Internal("Promise capability executor lost its record".into())
    })?;
    let mut capability = capability.borrow_mut();
    // GetCapabilitiesExecutor steps 3–4: only a NON-undefined stored resolve or
    // reject triggers the "already called" TypeError. `executor()` and
    // `executor(undefined, undefined)` are legal and simply overwrite the
    // capability slots (test262 capability-executor-called-twice).
    let read = |name: &str| match capability.properties.get(name) {
        Some(PropertyDescriptor::Data { value, .. }) => Some(value.clone()),
        _ => None,
    };
    let already_called = matches!(read("resolve"), Some(value) if !value.is_undefined())
        || matches!(read("reject"), Some(value) if !value.is_undefined());
    if already_called {
        return Err(InterpError::Throw(type_error_value(
            "Promise capability executor was called more than once",
        )));
    }
    let mut args = args.into_iter();
    capability.insert_string_property(
        "resolve".into(),
        PropertyDescriptor::data(args.next().unwrap_or_else(Value::undefined)),
    );
    capability.insert_string_property(
        "reject".into(),
        PropertyDescriptor::data(args.next().unwrap_or_else(Value::undefined)),
    );
    Ok(NativeResult::Value(Value::undefined()))
}

/// finally (27.5.5.3): `this` must be an Object; ctor =
/// SpeciesConstructor(this, %Promise%); a non-callable onFinally passes
/// through directly; the final `Invoke(promise, "then", ...)` is observable.
pub fn promise_finally(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Promise.prototype.finally receiver is not an object",
        )));
    }
    let on_finally = args.into_iter().next().unwrap_or_else(Value::undefined);
    let default_ctor = interp.promise_constructor().unwrap_or_else(|| this.clone());
    let ctor = species_constructor(interp, modules, this, &default_ctor)?;
    let (then_finally, catch_finally) = if on_finally.is_function() {
        let make = |rejected: bool| {
            let mut function = JsFunction::new("", 0, 1);
            function.native = Some(id::PROMISE_FINALLY_HANDLER);
            function
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            function.bound_args = vec![on_finally.clone(), ctor.clone(), Value::boolean(rejected)];
            Value::function(function)
        };
        (make(false), make(true))
    } else {
        (on_finally.clone(), on_finally)
    };
    // Invoke(promise, "then", « thenFinally, catchFinally »).
    let then = interp.get_property_value(modules, this, &Value::string("then"), this)?;
    if !then.is_function() {
        return Err(InterpError::Throw(type_error_value(
            "Promise.prototype.finally requires a callable then",
        )));
    }
    let result = interp.call_value(
        modules,
        then,
        vec![then_finally, catch_finally],
        this.clone(),
    )?;
    Ok(NativeResult::Value(result))
}

pub fn promise_finally_handler(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let on_finally = function
        .bound_args
        .first()
        .cloned()
        .ok_or_else(|| InterpError::Internal("Promise finally handler lost its callback".into()))?;
    let ctor = function
        .bound_args
        .get(1)
        .cloned()
        .unwrap_or_else(|| interp.promise_constructor().unwrap_or(Value::undefined()));
    let rejected = function
        .bound_args
        .get(2)
        .is_some_and(|value| value.to_boolean());
    // Native invocation prepends `bound_args` to the dynamic argument list;
    // the Promise reaction's original value/reason follows that prefix.
    let original = args
        .get(function.bound_args.len())
        .cloned()
        .unwrap_or_else(Value::undefined);
    let callback_result = interp.call_value(modules, on_finally, Vec::new(), Value::undefined())?;
    // p = PromiseResolve(ctor, result) — the observable constructor identity
    // path, not the intrinsic fast path.
    let p = promise_resolve_observable(interp, modules, &ctor, callback_result)?;

    let mut pass = JsFunction::new("", 0, 0);
    pass.native = Some(id::PROMISE_FINALLY_VALUE);
    pass.object.borrow_mut().remove_string_property("prototype");
    pass.bound_args = vec![original, Value::boolean(rejected)];
    // Invoke(p, "then", « thunk »).
    let then = interp.get_property_value(modules, &p, &Value::string("then"), &p)?;
    if !then.is_function() {
        return Err(InterpError::Throw(type_error_value(
            "Promise.prototype.finally requires a callable then",
        )));
    }
    let result = interp.call_value(modules, then, vec![Value::function(pass)], p)?;
    Ok(NativeResult::Value(result))
}

/// PromiseResolve (27.5.4.7.1) with the observable `Get(resolution,
/// "constructor")` identity check.
pub fn promise_resolve_observable(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    ctor: &Value,
    resolution: Value,
) -> Result<Value, InterpError> {
    if promise_object(&resolution).is_some() {
        let resolution_ctor =
            interp.get_property_value(modules, &resolution, &Value::string("constructor"), &resolution)?;
        if same_value(&resolution_ctor, ctor) {
            return Ok(resolution);
        }
    }
    let (promise, resolve, _reject) = new_promise_capability(interp, modules, ctor)?;
    interp.call_value(modules, resolve, vec![resolution], Value::undefined())?;
    Ok(promise)
}

pub fn promise_finally_value(function: &JsFunction) -> Result<NativeResult, InterpError> {
    let original = function.bound_args.first().cloned().ok_or_else(|| {
        InterpError::Internal("Promise finally value handler lost its completion".into())
    })?;
    if function
        .bound_args
        .get(1)
        .is_some_and(|value| value.to_boolean())
    {
        return Err(InterpError::Throw(original));
    }
    Ok(NativeResult::Value(original))
}

pub fn resolving_functions(
    interp: &Interpreter,
    promise: &JsObject,
) -> (Value, Value) {
    // CreateResolvingFunctions: one shared empty/used record per pair, so a
    // second invocation of either member is a silent no-op.
    let already_resolved = std::rc::Rc::new(std::cell::RefCell::new(false));
    let resolving = |id: u16| {
        // Promise resolving functions are anonymous built-ins (`name === ""`)
        // with length 1, no `prototype`, and no [[Construct]] — including
        // those exposed by Promise.withResolvers.
        let mut function = JsFunction::new("", 0, 1);
        function.native = Some(id);
        function.bound_object = Some(promise.clone());
        function.promise_resolving = Some(already_resolved.clone());
        {
            let mut object = function.object.borrow_mut();
            object.proto = interp.function_prototype();
            object.remove_string_property("prototype");
        }
        Value::function(function)
    };
    (
        resolving(id::PROMISE_RESOLVING_FULFILL),
        resolving(id::PROMISE_RESOLVING_REJECT),
    )
}



// ---- Date ---------------------------------------------------------------


pub fn register_await_reaction(
    interp: &mut Interpreter,
    promise: &Value,
    continuation: Rc<dyn js_runtime::object::AwaitContinuation>,
) -> Result<(), InterpError> {
    let promise = promise_object(promise)
        .ok_or_else(|| InterpError::Internal("await reaction target is not a Promise".into()))?;
    let reaction = PromiseReaction {
        on_fulfilled: None,
        on_rejected: None,
        result: new_promise(interp),
        continuation: Some(continuation),
        capability: None,
        promise_all: None,
        promise_all_settled: None,
        promise_any: None,
    };
    let state = {
        let mut object = promise.borrow_mut();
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
    Ok(())
}
