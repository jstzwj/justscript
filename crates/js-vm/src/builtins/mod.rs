//! Built-in instance methods (Array, String) implemented as native functions.
//!
//! Each method has a stable id; [`builtin_method_id`] resolves `(receiver, name)`
//! to an id so `GetProp` can return a bound native. The [`Builtin`] dispatcher
//! implements [`NativeFn`] and matches on the id. Callback-taking methods
//! (`map`/`filter`/`forEach`) are deferred — they need native→JS sub-dispatch.

use crate::interp::{
    array_get, array_len, make_array, make_array_with_length, obj_as_object, to_string,
    BytecodeGraph, InterpError, Interpreter, NativeFn, NativeResult,
};
use js_runtime::gc::Gc;
use js_runtime::object::{
    ArrayBufferData, Attribute, CollectionData, CollectionIteratorKind, IteratorData,
    IteratorHelperData, IteratorHelperKind, IteratorHelperState, IteratorSource, IteratorZipMode,
    JsObject, PromiseData, PromiseReaction, PromiseState, PropertyDescriptor, PropertyKey,
    TypedArrayData, TypedArrayKind, WrappedIteratorData,
};
use js_runtime::value::{JsFunction, JsString, Value, ValueData};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

mod dispatch;
mod helpers;
mod regexp;
mod uri;
mod date;
mod number_math;
mod object_reflect;
mod collections;
mod array;
mod string;
mod from_async;
mod typed_array;
mod array_buffer;
mod u8_codec;
mod iterator;
mod promise;
mod temporal;
pub use dispatch::*;
pub use regexp::*;
pub use uri::*;
pub use date::*;
pub use number_math::*;
pub use object_reflect::*;
pub use collections::*;
pub use array::*;
pub use string::*;
pub use from_async::*;
pub use typed_array::*;
pub use array_buffer::*;
pub use u8_codec::*;
pub use iterator::*;
pub use promise::*;
pub use temporal::*;
pub use helpers::*;

/// Builtin method ids (must follow the generator ids 0..=2 in `default_natives`).
pub mod id;


pub fn native_static_value(obj: &Value, name: &str) -> Option<Value> {
    let function = obj.as_function()?;
    if let Some(kind) = function.native.and_then(typed_array_kind_from_native) {
        if name == "BYTES_PER_ELEMENT" {
            return Some(Value::integer(kind.bytes_per_element() as i32));
        }
    }
    // Neither `Promise.prototype` nor `Array.prototype` is handled here: both are
    // real per-realm properties on their constructors (set in `Interpreter::new`
    // via `wire_promise_constructor` / the Array wiring), so the ordinary
    // property walk resolves them to the CURRENT realm's prototype — no
    // thread-local, so two realms on one thread never cross-contaminate.
    if function.native == Some(id::SYMBOL_FN) {
        return match name {
            "toStringTag" => Some(Value::symbol(js_runtime::value::JsSymbol::to_string_tag())),
            "iterator" => Some(Value::symbol(js_runtime::value::JsSymbol::iterator())),
            "asyncIterator" => Some(Value::symbol(js_runtime::value::JsSymbol::async_iterator())),
            "toPrimitive" => Some(Value::symbol(js_runtime::value::JsSymbol::to_primitive())),
            "unscopables" => Some(Value::symbol(js_runtime::value::JsSymbol::unscopables())),
            "dispose" => Some(Value::symbol(js_runtime::value::JsSymbol::dispose())),
            "asyncDispose" => Some(Value::symbol(js_runtime::value::JsSymbol::async_dispose())),
            "hasInstance" => Some(Value::symbol(js_runtime::value::JsSymbol::has_instance())),
            "species" => Some(Value::symbol(js_runtime::value::JsSymbol::species())),
            "isConcatSpreadable" => Some(Value::symbol(
                js_runtime::value::JsSymbol::is_concat_spreadable(),
            )),
            "match" => Some(Value::symbol(js_runtime::value::JsSymbol::r#match())),
            "matchAll" => Some(Value::symbol(js_runtime::value::JsSymbol::match_all())),
            "replace" => Some(Value::symbol(js_runtime::value::JsSymbol::replace())),
            "search" => Some(Value::symbol(js_runtime::value::JsSymbol::search())),
            "split" => Some(Value::symbol(js_runtime::value::JsSymbol::split())),
            _ => None,
        };
    }
    None
}

/// Resolve a method name on a receiver to a builtin id, if any.
pub fn builtin_method_id(this: &Value, name: &str) -> Option<u16> {
    use id::*;
    match this.data() {
        ValueData::Function(..) => Some(match name {
            "call" => FUNCTION_CALL,
            "apply" => FUNCTION_APPLY,
            "bind" => FUNCTION_BIND,
            _ => return None,
        }),
        ValueData::Symbol(_) => Some(match name {
            "toString" => SYMBOL_TO_STRING,
            "valueOf" => SYMBOL_PROTO_VALUE_OF,
            _ => return None,
        }),
        ValueData::Object(o) if o.borrow().is_exotic_array => Some(match name {
            "push" => ARR_PUSH,
            "pop" => ARR_POP,
            "shift" => ARR_SHIFT,
            "unshift" => ARR_UNSHIFT,
            "join" => ARR_JOIN,
            "toLocaleString" => ARR_TO_LOCALE_STRING,
            "slice" => ARR_SLICE,
            "concat" => ARR_CONCAT,
            "indexOf" => ARR_INDEX_OF,
            "includes" => ARR_INCLUDES,
            "reverse" => ARR_REVERSE,
            "map" => ARR_MAP,
            "filter" => ARR_FILTER,
            "forEach" => ARR_FOR_EACH,
            "reduce" => ARR_REDUCE,
            "find" => ARR_FIND,
            "some" => ARR_SOME,
            "every" => ARR_EVERY,
            "sort" => ARR_SORT,
            "flat" => ARR_FLAT,
            "fill" => ARR_FILL,
            "at" => ARR_AT,
            "copyWithin" => ARR_COPY_WITHIN,
            "findIndex" => ARR_FIND_INDEX,
            "findLast" => ARR_FIND_LAST,
            "findLastIndex" => ARR_FIND_LAST_INDEX,
            "flatMap" => ARR_FLAT_MAP,
            "toReversed" => ARR_TO_REVERSED,
            "toSorted" => ARR_TO_SORTED,
            "toSpliced" => ARR_TO_SPLICED,
            "with" => ARR_WITH,
            _ => return None,
        }),
        ValueData::Object(o) if o.borrow().class == "RegExp" => Some(match name {
            "test" => REGEX_TEST,
            "exec" => REGEX_EXEC,
            "toString" => REGEX_TO_STRING,
            _ => return None,
        }),
        ValueData::String(_) => Some(match name {
            "toString" => SYMBOL_TO_STRING,
            "valueOf" => STRING_PROTO_VALUE_OF,
            "charAt" => STR_CHAR_AT,
            "charCodeAt" => STR_CHAR_CODE_AT,
            "codePointAt" => STR_CODE_POINT_AT,
            "slice" => STR_SLICE,
            "substring" => STR_SUBSTRING,
            "indexOf" => STR_INDEX_OF,
            "includes" => STR_INCLUDES,
            "toUpperCase" => STR_UPPER,
            "toLowerCase" => STR_LOWER,
            "trim" => STR_TRIM,
            "trimStart" => STR_TRIM_START,
            "trimEnd" => STR_TRIM_END,
            "repeat" => STR_REPEAT,
            "split" => STR_SPLIT,
            "concat" => STR_CONCAT,
            "padStart" => STR_PAD_START,
            "padEnd" => STR_PAD_END,
            "startsWith" => STR_STARTS_WITH,
            "endsWith" => STR_ENDS_WITH,
            "replace" => STR_REPLACE,
            "replaceAll" => STR_REPLACE_ALL,
            "match" => STR_MATCH,
            "search" => STR_SEARCH,
            "at" => STR_AT,
            _ => return None,
        }),
        ValueData::Integer(_) | ValueData::Number(_) => Some(match name {
            "toFixed" => NUM_TO_FIXED,
            "toPrecision" => NUMBER_PROTO_TO_PRECISION,
            "toString" => NUM_TO_STRING,
            "valueOf" => NUMBER_PROTO_VALUE_OF,
            _ => return None,
        }),
        ValueData::Boolean(_) => Some(match name {
            "valueOf" => BOOLEAN_PROTO_VALUE_OF,
            "toString" => BOOLEAN_PROTO_TO_STRING,
            _ => return None,
        }),
        ValueData::BigInt(_) => Some(match name {
            "valueOf" => BIGINT_PROTO_VALUE_OF,
            "toString" => BIGINT_PROTO_TO_STRING,
            _ => return None,
        }),
        _ => None,
    }
}

/// Build the builtin dispatch table (one `Builtin` per id).
pub fn all_builtins() -> Vec<Box<dyn NativeFn>> {
    use id::*;
    let mut v: Vec<Box<dyn NativeFn>> = Vec::new();
    for bid in ARR_PUSH..COUNT {
        v.push(Box::new(Builtin { id: bid }));
    }
    v
}







/// Create the realm's callable `%FunctionPrototype%` and connect `%Function%`
/// to it. Every ECMAScript and native function object uses this handle as its
/// `[[Prototype]]`; methods differ only by lacking `[[Construct]]` and an own
/// `prototype` property.
pub(crate) fn wire_function_constructor(realm: &mut js_runtime::Realm) {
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
                        configurable: false,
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
    realm.function_proto = Some(prototype_value);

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
        function.object.borrow_mut().function_realm = Some(realm.realm_id);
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
pub(crate) fn install_async_function_intrinsics(realm: &mut js_runtime::Realm) {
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
        function.object.borrow_mut().function_realm = Some(realm.realm_id);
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
pub(crate) fn wire_intrinsic_namespace_prototypes(realm: &mut js_runtime::Realm) {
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






/// Create `%WeakRefPrototype%` and replace the constructor's generic
/// placeholder with the non-writable intrinsic prototype property required by
/// WeakRef. Instances carry their target only in `ObjectData.weak_ref_target`.
pub(crate) fn wire_weak_ref_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("WeakRef").cloned() else {
        return;
    };
    let prototype = js_runtime::object::ObjectData::new_handle();
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    {
        let mut data = prototype.borrow_mut();
        data.class = "WeakRef";
        data.proto = realm.object_proto.clone().map(Value::object);
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        data.insert_string_property(
            "deref".into(),
            PropertyDescriptor::Data {
                value: native_fn_with_length("deref", id::WEAK_REF_DEREF, 0),
                attr: method_attr,
            },
        );
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("WeakRef"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    if let Some(function) = constructor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    realm.weak_ref_proto = Some(prototype);
}

pub(crate) fn wire_finalization_registry_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("FinalizationRegistry").cloned() else {
        return;
    };
    let prototype = js_runtime::object::ObjectData::new_handle();
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    {
        let mut data = prototype.borrow_mut();
        data.class = "FinalizationRegistry";
        data.proto = realm.object_proto.clone().map(Value::object);
        for (name, value) in [
            ("constructor", constructor.clone()),
            (
                "register",
                native_fn_with_length("register", id::FINALIZATION_REGISTRY_REGISTER, 2),
            ),
            (
                "unregister",
                native_fn_with_length("unregister", id::FINALIZATION_REGISTRY_UNREGISTER, 1),
            ),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value,
                    attr: method_attr,
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("FinalizationRegistry"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    if let Some(function) = constructor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    realm.finalization_registry_proto = Some(prototype);
}

/// Every native Error subclass constructor has `%Error%` as its
/// `[[Prototype]]`. Run after `wire_function_constructor`, whose graph walk
/// first assigns `%FunctionPrototype%` to all native callables.
pub(crate) fn wire_error_constructor_inheritance(realm: &mut js_runtime::Realm) {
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

/// Create the realm's `%RegExpPrototype%`, wire `%RegExp%.prototype`, and
/// install the brand-sensitive execution methods as ordinary prototype
/// properties. Literal and constructor-created regexps share this handle.
pub(crate) fn wire_regexp_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("RegExp").cloned() else {
        return;
    };
    install_native_static_methods(&constructor, &[("escape", id::REGEXP_ESCAPE, 1)]);
    if let Some(function) = constructor.as_function() {
        function.object.borrow_mut().insert_symbol_property(
            js_runtime::value::JsSymbol::species().id,
            PropertyDescriptor::Accessor {
                get: Some(native_fn_with_length(
                    "get [Symbol.species]",
                    id::ARRAY_BUFFER_SPECIES,
                    0,
                )),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Object";
        data.proto = realm.object_proto.clone().map(Value::object);
        let attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        for (name, native, length) in [
            ("exec", id::REGEX_EXEC, 1),
            ("test", id::REGEX_TEST, 1),
            ("toString", id::REGEX_TO_STRING, 0),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: native_fn_with_length(name, native, length),
                    attr,
                },
            );
        }
        for (symbol, name, native, length) in [
            (
                js_runtime::value::JsSymbol::r#match(),
                "[Symbol.match]",
                id::REGEXP_SYMBOL_MATCH,
                1,
            ),
            (
                js_runtime::value::JsSymbol::match_all(),
                "[Symbol.matchAll]",
                id::REGEXP_SYMBOL_MATCH_ALL,
                1,
            ),
            (
                js_runtime::value::JsSymbol::search(),
                "[Symbol.search]",
                id::REGEXP_SYMBOL_SEARCH,
                1,
            ),
            (
                js_runtime::value::JsSymbol::replace(),
                "[Symbol.replace]",
                id::REGEXP_SYMBOL_REPLACE,
                2,
            ),
            (
                js_runtime::value::JsSymbol::split(),
                "[Symbol.split]",
                id::REGEXP_SYMBOL_SPLIT,
                2,
            ),
        ] {
            data.insert_symbol_property(
                symbol.id,
                PropertyDescriptor::Data {
                    value: native_fn_with_length(name, native, length),
                    attr,
                },
            );
        }
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr,
            },
        );
        // `%RegExpPrototype%` carries the `source`/`flags`/flag getters as
        // ACCESSOR properties (ECMA-262 22.2.5): each getter brand-checks the
        // receiver against the `[[OriginalSource]]`/`[[OriginalFlags]]` internal
        // slot and returns the sentinel only for `%RegExpPrototype%` itself.
        // Installing them as accessors (not data properties) is what makes a
        // user `Object.defineProperty(re, "flags", …)` observable: the ordinary
        // Get walks the receiver's own properties first, then invokes this
        // getter — whose `Get(R, "flags")` inside `String.prototype.matchAll`
        // must surface the user's accessor returning `undefined` (→ TypeError).
        let getter_attr = Attribute {
            writable: false,
            enumerable: false,
            configurable: true,
        };
        for (name, native) in [
            ("source", id::REGEXP_PROTO_SOURCE),
            ("flags", id::REGEXP_PROTO_FLAGS),
            ("global", id::REGEXP_PROTO_GLOBAL),
            ("hasIndices", id::REGEXP_PROTO_HAS_INDICES),
            ("ignoreCase", id::REGEXP_PROTO_IGNORE_CASE),
            ("multiline", id::REGEXP_PROTO_MULTILINE),
            ("dotAll", id::REGEXP_PROTO_DOT_ALL),
            ("unicode", id::REGEXP_PROTO_UNICODE),
            ("unicodeSets", id::REGEXP_PROTO_UNICODE_SETS),
            ("sticky", id::REGEXP_PROTO_STICKY),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(native_fn_with_length(&format!("get {name}"), native, 0)),
                    set: None,
                    attr: getter_attr,
                },
            );
        }
    }
    if let Some(object) = crate::interp::obj_as_object(&constructor) {
        object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    realm.regexp_proto = Some(prototype);
}

fn wire_function_objects(value: &Value, function_prototype: &Value, visited: &mut HashSet<usize>) {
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














/// Read the receiver's DisposableStack internal slots, brand-checking the
/// family. `async_family` selects `ObjectData::async_disposable_stack` over
/// `disposable_stack`, so `use.call(asyncStack)` throws for the wrong family.
fn disposable_stack_data(
    this: &Value,
    async_family: bool,
) -> Result<js_runtime::object::DisposableStackData, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| {
            let object = object.borrow();
            if async_family {
                object.async_disposable_stack.clone()
            } else {
                object.disposable_stack.clone()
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
fn require_pending_stack(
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
fn get_dispose_method(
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
fn disposable_stack_prototype_from_new_target(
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

fn disposable_stack_ctor(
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
        object.disposable_stack = Some(js_runtime::object::DisposableStackData::default());
    }
    Ok(NativeResult::Value(Value::object(instance)))
}

fn async_disposable_stack_ctor(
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
        object.async_disposable_stack = Some(js_runtime::object::DisposableStackData::default());
    }
    Ok(NativeResult::Value(Value::object(instance)))
}

fn disposable_stack_use(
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
        obj.async_disposable_stack = Some(data);
    } else {
        obj.disposable_stack = Some(data);
    }
    Ok(NativeResult::Value(value))
}

fn disposable_stack_adopt(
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
        obj.async_disposable_stack = Some(data);
    } else {
        obj.disposable_stack = Some(data);
    }
    Ok(NativeResult::Value(value))
}

fn disposable_stack_defer(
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
        obj.async_disposable_stack = Some(data);
    } else {
        obj.disposable_stack = Some(data);
    }
    Ok(NativeResult::Value(Value::undefined()))
}

fn disposable_stack_move(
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
            obj.async_disposable_stack = Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Pending,
                resources,
            });
        } else {
            obj.disposable_stack = Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Pending,
                resources,
            });
        }
    }
    let instance = Value::object(instance);
    // Mark the source disposed and clear its resources.
    {
        let mut obj = crate::interp::obj_as_object(this)
            .expect("move source receiver")
            .borrow_mut();
        if async_family {
            obj.async_disposable_stack = Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            });
        } else {
            obj.disposable_stack = Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            });
        }
    }
    Ok(NativeResult::Value(instance))
}

/// The shared synchronous LIFO disposal core. Pops records from `resources`,
/// calling each `method` with `this = resource` (a nullish resource calls the
/// method with `undefined`). Errors aggregate into a `%SuppressedError%` chain
/// (newest error = `.error`, prior = `.suppressed`); a single error is thrown
/// unwrapped. Returns the aggregated error, or `None` on clean disposal.
fn dispose_resources_sync(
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

fn disposable_stack_dispose(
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
            obj.async_disposable_stack = Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            });
        } else {
            obj.disposable_stack = Some(js_runtime::object::DisposableStackData {
                state: js_runtime::object::DisposableState::Disposed,
                resources: Vec::new(),
            });
        }
    }
    let resources = data.resources;
    if let Some(error) = dispose_resources_sync(interp, modules, resources)? {
        return Err(InterpError::Throw(error));
    }
    Ok(NativeResult::Value(Value::undefined()))
}

fn disposable_stack_disposed_get(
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

fn disposable_stack_adopt_dispose(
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

pub(crate) fn install_disposable_stack_intrinsics(realm: &mut js_runtime::realm::Realm) {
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

pub(crate) fn install_shadow_realm_intrinsics(realm: &mut js_runtime::realm::Realm) {
    use id::*;
    let shadow_realm_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = shadow_realm_proto.borrow_mut();
        prototype.class = "ShadowRealm";
        prototype.proto = realm.object_proto.clone().map(Value::object);
        let method_attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        for (name, native, length) in [
            ("evaluate", SHADOW_REALM_EVALUATE, 1),
            ("importValue", SHADOW_REALM_IMPORT_VALUE, 2),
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
                value: Value::string("ShadowRealm"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let ctor = native_fn("ShadowRealm", SHADOW_REALM_CTOR);
    if let Some(function) = ctor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(shadow_realm_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        function.object.borrow_mut().proto = realm.function_proto.clone();
    }
    shadow_realm_proto.borrow_mut().insert_string_property(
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
    realm.globals.insert("ShadowRealm".into(), ctor);
    realm.shadow_realm_proto = Some(shadow_realm_proto);
}

// ---- ShadowRealm implementation --------------------------------------------

fn shadow_realm_ctor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    _this: &Value,
    _args: Vec<Value>,
    is_construct: bool,
    new_target: Option<Value>,
) -> Result<NativeResult, InterpError> {
    if !is_construct {
        return Err(InterpError::Throw(type_error_value(
            "ShadowRealm must be called with new",
        )));
    }
    let prototype = interp.function_realm_shadow_realm_prototype(
        new_target.as_ref().unwrap_or(&Value::undefined()),
    )?;
    // Bootstrap a fresh realm via the same machinery as `$262.createRealm`.
    let (context, ctor_realm_id) = interp.create_shadow_realm()?;
    let instance = js_runtime::object::ObjectData::new_handle();
    {
        let mut object = instance.borrow_mut();
        object.class = "ShadowRealm";
        object.proto = prototype;
        object.shadow_realm = Some(js_runtime::object::ShadowRealmData {
            realm: context,
            ctor_realm_id,
        });
    }
    Ok(NativeResult::Value(Value::object(instance)))
}

fn shadow_realm_data(this: &Value) -> Result<js_runtime::object::ShadowRealmData, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().shadow_realm.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "ShadowRealm method called on incompatible receiver",
            ))
        })
}

/// `%WrappedFunction%` creation (ES §F.1.1): a callable whose `[[Call]]`
/// activates the wrapped target realm, converts arguments via
/// GetWrappedValue, calls the target, and wraps the result for the caller.
/// Stored as `native = WRAPPED_FUNCTION_CALL`, `bound_target = target`,
/// non-constructor. The caller realm is recovered at call time from the
/// wrapper's `[[Realm]]` (`function_realm`), which `invoke_native_function`
/// sets before dispatch.
fn wrapped_function_create(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    target: Value,
) -> Result<Value, InterpError> {
    if !interp.is_callable_value(&target)? {
        // GetWrappedValue: non-callable object → TypeError in the CALLER realm.
        return Err(InterpError::Throw(type_error_value(
            "only callable values can be wrapped",
        )));
    }
    let mut function = JsFunction::new("", 0, 0);
    function.native = Some(id::WRAPPED_FUNCTION_CALL);
    function.bound_target = Some(Box::new(target.clone()));
    // Wrapped functions are never constructors.
    function.is_constructor = false;
    // The wrapper is minted in `realm_id` (the caller of evaluate/importValue
    // when wrapping a result, or the target realm when wrapping an argument),
    // so `invoke` activates that realm when the wrapper is called. Its
    // [[Prototype]] is that realm's %Function.prototype%.
    wrapped_function_create_in(interp, modules, target, interp.current_realm_id())
}

/// Internal worker: mint a `%WrappedFunction%` around `target` whose
/// `[[Realm]]` and `%Function.prototype%` come from `realm_id`.
fn wrapped_function_create_in(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    target: Value,
    realm_id: js_runtime::code::RealmId,
) -> Result<Value, InterpError> {
    if !interp.is_callable_value(&target)? {
        // GetWrappedValue: non-callable object → TypeError in the CALLER realm.
        return Err(InterpError::Throw(type_error_value(
            "only callable values can be wrapped",
        )));
    }
    // Activate `realm_id` so the `%Function.prototype%` read below resolves to
    // that realm's intrinsic (arguments cross into the TARGET realm; results
    // come back into the caller realm).
    let prior = interp.current_realm_id();
    if prior != realm_id {
        interp.activate_realm_public(realm_id)?;
    }
    let mut function = JsFunction::new("", 0, 0);
    function.native = Some(id::WRAPPED_FUNCTION_CALL);
    function.bound_target = Some(Box::new(target.clone()));
    // Wrapped functions are never constructors.
    function.is_constructor = false;
    let function_proto = interp.function_prototype();
    {
        let mut object = function.object.borrow_mut();
        object.function_realm = Some(realm_id);
        object.proto = function_proto.or(object.proto.clone());
    }
    // CopyNameAndLength: Get(Target, "name") then HasOwnProperty+Get of
    // "length". ANY abrupt completion during these reads (a throwing accessor,
    // a revoked proxy, a throwing getOwnPropertyDescriptor trap) collapses to a
    // TypeError minted from `realm_id` (already active) — WrappedFunctionCreate
    // step 8.
    // On any abrupt read below: restore the prior realm, then surface a
    // wrapper TypeError.
    macro_rules! wrap_read {
        () => {
            return Err({
                if prior != realm_id {
                    let _ = interp.activate_realm_public(prior);
                }
                InterpError::Throw(type_error_value("CopyNameAndLength failed"))
            })
        };
    }
    let name = match interp.get_property_value(modules, &target, &Value::string("name"), &target) {
        Ok(value) => match value.data() {
            ValueData::String(value) => value.clone(),
            _ => js_runtime::value::JsString::from(""),
        },
        Err(InterpError::Throw(_)) => wrap_read!(),
        Err(other) => return Err(other),
    };
    // CopyNameAndLength: HasOwnProperty(Target, "length"); a non-Number
    // (or absent) length is 0; ±∞ clamps to +∞ / 0. The length property on a
    // function is always a number in practice, but a user `Object.defineProperty`
    // can replace it.
    let length_value = match interp.get_own_property(
        modules,
        &target,
        &js_runtime::object::PropertyKey::String("length".into()),
    ) {
        Ok(Some(_)) => {
            let raw = match interp.get_property_value(
                modules,
                &target,
                &Value::string("length"),
                &target,
            ) {
                Ok(raw) => raw,
                Err(InterpError::Throw(_)) => wrap_read!(),
                Err(other) => return Err(other),
            };
            match raw.data() {
                ValueData::Number(n) => {
                    if n.is_infinite() && *n > 0.0 {
                        Value::number(f64::INFINITY)
                    } else if n.is_infinite() {
                        Value::number(0.0)
                    } else {
                        Value::number(n.max(0.0))
                    }
                }
                ValueData::Integer(n) => Value::number((*n as f64).max(0.0)),
                _ => Value::number(0.0),
            }
        }
        Ok(None) => Value::number(0.0),
        Err(InterpError::Throw(_)) => wrap_read!(),
        Err(other) => return Err(other),
    };
    function.object.borrow_mut().insert_string_property(
        "name".into(),
        js_runtime::object::PropertyDescriptor::Data {
            value: Value::string(name),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    function.object.borrow_mut().insert_string_property(
        "length".into(),
        js_runtime::object::PropertyDescriptor::Data {
            value: length_value,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    // Restore the prior realm so the caller's error/wrapper minting context
    // is preserved.
    if prior != realm_id {
        let _ = interp.activate_realm_public(prior);
    }
    Ok(Value::function(function))
}

fn wrapped_function_call(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let target = function
        .bound_target
        .as_ref()
        .map(|v| (**v).clone())
        .ok_or_else(|| InterpError::Internal("wrapped function lost its target".into()))?;
    // The realm whose TypeError surfaces is the wrapper's realm (the realm
    // that minted this WrappedFunction — the caller of evaluate/importValue).
    let wrapper_realm = function
        .object
        .borrow()
        .function_realm
        .unwrap_or_else(|| interp.current_realm_id());
    // GetFunctionRealm(target) determines the target realm whose intrinsics
    // wrap arguments (ES §10.3.5: for a function, its [[Realm]]).
    let target_realm = target
        .as_function()
        .and_then(|f| f.object.borrow().function_realm)
        .unwrap_or_else(|| interp.current_realm_id());
    // Convert each argument via GetWrappedValue(targetRealm, arg): callables
    // wrapped into target-realm wrappers; other objects rejected with a
    // TypeError from the wrapper's realm. Primitives pass through.
    let prior = interp.current_realm_id();
    if prior != target_realm {
        interp.activate_realm_public(target_realm)?;
    }
    let mut converted = Vec::with_capacity(args.len());
    for arg in args {
        if arg.is_object() {
            if interp.is_callable_value(&arg)? {
                converted.push(wrapped_function_create_in(
                    interp,
                    modules,
                    arg,
                    target_realm,
                )?);
            } else {
                let _ = interp.activate_realm_public(prior);
                return Err(ctor_realm_error(
                    interp,
                    modules,
                    wrapper_realm,
                    "TypeError",
                    "a non-callable object cannot cross a ShadowRealm boundary",
                ));
            }
        } else {
            converted.push(arg);
        }
    }
    // The target runs in its own realm (`invoke` activates the target's
    // function_realm); if it throws, wrap the failure in a wrapper-realm
    // TypeError.
    let result = interp.call_value(modules, target, converted, Value::undefined());
    let _ = interp.activate_realm_public(prior);
    match result {
        Ok(value) => {
            // GetWrappedValue(callerRealm, value): only primitives and
            // callables cross back; other objects → wrapper-realm TypeError.
            if !value.is_object() {
                return Ok(NativeResult::Value(value));
            }
            if interp.is_callable_value(&value)? {
                return Ok(NativeResult::Value(wrapped_function_create(
                    interp, modules, value,
                )?));
            }
            Err(ctor_realm_error(
                interp,
                modules,
                wrapper_realm,
                "TypeError",
                "a non-callable object cannot cross a ShadowRealm boundary",
            ))
        }
        Err(InterpError::Throw(_)) => Err(ctor_realm_error(
            interp,
            modules,
            wrapper_realm,
            "TypeError",
            "the wrapped function threw an exception",
        )),
        Err(other) => Err(other),
    }
}

fn shadow_realm_evaluate(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let data = shadow_realm_data(this)?;
    // The realm whose errors surface is the realm that CONSTRUCTED this
    // ShadowRealm: Evaluate(step 3) throws the ctor realm's TypeError for a
    // non-String source; PerformRealmEval re-mints parse SyntaxErrors and
    // abrupt completions as the ctor realm's SyntaxError/TypeError.
    let ctor_realm_id = data.ctor_realm_id;
    let shadow_realm_id = data.realm.realm.borrow().realm_id;
    // Step 3: if sourceText is not a String, throw a TypeError (in the ctor
    // realm). Unlike importValue there is NO ToString coercion.
    let source = args.into_iter().next().unwrap_or_else(Value::undefined);
    let source_text = match source.data() {
        ValueData::String(value) => value.to_string(),
        _ => {
            return Err(ctor_realm_error(
                interp,
                modules,
                ctor_realm_id,
                "TypeError",
                "sourceText must be a String",
            ))
        }
    };
    // Run the script in the shadow realm.
    let completion = match interp.run_script_in_realm(modules, shadow_realm_id, source_text) {
        Ok(value) => value,
        // A parsing failure: re-mint the shadow realm's SyntaxError message as
        // the ctor realm's SyntaxError.
        Err((InterpError::Throw(v), true)) => {
            let message =
                error_message_of(interp, modules, &v).unwrap_or_else(|| "syntax error".to_string());
            return Err(ctor_realm_error(
                interp,
                modules,
                ctor_realm_id,
                "SyntaxError",
                &message,
            ));
        }
        // An abrupt completion (including a SyntaxError thrown by nested
        // `eval`): wrap into the ctor realm's TypeError.
        Err((_, false)) => {
            return Err(ctor_realm_error(
                interp,
                modules,
                ctor_realm_id,
                "TypeError",
                "the evaluation threw an exception",
            ))
        }
        Err((InterpError::Internal(message), _)) => {
            return Err(InterpError::Internal(message));
        }
    };
    // GetWrappedValue(callerRealm, completion): primitives pass through;
    // callables are wrapped; other objects → ctor-realm TypeError.
    if !completion.is_object() {
        return Ok(NativeResult::Value(completion));
    }
    if interp.is_callable_value(&completion)? {
        let wrapped = wrapped_function_create(interp, modules, completion)?;
        return Ok(NativeResult::Value(wrapped));
    }
    // Non-primitive, non-callable result (e.g. `globalThis`) → ctor-realm
    // TypeError.
    Err(ctor_realm_error(
        interp,
        modules,
        ctor_realm_id,
        "TypeError",
        "the evaluation resolved to a non-primitive, non-callable value",
    ))
}

/// Read an error value's `message` property (a string) if present.
fn error_message_of(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    error: &Value,
) -> Option<String> {
    let message = interp
        .get_property_value(modules, error, &Value::string("message"), error)
        .ok()?;
    match message.data() {
        ValueData::String(value) => Some(value.to_string()),
        _ => None,
    }
}

/// Mint an error of `name` (`TypeError` / `SyntaxError` / ...) whose
/// prototype comes from `realm_id`'s intrinsics, and return it as a `Throw`.
/// Switches to `realm_id`, constructs the error against its active error
/// prototypes, then restores the prior realm.
fn ctor_realm_error(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    realm_id: js_runtime::code::RealmId,
    name: &str,
    message: &str,
) -> InterpError {
    let _ = modules;
    let current = interp.current_realm_id();
    if current != realm_id {
        if interp.activate_realm_public(realm_id).is_ok() {
            let error = error_ctor(&Value::undefined(), &[Value::string(message)], name);
            let _ = interp.activate_realm_public(current);
            return InterpError::Throw(error);
        }
    }
    InterpError::Throw(error_ctor(
        &Value::undefined(),
        &[Value::string(message)],
        name,
    ))
}

fn shadow_realm_import_value(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let _data = shadow_realm_data(this)?;
    let _ = interp;
    let _ = modules;
    let _ = args;
    Err(InterpError::Throw(type_error_value(
        "ShadowRealm.prototype.importValue not yet implemented",
    )))
}

// ---- Atomics stubs ----------------------------------------------------------

/// ValidateAtomicAccess's typed-array check: the first argument must be an
/// integer-typed array (no float / uint8clamped) with a real backing store.
/// Fails with TypeError otherwise.
fn atomics_validate_typed_array(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    typed_array: &Value,
    validate: AtomicValidate,
) -> Result<js_runtime::object::TypedArrayData, InterpError> {
    let _ = interp;
    let _ = modules;
    let data = crate::interp::obj_as_object(typed_array)
        .and_then(|o| o.borrow().typed_array.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value("Atomics operand is not a typed array"))
        })?;
    // Wait-family operations restrict to Int32Array / BigInt64Array
    // (ValidateSharedIntegerTypedArray's waitable=true). Ordinary operations
    // admit every integer view including the bigint families.
    let ok = match validate {
        AtomicValidate::Integer => matches!(
            data.kind,
            js_runtime::object::TypedArrayKind::Int8
                | js_runtime::object::TypedArrayKind::Int16
                | js_runtime::object::TypedArrayKind::Int32
                | js_runtime::object::TypedArrayKind::Uint8
                | js_runtime::object::TypedArrayKind::Uint16
                | js_runtime::object::TypedArrayKind::Uint32
                | js_runtime::object::TypedArrayKind::BigInt64
                | js_runtime::object::TypedArrayKind::BigUint64
        ),
        AtomicValidate::Waitable | AtomicValidate::WaitableShared => matches!(
            data.kind,
            js_runtime::object::TypedArrayKind::Int32
                | js_runtime::object::TypedArrayKind::BigInt64
        ),
    };
    if !ok {
        return Err(InterpError::Throw(type_error_value(
            "Atomics operates only on integer-typed arrays",
        )));
    }
    Ok(data)
}

/// Whether an atomic operation writes to the buffer. Spec
/// ValidateTypedArray(O, order, accessMode) throws a TypeError when accessMode
/// is ~write~ and the backing buffer is immutable — BEFORE any index or value
/// coercion runs. Read-only operations pass ~read~ and skip that check.
#[derive(Clone, Copy, PartialEq)]
enum AtomicAccessMode {
    Read,
    Write,
}

/// Whether a wait-family operation restricts the view to Int32Array /
/// BigInt64Array (`ValidateSharedIntegerTypedArray`'s waitable flag) and/or
/// requires a SharedArrayBuffer backing.
#[derive(Clone, Copy, PartialEq)]
enum AtomicValidate {
    /// Ordinary integer view: int8/uint8/int16/uint16/int32/uint32 plus the
    /// bigint families (read-modify-write / load / store / exchange).
    Integer,
    /// notify: waitable view type (Int32Array / BigInt64Array) but the backing
    /// buffer may be non-shared (returns 0 after coercion).
    Waitable,
    /// wait / waitAsync: waitable view type AND the backing buffer MUST be a
    /// SharedArrayBuffer (checked before any index/value coercion).
    WaitableShared,
}

/// The outcome of validating an atomic access: the view, the validated index,
/// the length CAPTURED before index coercion (ValidateAtomicAccess reads length
/// first so an index valueOf that resizes the buffer cannot dodge the range
/// check), and whether the backing buffer is a SharedArrayBuffer.
struct AtomicAccess {
    data: js_runtime::object::TypedArrayData,
    index: usize,
    length: usize,
    is_shared: bool,
}

/// Validate the receiver of an atomic operation and its index. `waitable` picks
/// the view-type restriction; `require_shared` additionally demands a
/// SharedArrayBuffer backing BEFORE any coercion. The length is captured before
/// ToIndex so a resizable buffer's grow during index coercion still triggers
/// the range error the test expects (ECMA-262 25.4.3.2 ValidateAtomicAccess).
fn atomics_access(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    typed_array: Value,
    request_index: Value,
    mode: AtomicAccessMode,
    validate: AtomicValidate,
) -> Result<AtomicAccess, InterpError> {
    let data = atomics_validate_typed_array(interp, modules, &typed_array, validate)?;
    // ValidateTypedArray's ~write~ access mode rejects immutable backing
    // buffers before any observable coercion (ValidateAtomicAccessOnInteger-
    // TypedArray step 3, ECMA-262 25.4.3.4 / 26.11.1.3).
    if mode == AtomicAccessMode::Write && data.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write atomically to an immutable buffer",
        )));
    }
    // WaitAsync/wait require a SharedArrayBuffer backing; this check runs
    // BEFORE index or value coercion (ValidateSharedIntegerTypedArray step 9).
    let is_shared = data.storage.borrow().shared;
    if validate == AtomicValidate::WaitableShared && !is_shared {
        return Err(InterpError::Throw(type_error_value(
            "atomic wait requires a SharedArrayBuffer",
        )));
    }
    // Capture the length first: ValidateAtomicAccess step 1 reads
    // TypedArrayLength BEFORE ToIndex(requestIndex) so an index valueOf that
    // resizes the buffer cannot enlarge the view past the original length.
    let length = data.current_length().ok_or_else(|| {
        InterpError::Throw(crate::builtins::type_error_value(
            "Atomic access on a detached buffer",
        ))
    })?;
    let index = interp.to_index_value(modules, request_index)?;
    if index >= length {
        return Err(InterpError::Throw(range_error_value(
            "index is outside the bounds of the typed array",
        )));
    }
    Ok(AtomicAccess {
        data,
        index,
        length,
        is_shared,
    })
}

/// Coerce a value to a Number (Atomics number-family operands use ToNumber).
fn atomics_to_number(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let primitive = interp.to_primitive(modules, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    Ok(match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    })
}

/// ECMA-262 ToInteger (Atomics.notify's count, Atomics.store's return value):
/// observable ToNumber followed by truncation toward zero, with NaN normalized
/// to +0. Symbol → TypeError; a throwing valueOf propagates.
fn atomics_to_integer(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let number = atomics_to_number(interp, modules, value)?;
    if number.is_nan() {
        return Ok(0.0);
    }
    Ok(number.trunc())
}

/// Coerce a value to a BigInt and return its 64-bit two's-complement payload.
fn atomics_to_bigint_u64(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<u64, InterpError> {
    let primitive = interp.to_primitive(modules, value, crate::interp::ToPrimitiveHint::Number)?;
    let bigint = match primitive.data() {
        ValueData::BigInt(value) => value.clone(),
        ValueData::Boolean(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
        ValueData::Integer(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
        ValueData::Number(value) if value.is_finite() && value.fract() == 0.0 => {
            crate::interp::integer_f64_to_bigint(*value)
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
    Ok(bigint.low_u64())
}

/// The signed 64-bit payload of a BigInt64 value read from a typed array.
fn bigint_value_u64(value: &Value) -> u64 {
    match value.data() {
        ValueData::BigInt(value) => value.low_u64(),
        _ => 0,
    }
}

/// Raw byte pattern of a number-family element as an unsigned integer of the
/// view's element width (used to apply and/or/xor/exchange without signed
/// wrangling — the setter re-interprets via modular reduction).
fn number_to_bits(number: f64) -> u64 {
    if number.is_nan() || !number.is_finite() {
        return 0;
    }
    let integer = number.trunc();
    let as_i128 = if integer >= 0.0 {
        (integer as i128).min(i128::MAX)
    } else {
        (integer as i128).max(i128::MIN)
    };
    as_i128 as u64
}

/// Reduce a number to the raw-bit representation of a number-family element of
/// the given kind, mirroring `set_number`'s modular reduction. Two numbers that
/// store to identical bytes must compare equal (NumberToRawBytes in the spec).
fn atomics_element_bits(number: f64, kind: js_runtime::object::TypedArrayKind) -> u64 {
    let as_i128 = if number.is_finite() && !number.is_nan() {
        (number.trunc() as i128).clamp(i128::MIN, i128::MAX)
    } else {
        0
    };
    match kind {
        js_runtime::object::TypedArrayKind::Int8 | js_runtime::object::TypedArrayKind::Uint8 => {
            as_i128.rem_euclid(1 << 8) as u64
        }
        js_runtime::object::TypedArrayKind::Uint8Clamped => {
            if number.is_nan() || number <= 0.0 {
                0
            } else if number >= 255.0 {
                255
            } else {
                number.trunc() as u64
            }
        }
        js_runtime::object::TypedArrayKind::Int16 | js_runtime::object::TypedArrayKind::Uint16 => {
            as_i128.rem_euclid(1 << 16) as u64
        }
        js_runtime::object::TypedArrayKind::Int32 | js_runtime::object::TypedArrayKind::Uint32 => {
            as_i128.rem_euclid(1i128 << 32) as u64
        }
        _ => number_to_bits(number),
    }
}

/// Read the current element at `index`, apply a pure function to its bits, and
/// write it back, returning the ORIGINAL value. Handles both number and bigint
/// families. `op` receives the old element as (number | bigint) and must
/// produce the new element in the same family.
fn atomics_read_modify_write(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    data: &js_runtime::object::TypedArrayData,
    index: usize,
    argument: Value,
    op: AtomicsOp,
) -> Result<Value, InterpError> {
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic access failed")))?;
    if data.kind.is_bigint() {
        let arg = atomics_to_bigint_u64(interp, modules, argument)?;
        let old_bits = bigint_value_u64(&old);
        let result = match op {
            AtomicsOp::Add => old_bits.wrapping_add(arg),
            AtomicsOp::Sub => old_bits.wrapping_sub(arg),
            AtomicsOp::And => old_bits & arg,
            AtomicsOp::Or => old_bits | arg,
            AtomicsOp::Xor => old_bits ^ arg,
        };
        if !data.set_bigint(index, &js_runtime::value::JsBigInt::from_i64(result as i64)) {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
        return Ok(old);
    }
    let arg = atomics_to_number(interp, modules, argument)?;
    let old_number = match old.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => 0.0,
    };
    let old_bits = atomics_element_bits(old_number, data.kind);
    let arg_bits = atomics_element_bits(arg, data.kind);
    let result = match op {
        AtomicsOp::Add => old_bits.wrapping_add(arg_bits),
        AtomicsOp::Sub => old_bits.wrapping_sub(arg_bits),
        AtomicsOp::And => old_bits & arg_bits,
        AtomicsOp::Or => old_bits | arg_bits,
        AtomicsOp::Xor => old_bits ^ arg_bits,
    };
    // Reinterpret the resulting bits as a floating number of the correct
    // width. The bits are first reduced to the element's modular range so the
    // f64 stays exactly representable (a u64 near 2^64 loses precision when
    // cast to f64, which would corrupt the subsequent modular write).
    let new_number = match data.kind {
        js_runtime::object::TypedArrayKind::Uint8 => (result & 0xff) as f64,
        js_runtime::object::TypedArrayKind::Uint16 => (result & 0xffff) as f64,
        js_runtime::object::TypedArrayKind::Uint32 => (result & 0xffff_ffff) as f64,
        js_runtime::object::TypedArrayKind::Int8 => (result as i8) as f64,
        js_runtime::object::TypedArrayKind::Int16 => (result as i16) as f64,
        js_runtime::object::TypedArrayKind::Int32 => (result as i32) as f64,
        _ => (result as i64) as f64,
    };
    if !data.set_number(index, new_number) {
        return Err(InterpError::Throw(type_error_value(
            "atomic store failed (detached or immutable buffer)",
        )));
    }
    Ok(old)
}

#[derive(Clone, Copy, PartialEq)]
enum AtomicsOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

/// Shared skeleton for the read-modify-write operators (add/and/or/xor/sub):
/// validate, coerce, atomically update, return the prior element.
fn atomics_binary(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    op: AtomicsOp,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let argument = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let old = atomics_read_modify_write(interp, modules, &access.data, access.index, argument, op)?;
    Ok(NativeResult::Value(old))
}

fn atomics_add(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Add)
}

fn atomics_sub(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Sub)
}

fn atomics_and(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::And)
}

fn atomics_or(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Or)
}

fn atomics_xor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Xor)
}

fn atomics_load(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::Integer,
    )?;
    let value = access
        .data
        .get(access.index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic load failed")))?;
    Ok(NativeResult::Value(value))
}

fn atomics_store(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let data = &access.data;
    let index = access.index;
    let argument = args.get(2).cloned().unwrap_or_else(Value::undefined);
    // Atomics.store returns the stored value, so coerce once and reuse it.
    let stored: Value;
    if data.kind.is_bigint() {
        let value = atomics_to_bigint_u64(interp, modules, argument)?;
        let bigint = js_runtime::value::JsBigInt::from_i64(value as i64);
        stored = Value::bigint(bigint.clone());
        if !data.set_bigint(index, &bigint) {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
    } else {
        let integer = atomics_to_integer(interp, modules, argument)?;
        // Atomics.store returns the ToInteger-normalized value: -0 → +0
        // (ECMA-262 25.4.11 step 5: "Return v" where v is ToInteger's result).
        stored = Value::number(if integer == 0.0 { 0.0 } else { integer });
        if !data.set_number(index, integer) {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
    }
    Ok(NativeResult::Value(stored))
}

fn atomics_exchange(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let data = &access.data;
    let index = access.index;
    let argument = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic exchange failed")))?;
    let written = if data.kind.is_bigint() {
        let value = atomics_to_bigint_u64(interp, modules, argument)?;
        data.set_bigint(index, &js_runtime::value::JsBigInt::from_i64(value as i64))
    } else {
        let number = atomics_to_number(interp, modules, argument)?;
        data.set_number(index, number)
    };
    if !written {
        return Err(InterpError::Throw(type_error_value(
            "atomic store failed (detached or immutable buffer)",
        )));
    }
    Ok(NativeResult::Value(old))
}

fn atomics_compare_exchange(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let data = &access.data;
    let index = access.index;
    let expected = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let replacement = args.get(3).cloned().unwrap_or_else(Value::undefined);
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic compare-exchange failed")))?;
    // Compare in the element's own representation: exact bit equality after
    // reducing both sides to the element's width (NumberToRawBytes). The stored
    // value is already wrapped by set_number; wrap the expected value the same
    // way so e.g. an Int16 element holding 123456789 % 2^16 matches an expected
    // of 123456789.
    let matches = if data.kind.is_bigint() {
        let expected_bits = atomics_to_bigint_u64(interp, modules, expected)?;
        bigint_value_u64(&old) == expected_bits
    } else {
        let expected_number = atomics_to_number(interp, modules, expected)?;
        let old_number = match old.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => 0.0,
        };
        atomics_element_bits(old_number, data.kind)
            == atomics_element_bits(expected_number, data.kind)
    };
    if matches {
        let written = if data.kind.is_bigint() {
            let value = atomics_to_bigint_u64(interp, modules, replacement)?;
            data.set_bigint(index, &js_runtime::value::JsBigInt::from_i64(value as i64))
        } else {
            let number = atomics_to_number(interp, modules, replacement)?;
            data.set_number(index, number)
        };
        if !written {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
    }
    Ok(NativeResult::Value(old))
}

fn atomics_is_lock_free(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    _this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // Atomics.isLockFree(size): ToNumber(size) then ToInt32. Objects coerce
    // through valueOf/toString (corner-cases.js hides values behind a recursive
    // addition that yields the raw number). NaN / -1 / 3.14 all reduce to
    // values outside {1, 2, 4, 8}.
    let number = atomics_to_number(interp, modules, args.first().cloned().unwrap_or_default())?;
    // ToInt32: truncate then wrap mod 2^32.
    let size = number.trunc().rem_euclid(4_294_967_296.0) as i32;
    Ok(NativeResult::Value(Value::boolean(matches!(
        size,
        1 | 2 | 4 | 8
    ))))
}

fn atomics_pause(
    _interp: &mut Interpreter,
    _modules: &BytecodeGraph<'_>,
    _this: &Value,
    _args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    Ok(NativeResult::Value(Value::undefined()))
}

fn atomics_notify(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // Atomics.notify: ValidateIntegerTypedArray(typedArray, waitable=true)
    // (Int32Array / BigInt64Array only), then ValidateAtomicAccess (length
    // captured before index coercion), then ToInteger(count). A non-shared or
    // immutable backing buffer still performs every coercion but returns 0 —
    // there are no waiters to wake (single agent).
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::Waitable,
    )?;
    // count: undefined → +∞ (wake everything); else ToInteger (Symbol →
    // TypeError, a throwing valueOf propagates). A non-shared backing returns 0
    // WITHOUT waking anyone (ECMA-262 Atomics.notify step 9), but index/count
    // coercion still ran.
    let count_arg = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let c = if matches!(count_arg.data(), ValueData::Undefined) {
        f64::INFINITY
    } else {
        atomics_to_integer(interp, modules, count_arg)?
    };
    if !access.is_shared {
        return Ok(NativeResult::Value(Value::integer(0)));
    }
    // Wake at most `count` waitAsync waiters parked at this (buffer, byte
    // index). The registered promise is fulfilled to "ok"; its reactions (the
    // test's `.then`) drain as microtasks. count ≤ 0 wakes none.
    let wake_limit = if c.is_nan() || c <= 0.0 {
        0
    } else if c.is_infinite() {
        usize::MAX
    } else {
        c as usize
    };
    let storage_ptr = std::rc::Rc::as_ptr(&access.data.storage) as usize;
    let byte_index = access.data.byte_offset + access.index * access.data.kind.bytes_per_element();
    let key = (storage_ptr, byte_index);
    let woken = interp.atomics_take_waiters(key);
    let woken_count = woken.len().min(wake_limit);
    for promise_value in woken.into_iter().take(woken_count) {
        if let ValueData::Object(promise) = promise_value.data() {
            fulfill_promise(interp, promise.clone(), Value::string("ok"));
        }
    }
    Ok(NativeResult::Value(Value::integer(woken_count as i32)))
}

fn atomics_wait(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::WaitableShared,
    )?;
    let data = &access.data;
    let index = access.index;
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic wait failed")))?;
    let expected = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let equal = if data.kind.is_bigint() {
        bigint_value_u64(&old) == atomics_to_bigint_u64(interp, modules, expected)?
    } else {
        let expected_number = atomics_to_number(interp, modules, expected)?;
        let old_number = match old.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => 0.0,
        };
        atomics_element_bits(old_number, data.kind)
            == atomics_element_bits(expected_number, data.kind)
    };
    if !equal {
        return Ok(NativeResult::Value(Value::string("not-equal")));
    }
    // The timeout argument is still ToNumber'd (a Symbol or throwing valueOf
    // surfaces here, before the suspension check).
    let timeout = args.get(3).cloned().unwrap_or_else(Value::undefined);
    let _timeout = atomics_to_number(interp, modules, timeout)?;
    // AgentCanSuspend() is false for this single-agent host: a blocking wait
    // throws TypeError (ECMA-262 Atomics.wait step 7).
    return Err(InterpError::Throw(type_error_value(
        "Atomics.wait cannot suspend the current agent",
    )));
}

fn atomics_wait_async(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::WaitableShared,
    )?;
    let data = &access.data;
    let index = access.index;
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic waitAsync failed")))?;
    let expected = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let equal = if data.kind.is_bigint() {
        bigint_value_u64(&old) == atomics_to_bigint_u64(interp, modules, expected)?
    } else {
        let expected_number = atomics_to_number(interp, modules, expected)?;
        let old_number = match old.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => 0.0,
        };
        atomics_element_bits(old_number, data.kind)
            == atomics_element_bits(expected_number, data.kind)
    };
    // The timeout is ToNumber'd (Symbol → TypeError, throwing valueOf
    // propagates) even when the wait is immediately satisfiable.
    let timeout = args.get(3).cloned().unwrap_or_else(Value::undefined);
    let timeout_number = atomics_to_number(interp, modules, timeout)?;
    // DoWait step 6-7: NaN → +∞, else t = max(q, 0). A zero (or sub-zero →
    // clamped-to-zero) timeout with a matching value returns "timed-out"
    // synchronously — `{ async: false, value: "timed-out" }`.
    let t = if timeout_number.is_nan() {
        f64::INFINITY
    } else {
        timeout_number.max(0.0)
    };
    if !equal {
        return Ok(NativeResult::Value(AtomicsWaitAsyncResult::result_object(
            interp,
            modules,
            false,
            "not-equal",
            None,
        )?));
    }
    if t == 0.0 {
        return Ok(NativeResult::Value(AtomicsWaitAsyncResult::result_object(
            interp,
            modules,
            false,
            "timed-out",
            None,
        )?));
    }
    // Value matches and the timeout is positive/infinite: the wait suspends.
    // Register a waiter on this (buffer, byte index) and return
    // `{ async: true, value: <pending promise> }`. A later Atomics.notify
    // fulfills it to "ok"; a finite positive timeout is not modeled (no timer
    // thread), so such tests rely on notify or are skipped.
    let promise = new_promise(interp);
    let storage_ptr = std::rc::Rc::as_ptr(&data.storage) as usize;
    let byte_index = data.byte_offset + index * data.kind.bytes_per_element();
    interp.atomics_register_waiter((storage_ptr, byte_index), Value::object(promise.clone()));
    Ok(NativeResult::Value(AtomicsWaitAsyncResult::result_object(
        interp,
        modules,
        true,
        "", // status unused in async branch; promise already pending
        Some(promise),
    )?))
}

/// `Atomics.waitAsync` result record: `{ async: bool, value: string }`.
/// The async variant wraps a promise — either a pending waiter (registered for a
/// later Atomics.notify) or an already-fulfilled promise. The sync variant
/// returns the object directly.
struct AtomicsWaitAsyncResult;

impl AtomicsWaitAsyncResult {
    fn result_object(
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        is_async: bool,
        status: &str,
        waiter: Option<js_runtime::object::JsObject>,
    ) -> Result<Value, InterpError> {
        if is_async {
            // The suspended-wait branch supplies a pending promise; the
            // immediately-satisfiable branch (value never equals) uses a fresh
            // fulfilled promise.
            let promise = match waiter {
                Some(p) => p,
                None => {
                    let p = new_promise(interp);
                    p.borrow_mut().promise.as_mut().unwrap().state =
                        PromiseState::Fulfilled(Value::string(status));
                    p
                }
            };
            let obj = js_runtime::object::ObjectData::new_handle();
            {
                let mut object = obj.borrow_mut();
                object.properties.insert(
                    "async".to_string(),
                    PropertyDescriptor::data(Value::boolean(true)),
                );
                object.properties.insert(
                    "value".to_string(),
                    PropertyDescriptor::data(Value::object(promise.clone())),
                );
            }
            let _ = modules;
            return Ok(Value::object(obj));
        }
        let obj = js_runtime::object::ObjectData::new_handle();
        {
            let mut object = obj.borrow_mut();
            object.properties.insert(
                "async".to_string(),
                PropertyDescriptor::data(Value::boolean(false)),
            );
            object.properties.insert(
                "value".to_string(),
                PropertyDescriptor::data(Value::string(status)),
            );
        }
        Ok(Value::object(obj))
    }
}

// ---- AsyncDisposableStack async disposal -----------------------------------

/// AsyncDisposableStack.prototype.disposeAsync. Requires the async-stack
/// internal slot (TypeError, rejected — not a synchronous throw — when absent),
/// returns a resolved promise when already disposed, otherwise transitions to
/// Disposed synchronously and runs the LIFO disposal loop, settling the
/// returned promise with `undefined` on clean disposal or with the aggregated
/// `%SuppressedError%` (or single error) on failure.
fn async_disposable_stack_dispose_async(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    _args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // Receivers without the slot (including non-objects) reject the promise.
    let data = match crate::interp::obj_as_object(this)
        .map(|o| o.borrow().async_disposable_stack.clone())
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
        .async_disposable_stack = Some(js_runtime::object::DisposableStackData {
        state: js_runtime::object::DisposableState::Disposed,
        resources: Vec::new(),
    });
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
            await_id: None,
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







pub(crate) fn register_await_reaction(
    interp: &mut Interpreter,
    promise: &Value,
    await_id: u64,
) -> Result<(), InterpError> {
    let promise = promise_object(promise)
        .ok_or_else(|| InterpError::Internal("await reaction target is not a Promise".into()))?;
    let reaction = PromiseReaction {
        on_fulfilled: None,
        on_rejected: None,
        result: new_promise(interp),
        await_id: Some(await_id),
        capability: None,
        promise_all: None,
        promise_all_settled: None,
        promise_any: None,
    };
    let state = {
        let mut object = promise.borrow_mut();
        let data = object.promise.as_mut().unwrap();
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


fn create_proxy(target: Value, handler: Value) -> Result<Value, InterpError> {
    if crate::interp::obj_as_object(&target).is_none()
        || crate::interp::obj_as_object(&handler).is_none()
    {
        return Err(InterpError::Throw(type_error_value(
            "Proxy target and handler must be objects",
        )));
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Proxy";
        data.callable = target.is_function();
        data.proxy = Some(js_runtime::object::ProxyData {
            target: target.clone(),
            handler,
            revoked: false,
        });
    }
    if let Some(target_function) = target.as_function() {
        let mut proxy_function = target_function.clone();
        proxy_function.object = object;
        Ok(Value::function(proxy_function))
    } else {
        Ok(Value::object(object))
    }
}

fn proxy_constructor(args: &[Value], is_construct: bool) -> Result<NativeResult, InterpError> {
    if !is_construct {
        return Err(InterpError::Throw(type_error_value(
            "Proxy constructor requires new",
        )));
    }
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let handler = args.get(1).cloned().unwrap_or_else(Value::undefined);
    Ok(NativeResult::Value(create_proxy(target, handler)?))
}

fn proxy_revocable(interp: &Interpreter, args: &[Value]) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let handler = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let proxy = create_proxy(target, handler)?;
    let proxy_object = crate::interp::obj_as_object(&proxy)
        .cloned()
        .ok_or_else(|| InterpError::Internal("created Proxy has no object identity".into()))?;

    let mut revoke = JsFunction::new_with_length("", 0, 0, 0);
    revoke.native = Some(id::PROXY_REVOKE);
    revoke.bound_object = Some(proxy_object);
    revoke
        .object
        .borrow_mut()
        .remove_string_property("prototype");

    let result = js_runtime::object::ObjectData::new_handle();
    result.borrow_mut().proto = interp.object_prototype();
    result.borrow_mut().insert_string_property(
        "proxy".into(),
        js_runtime::object::PropertyDescriptor::data(proxy),
    );
    result.borrow_mut().insert_string_property(
        "revoke".into(),
        js_runtime::object::PropertyDescriptor::data(Value::function(revoke)),
    );
    Ok(NativeResult::Value(Value::object(result)))
}

fn proxy_revoke(function: &JsFunction) -> Result<NativeResult, InterpError> {
    if let Some(object) = &function.bound_object {
        if let Some(proxy) = object.borrow_mut().proxy.as_mut() {
            proxy.revoked = true;
        }
    }
    Ok(NativeResult::Value(Value::undefined()))
}



























































































































































































































































/// `Error.isError(value)` (ES2025 §20.5.2.2): whether `value` carries the
/// Error internal data slot. The engine marks error instances by their
/// `class` tag.
fn error_is_error(_this: &Value, args: &[Value]) -> Result<NativeResult, InterpError> {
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
fn error_proto_to_string(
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









pub(crate) fn construct_builtin(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    callee: &Value,
    args: &[Value],
    array_proto: Option<Value>,
    realm: &Rc<RefCell<js_runtime::realm::Realm>>,
) -> Result<Option<Value>, InterpError> {
    use id::*;
    let native = match callee.as_function().and_then(|f| f.native) {
        Some(n) => n,
        None => return Ok(None),
    };
    if native == TYPED_ARRAY_CTOR {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray% cannot be constructed directly",
        )));
    }
    if let Some(kind) = typed_array_kind_from_native(native) {
        return typed_array_object(interp, modules, kind, args).map(Some);
    }
    if matches!(native, ARRAY_BUFFER_CTOR | SHARED_ARRAY_BUFFER_CTOR) {
        let byte_length = match args.first() {
            Some(value) => interp.to_index_value(modules, value.clone())?,
            None => 0,
        };
        let max_byte_length = if let Some(options) = args.get(1).filter(|value| value.is_object()) {
            let value = interp.get_property_value(
                modules,
                options,
                &Value::string("maxByteLength"),
                options,
            )?;
            if value.is_undefined() {
                None
            } else {
                Some(interp.to_index_value(modules, value)?)
            }
        } else {
            None
        };
        if max_byte_length.is_some_and(|max| byte_length > max) {
            return Err(InterpError::Throw(range_error_value(
                "buffer byteLength exceeds maxByteLength",
            )));
        }
        return Ok(Some(
            array_buffer_object(
                byte_length,
                max_byte_length,
                if native == SHARED_ARRAY_BUFFER_CTOR {
                    interp.shared_array_buffer_prototype()
                } else {
                    interp.array_buffer_prototype()
                },
                native == SHARED_ARRAY_BUFFER_CTOR,
                true,
            )?
            .0,
        ));
    }
    if native == DATA_VIEW_CTOR {
        let buffer = args.first().cloned().unwrap_or_else(Value::undefined);
        let buffer_object = crate::interp::obj_as_object(&buffer)
            .filter(|object| object.borrow().array_buffer.is_some())
            .cloned()
            .ok_or_else(|| {
                InterpError::Throw(type_error_value("DataView buffer is not an ArrayBuffer"))
            })?;
        let storage = buffer_object.borrow().array_buffer.clone().unwrap();
        let byte_offset = match args.get(1) {
            Some(value) => interp.to_index_value(modules, value.clone())?,
            None => 0,
        };
        let buffer_length = storage.borrow().bytes.len();
        if byte_offset > buffer_length {
            return Err(InterpError::Throw(range_error_value(
                "DataView byteOffset exceeds the buffer",
            )));
        }
        let fixed_byte_length = match args.get(2) {
            Some(value) if !value.is_undefined() => {
                let length = interp.to_index_value(modules, value.clone())?;
                if length > buffer_length - byte_offset {
                    return Err(InterpError::Throw(range_error_value(
                        "DataView byteLength exceeds the buffer",
                    )));
                }
                Some(length)
            }
            _ if storage.borrow().max_byte_length.is_some() => None,
            _ => Some(buffer_length.saturating_sub(byte_offset)),
        };
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.class = "DataView";
            data.proto = interp.data_view_prototype();
            data.data_view = Some(js_runtime::object::DataViewData {
                viewed_buffer: buffer_object,
                storage,
                byte_offset,
                fixed_byte_length,
            });
        }
        return Ok(Some(Value::object(object)));
    }
    if native == DATE_CTOR {
        let value = date_value_from_args(interp, modules, args)?;
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.class = "Date";
            data.date_value = Some(value);
            let prototype = crate::interp::get_property(callee, &Value::string("prototype"));
            data.proto = obj_as_object(&prototype).cloned().map(Value::object);
        }
        return Ok(Some(Value::object(object)));
    }
    if native == TEMPORAL_PLAIN_DATE_CTOR {
        let year = to_integer_or_infinity(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        let month = to_integer_or_infinity(
            interp,
            modules,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?;
        let day = to_integer_or_infinity(
            interp,
            modules,
            args.get(2).cloned().unwrap_or_else(Value::undefined),
        )?;
        if !year.is_finite()
            || !month.is_finite()
            || !day.is_finite()
            || year < i32::MIN as f64
            || year > i32::MAX as f64
            || month < 0.0
            || month > u8::MAX as f64
            || day < 0.0
            || day > u8::MAX as f64
        {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainDate fields are outside the supported range",
            )));
        }
        let calendar = temporal_calendar_identifier_from_value(args.get(3))?;
        let date = temporal_rs::PlainDate::try_new(year as i32, month as u8, day as u8, calendar)
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_plain_date_object(interp, date).map(Some);
    }
    if native == TEMPORAL_PLAIN_MONTH_DAY_CTOR {
        let month = to_integer_or_infinity(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        let day = to_integer_or_infinity(
            interp,
            modules,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?;
        if !month.is_finite()
            || !day.is_finite()
            || month <= 0.0
            || month > u8::MAX as f64
            || day <= 0.0
            || day > u8::MAX as f64
        {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainMonthDay fields are outside the supported range",
            )));
        }
        let calendar = temporal_calendar_identifier_from_value(args.get(2))?;
        let reference_year = match args.get(3).filter(|value| !value.is_undefined()) {
            Some(value) => {
                let year = to_integer_or_infinity(interp, modules, value.clone())?;
                if !year.is_finite() || year < i32::MIN as f64 || year > i32::MAX as f64 {
                    return Err(InterpError::Throw(range_error_value(
                        "Temporal.PlainMonthDay reference year is outside the supported range",
                    )));
                }
                Some(year as i32)
            }
            None => None,
        };
        let month_day = temporal_rs::PlainMonthDay::new_with_overflow(
            month as u8,
            day as u8,
            calendar,
            temporal_rs::options::Overflow::Reject,
            reference_year,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_plain_month_day_object(interp, month_day).map(Some);
    }
    if native == TEMPORAL_PLAIN_YEAR_MONTH_CTOR {
        let year = to_integer_or_infinity(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        let month = to_integer_or_infinity(
            interp,
            modules,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?;
        if !year.is_finite()
            || !month.is_finite()
            || year < i32::MIN as f64
            || year > i32::MAX as f64
            || month <= 0.0
            || month > u8::MAX as f64
        {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainYearMonth fields are outside the supported range",
            )));
        }
        let calendar = temporal_calendar_identifier_from_value(args.get(2))?;
        let reference_day = match args.get(3).filter(|value| !value.is_undefined()) {
            Some(value) => {
                let day = to_integer_or_infinity(interp, modules, value.clone())?;
                if !day.is_finite() || day <= 0.0 || day > u8::MAX as f64 {
                    return Err(InterpError::Throw(range_error_value(
                        "Temporal.PlainYearMonth reference day is outside the supported range",
                    )));
                }
                Some(day as u8)
            }
            None => None,
        };
        let year_month =
            temporal_rs::PlainYearMonth::try_new(year as i32, month as u8, reference_day, calendar)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_plain_year_month_object(interp, year_month).map(Some);
    }
    if native == TEMPORAL_DURATION_CTOR {
        let mut fields = [0_i64; 10];
        for (index, field) in fields.iter_mut().enumerate() {
            let value = args.get(index).cloned().unwrap_or_else(Value::undefined);
            if !value.is_undefined() {
                *field = i64::try_from(temporal_duration_integer(interp, modules, value)?)
                    .map_err(|_| {
                        InterpError::Throw(range_error_value(
                            "Temporal.Duration field is outside the supported range",
                        ))
                    })?;
            }
        }
        let duration = temporal_rs::Duration::new(
            fields[0],
            fields[1],
            fields[2],
            fields[3],
            fields[4],
            fields[5],
            fields[6],
            fields[7],
            i128::from(fields[8]),
            i128::from(fields[9]),
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_duration_object(interp, duration).map(Some);
    }
    if native == TEMPORAL_PLAIN_DATE_TIME_CTOR {
        let mut fields = [0_f64; 9];
        for (index, field) in fields.iter_mut().enumerate() {
            let value = args.get(index).cloned().unwrap_or_else(Value::undefined);
            if index < 3 || !value.is_undefined() {
                *field = to_integer_or_infinity(interp, modules, value)?;
            }
        }
        if fields.iter().any(|value| !value.is_finite())
            || fields[0] < i32::MIN as f64
            || fields[0] > i32::MAX as f64
            || fields[1..=5]
                .iter()
                .any(|value| *value < 0.0 || *value > u8::MAX as f64)
            || fields[6..]
                .iter()
                .any(|value| *value < 0.0 || *value > u16::MAX as f64)
        {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainDateTime fields are outside the supported range",
            )));
        }
        let calendar = temporal_calendar_identifier_from_value(args.get(9))?;
        let date_time = temporal_rs::PlainDateTime::try_new(
            fields[0] as i32,
            fields[1] as u8,
            fields[2] as u8,
            fields[3] as u8,
            fields[4] as u8,
            fields[5] as u8,
            fields[6] as u16,
            fields[7] as u16,
            fields[8] as u16,
            calendar,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_plain_date_time_object(interp, date_time).map(Some);
    }
    if native == TEMPORAL_PLAIN_TIME_CTOR {
        let mut fields = [0_f64; 6];
        for (index, field) in fields.iter_mut().enumerate() {
            let value = args.get(index).cloned().unwrap_or_else(Value::undefined);
            if !value.is_undefined() {
                *field = to_integer_or_infinity(interp, modules, value)?;
            }
        }
        if fields.iter().any(|value| !value.is_finite())
            || fields[..3]
                .iter()
                .any(|value| *value < 0.0 || *value > u8::MAX as f64)
            || fields[3..]
                .iter()
                .any(|value| *value < 0.0 || *value > u16::MAX as f64)
        {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainTime fields are outside the supported range",
            )));
        }
        let time = temporal_rs::PlainTime::try_new(
            fields[0] as u8,
            fields[1] as u8,
            fields[2] as u8,
            fields[3] as u16,
            fields[4] as u16,
            fields[5] as u16,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_plain_time_object(interp, time).map(Some);
    }
    if native == TEMPORAL_INSTANT_CTOR {
        let nanoseconds = temporal_to_bigint_i128(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        let instant = temporal_rs::Instant::try_new(nanoseconds)
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_instant_object(interp, instant).map(Some);
    }
    if native == TEMPORAL_ZONED_DATE_TIME_CTOR {
        let nanoseconds = temporal_to_bigint_i128(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        let time_zone_value = args.get(1).cloned().unwrap_or_else(Value::undefined);
        let time_zone = temporal_time_zone_identifier_from_value(&time_zone_value)?;
        let calendar = temporal_calendar_identifier_from_value(args.get(2))?;
        let zoned = temporal_rs::ZonedDateTime::try_new_with_provider(
            nanoseconds,
            time_zone,
            calendar,
            &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return temporal_zoned_date_time_object(interp, zoned).map(Some);
    }
    let (class, primitive) = match native {
        NUMBER_FN => {
            let p = match args.first() {
                Some(v) => number_coerce(interp, modules, v.clone())?,
                None => Value::integer(0),
            };
            ("Number", Some(p))
        }
        STRING_FN => {
            // Construct (`new String(value)`): ToString(value) directly — NO
            // step-2a Symbol-descriptive shortcut (that applies only to the
            // `String(value)` call form) — so `new String(Symbol())` throws
            // TypeError.
            let p = match args.first() {
                Some(v) => {
                    let prim = interp.to_primitive(
                        modules,
                        v.clone(),
                        crate::interp::ToPrimitiveHint::String,
                    )?;
                    Value::string(crate::interp::to_string_of_primitive(&prim)?)
                }
                None => Value::string(String::new()),
            };
            ("String", Some(p))
        }
        BOOLEAN_FN => (
            "Boolean",
            Some(Value::boolean(args.first().map(is_truthy).unwrap_or(false))),
        ),
        ARRAY_CTOR => return array_constructor(args, array_proto).map(Some),
        REGEXP_CTOR => {
            return regexp_constructor(interp, modules, args, interp.regexp_prototype(), None)
                .map(Some)
        }
        MAP_CTOR => return Ok(Some(collection_object("Map"))),
        SET_CTOR => return Ok(Some(collection_object("Set"))),
        WEAK_MAP_CTOR => return Ok(Some(collection_object("WeakMap"))),
        WEAK_SET_CTOR => return Ok(Some(collection_object("WeakSet"))),
        FUNCTION_CTOR => return dynamic_function(interp, modules, args.to_vec()).map(Some),
        GENERATOR_FUNCTION_CTOR => {
            return dynamic_generator_function(interp, modules, args.to_vec()).map(Some)
        }
        ASYNC_FUNCTION_CTOR => {
            return dynamic_async_function(interp, modules, args.to_vec()).map(Some)
        }
        ASYNC_GENERATOR_FUNCTION_CTOR => {
            return dynamic_async_generator_function(interp, modules, args.to_vec()).map(Some)
        }
        _ => return Ok(None),
    };
    // Borrow the realm ONLY here, after the user-code coercion above (which may
    // itself re-borrow `interp.ctx.realm` through `object_prototype()`). Holding
    // a `Ref` across the coercion would panic on that re-borrow.
    let proto = {
        let realm_guard = realm.borrow();
        wrapper_proto(&realm_guard, class)
    };
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = object.borrow_mut();
        b.class = class;
        // Link the wrapper to the matching intrinsic prototype so
        // `new Number(1) instanceof Number` walks the real chain (the
        // constructor's `.prototype` is the same handle by identity).
        b.proto = proto;
        // The [[XxxData]] internal slot — non-reflectable, family-branded.
        let primitive = primitive.unwrap();
        b.primitive_slot = Some(js_runtime::object::PrimitiveSlot {
            brand: brand_for_class(class).expect("construct_builtin: known family"),
            value: primitive.clone(),
        });
        if let ValueData::String(string) = primitive.data() {
            for (index, code_unit) in string.code_units().iter().enumerate() {
                b.insert_string_property(
                    index.to_string(),
                    PropertyDescriptor::Data {
                        value: Value::string(JsString::from_code_units(vec![*code_unit])),
                        attr: Attribute {
                            writable: false,
                            enumerable: true,
                            configurable: false,
                        },
                    },
                );
            }
            b.insert_string_property(
                "length".into(),
                PropertyDescriptor::Data {
                    value: Value::integer(string.len() as i32),
                    attr: Attribute::read_only(),
                },
            );
        }
    }
    Ok(Some(Value::object(object)))
}



















/// ECMA-262 ToPropertyDescriptor. Every field performs observable HasProperty
/// followed by Get, in specification order, exactly once.
pub(crate) fn to_property_descriptor_record(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    desc: &Value,
) -> Result<DescriptorRecord, InterpError> {
    if !desc.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Property description must be an object",
        )));
    }

    let enumerable = descriptor_field(interp, module, desc, "enumerable")?;
    let configurable = descriptor_field(interp, module, desc, "configurable")?;
    let value = descriptor_field(interp, module, desc, "value")?;
    let writable = descriptor_field(interp, module, desc, "writable")?;
    let get = descriptor_field(interp, module, desc, "get")?;
    if let Some(getter) = &get {
        if !getter.is_undefined() && !interp.is_callable_value(getter)? {
            return Err(InterpError::Throw(type_error_value(
                "Getter must be callable or undefined",
            )));
        }
    }
    let set = descriptor_field(interp, module, desc, "set")?;
    if let Some(setter) = &set {
        if !setter.is_undefined() && !interp.is_callable_value(setter)? {
            return Err(InterpError::Throw(type_error_value(
                "Setter must be callable or undefined",
            )));
        }
    }

    let presence = Presence {
        value: value.is_some(),
        writable: writable.is_some(),
        get: get.is_some(),
        set: set.is_some(),
        enumerable: enumerable.is_some(),
        configurable: configurable.is_some(),
    };
    if (presence.value || presence.writable) && (presence.get || presence.set) {
        return Err(InterpError::Throw(type_error_value(
            "Invalid property descriptor: cannot specify both value/writable and get/set",
        )));
    }

    let attr = Attribute {
        writable: writable.as_ref().is_some_and(is_truthy),
        enumerable: enumerable.as_ref().is_some_and(is_truthy),
        configurable: configurable.as_ref().is_some_and(is_truthy),
    };
    let descriptor = if presence.get || presence.set {
        PropertyDescriptor::Accessor {
            get: get.filter(|value| !value.is_undefined()),
            set: set.filter(|value| !value.is_undefined()),
            attr,
        }
    } else {
        PropertyDescriptor::Data {
            value: value.unwrap_or_else(Value::undefined),
            attr,
        }
    };
    Ok(DescriptorRecord {
        descriptor,
        presence,
    })
}

/// CompletePropertyDescriptor. Proxy `[[GetOwnProperty]]` exposes a complete
/// descriptor even when the trap result omitted fields; data and accessor
/// descriptors have different completion sets.
pub(crate) fn complete_property_descriptor_record(
    mut record: DescriptorRecord,
) -> DescriptorRecord {
    record.presence = match record.descriptor {
        PropertyDescriptor::Accessor { .. } => Presence {
            get: true,
            set: true,
            enumerable: true,
            configurable: true,
            ..Presence::default()
        },
        PropertyDescriptor::Data { .. } => Presence {
            value: true,
            writable: true,
            enumerable: true,
            configurable: true,
            ..Presence::default()
        },
    };
    record
}

/// IsCompatiblePropertyDescriptor, kept on the same validation path as
/// ordinary `[[DefineOwnProperty]]`. The temporary ordinary object makes the
/// check side-effect-free while preventing the compatibility rules from
/// drifting into a second implementation.
pub(crate) fn is_compatible_property_descriptor(
    extensible: bool,
    record: &DescriptorRecord,
    current: Option<PropertyDescriptor>,
) -> bool {
    let object = js_runtime::object::ObjectData::new_handle();
    object.borrow_mut().non_extensible = !extensible;
    let key = PropertyKey::String("proxy compatibility".into());
    if let Some(current) = current {
        write_own_descriptor(&object, &key, current);
    }
    validate_and_apply_property_descriptor(
        &object,
        key,
        record.descriptor.clone(),
        record.presence,
        extensible,
    )
    .is_ok()
}

/// The post-trap invariant shared by every Proxy `[[DefineOwnProperty]]`
/// entry. `true` means a truthy trap result is consistent with the target;
/// `false` must become a TypeError even for `Reflect.defineProperty`.
pub(crate) fn proxy_define_property_is_valid(
    extensible: bool,
    record: &DescriptorRecord,
    target: Option<PropertyDescriptor>,
) -> bool {
    let setting_config_false = record.presence.configurable && !record.descriptor.configurable();
    let setting_writable_false =
        record.presence.writable && record.descriptor.is_data() && !record.descriptor.writable();
    match target {
        None => extensible && !setting_config_false,
        Some(current) => {
            is_compatible_property_descriptor(extensible, record, Some(current.clone()))
                && !(setting_config_false && current.configurable())
                && !(setting_writable_false
                    && !current.configurable()
                    && current.is_data()
                    && current.writable())
        }
    }
}









































































































/// `%FunctionPrototype%[@@hasInstance]%` (19.2.3.6): the observable
/// OrdinaryHasInstance(C, V). C unwraps bound functions first, V must be an
/// object, `C.prototype` is an ordinary observable Get (a poisoned getter
/// throws), and the prototype walk uses the Proxy-aware
/// `[[GetPrototypeOf]]`.
fn function_has_instance(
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
fn bind_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    mut args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let target = this.as_function().ok_or_else(|| {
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
    let target_name = interp.get_property_value(module, this, &Value::string("name"), this)?;
    let name = match target_name.data() {
        ValueData::String(s) => format!("bound {s}"),
        _ => "bound ".to_string(),
    };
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
    let mut bound = target.clone();
    let fresh = JsFunction::new_with_length(name.clone(), target.id, 0, 0);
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
    bound.object.borrow_mut().proto = target.object.borrow().proto.clone();
    bound.name = name;
    bound.bound_target = Some(Box::new(this.clone()));
    // Binding an already-bound function cannot replace its original receiver.
    // Bound arguments, however, are concatenated in binding order.
    bound.bound_this = target
        .bound_this
        .clone()
        .or_else(|| Some(Box::new(bound_this)));
    let mut bound_args = target.bound_args.clone();
    bound_args.extend(args);
    bound.bound_args = bound_args;
    Ok(NativeResult::Value(Value::function(bound)))
}

fn dynamic_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::Normal)
}

fn dynamic_generator_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::Generator)
}

fn dynamic_async_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::Async)
}

fn dynamic_async_generator_function(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    dynamic_function_kind(interp, module, args, DynamicFunctionKind::AsyncGenerator)
}

#[derive(Copy, Clone)]
enum DynamicFunctionKind {
    Normal,
    Generator,
    Async,
    AsyncGenerator,
}

fn dynamic_function_kind(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
    kind: DynamicFunctionKind,
) -> Result<Value, InterpError> {
    let mut strings = Vec::with_capacity(args.len());
    for value in args {
        let primitive =
            interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
        strings.push(crate::interp::to_string_of_primitive(&primitive)?);
    }
    let body = strings.pop().unwrap_or_default();
    let parameters = strings.join(",");
    // CreateDynamicFunction parses the parameters and body as one function,
    // but never closes over the caller. Indirect eval supplies exactly that
    // global environment and registers the resulting bytecode in CodeStore,
    // so the returned function remains callable across later executions.
    let prefix = match kind {
        DynamicFunctionKind::Normal => "function",
        DynamicFunctionKind::Generator => "function*",
        DynamicFunctionKind::Async => "async function",
        DynamicFunctionKind::AsyncGenerator => "async function*",
    };
    let source = format!("({prefix} anonymous({parameters}) {{\n{body}\n}})");
    interp.eval_value(module, Value::string(source), false, None)
}







/// Install the global builtins (`console`, `Math`, `Object`, `JSON`, `Array`,
/// `parseInt`, `Number`, …) into the realm's global map.
pub fn install_globals(globals: &mut std::collections::HashMap<String, Value>) {
    use id::*;
    globals.insert("undefined".to_string(), Value::undefined());
    globals.insert("NaN".to_string(), Value::number(f64::NAN));
    globals.insert("Infinity".to_string(), Value::number(f64::INFINITY));
    globals.insert("eval".to_string(), native_fn("eval", EVAL));
    globals.insert(
        "Function".to_string(),
        native_fn_with_length("Function", FUNCTION_CTOR, 1),
    );

    globals.insert(
        "console".to_string(),
        namespace(vec![
            ("log", native_fn("log", CONSOLE_LOG)),
            ("error", native_fn("error", CONSOLE_ERROR)),
            ("warn", native_fn("warn", CONSOLE_WARN)),
            ("info", native_fn("log", CONSOLE_LOG)),
        ]),
    );

    // Annex B B.2.1: the legacy `escape` / `unescape` globals.
    globals.insert(
        "escape".to_string(),
        native_fn_with_length("escape", GLOBAL_ESCAPE, 1),
    );
    globals.insert(
        "unescape".to_string(),
        native_fn_with_length("unescape", GLOBAL_UNESCAPE, 1),
    );
    globals.insert("Math".to_string(), {
        let value = namespace_with_read_only_constants(
            vec![
                ("max", native_fn_with_length("max", MATH_MAX, 2)),
                ("min", native_fn_with_length("min", MATH_MIN, 2)),
                ("abs", native_fn_with_length("abs", MATH_ABS, 1)),
                ("floor", native_fn_with_length("floor", MATH_FLOOR, 1)),
                ("ceil", native_fn_with_length("ceil", MATH_CEIL, 1)),
                ("round", native_fn_with_length("round", MATH_ROUND, 1)),
                ("trunc", native_fn_with_length("trunc", MATH_TRUNC, 1)),
                ("sqrt", native_fn_with_length("sqrt", MATH_SQRT, 1)),
                ("sin", native_fn_with_length("sin", MATH_SIN, 1)),
                ("exp", native_fn_with_length("exp", MATH_EXP, 1)),
                ("acos", native_fn_with_length("acos", MATH_ACOS, 1)),
                ("acosh", native_fn_with_length("acosh", MATH_ACOSH, 1)),
                ("asin", native_fn_with_length("asin", MATH_ASIN, 1)),
                ("atan", native_fn_with_length("atan", MATH_ATAN, 1)),
                ("atan2", native_fn_with_length("atan2", MATH_ATAN2, 2)),
                ("cos", native_fn_with_length("cos", MATH_COS, 1)),
                ("log", native_fn_with_length("log", MATH_LOG, 1)),
                ("log10", native_fn_with_length("log10", MATH_LOG10, 1)),
                ("random", native_fn_with_length("random", MATH_RANDOM, 0)),
                ("tan", native_fn_with_length("tan", MATH_TAN, 1)),
                ("pow", native_fn_with_length("pow", MATH_POW, 2)),
                ("sign", native_fn_with_length("sign", MATH_SIGN, 1)),
                ("cbrt", native_fn_with_length("cbrt", MATH_CBRT, 1)),
                ("clz32", native_fn_with_length("clz32", MATH_CLZ32, 1)),
                ("cosh", native_fn_with_length("cosh", MATH_COSH, 1)),
                ("sinh", native_fn_with_length("sinh", MATH_SINH, 1)),
                ("tanh", native_fn_with_length("tanh", MATH_TANH, 1)),
                ("asinh", native_fn_with_length("asinh", MATH_ASINH, 1)),
                ("atanh", native_fn_with_length("atanh", MATH_ATANH, 1)),
                ("expm1", native_fn_with_length("expm1", MATH_EXPM1, 1)),
                ("log1p", native_fn_with_length("log1p", MATH_LOG1P, 1)),
                ("log2", native_fn_with_length("log2", MATH_LOG2, 1)),
                ("fround", native_fn_with_length("fround", MATH_FROUND, 1)),
                ("f16round", native_fn_with_length("f16round", MATH_F16ROUND, 1)),
                ("imul", native_fn_with_length("imul", MATH_IMUL, 2)),
                ("hypot", native_fn_with_length("hypot", MATH_HYPOT, 2)),
                (
                    "sumPrecise",
                    native_fn_with_length("sumPrecise", MATH_SUM_PRECISE, 1),
                ),
                ("PI", Value::number(std::f64::consts::PI)),
                ("E", Value::number(std::f64::consts::E)),
                ("LN2", Value::number(std::f64::consts::LN_2)),
                ("LN10", Value::number(std::f64::consts::LN_10)),
                ("LOG2E", Value::number(std::f64::consts::LOG2_E)),
                ("LOG10E", Value::number(std::f64::consts::LOG10_E)),
                ("SQRT1_2", Value::number(std::f64::consts::FRAC_1_SQRT_2)),
                ("SQRT2", Value::number(std::f64::consts::SQRT_2)),
            ],
            &[
                "E", "LN10", "LN2", "LOG10E", "LOG2E", "PI", "SQRT1_2", "SQRT2",
            ],
        );
        let object = obj_as_object(&value).expect("Math namespace must be an object");
        let mut object = object.borrow_mut();
        object.class = "Math";
        object.symbol_properties.insert(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Math"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        drop(object);
        value
    });

    globals.insert("Atomics".to_string(), {
        let value = namespace(vec![
            ("add", native_fn_with_length("add", ATOMICS_ADD, 3)),
            ("and", native_fn_with_length("and", ATOMICS_AND, 3)),
            (
                "compareExchange",
                native_fn_with_length("compareExchange", ATOMICS_COMPARE_EXCHANGE, 4),
            ),
            (
                "exchange",
                native_fn_with_length("exchange", ATOMICS_EXCHANGE, 3),
            ),
            (
                "isLockFree",
                native_fn_with_length("isLockFree", ATOMICS_IS_LOCK_FREE, 1),
            ),
            ("load", native_fn_with_length("load", ATOMICS_LOAD, 2)),
            ("notify", native_fn_with_length("notify", ATOMICS_NOTIFY, 3)),
            ("or", native_fn_with_length("or", ATOMICS_OR, 3)),
            ("pause", native_fn_with_length("pause", ATOMICS_PAUSE, 0)),
            ("store", native_fn_with_length("store", ATOMICS_STORE, 3)),
            ("sub", native_fn_with_length("sub", ATOMICS_SUB, 3)),
            ("wait", native_fn_with_length("wait", ATOMICS_WAIT, 4)),
            (
                "waitAsync",
                native_fn_with_length("waitAsync", ATOMICS_WAIT_ASYNC, 4),
            ),
            ("xor", native_fn_with_length("xor", ATOMICS_XOR, 3)),
        ]);
        let object = obj_as_object(&value).expect("Atomics namespace must be an object");
        let mut object = object.borrow_mut();
        object.class = "Atomics";
        object.symbol_properties.insert(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Atomics"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        drop(object);
        value
    });

    let object_prototype = namespace(vec![
        (
            "hasOwnProperty",
            native_fn("hasOwnProperty", OBJECT_HAS_OWN),
        ),
        (
            "propertyIsEnumerable",
            native_fn("propertyIsEnumerable", OBJECT_PROP_ENUM),
        ),
        (
            "isPrototypeOf",
            native_fn("isPrototypeOf", OBJECT_PROTO_IS_PROTOTYPE_OF),
        ),
        (
            "__lookupGetter__",
            native_fn_with_length("__lookupGetter__", OBJECT_LOOKUP_GETTER, 1),
        ),
        (
            "__lookupSetter__",
            native_fn_with_length("__lookupSetter__", OBJECT_LOOKUP_SETTER, 1),
        ),
        (
            "__defineGetter__",
            native_fn_with_length("__defineGetter__", OBJECT_DEFINE_GETTER, 2),
        ),
        (
            "__defineSetter__",
            native_fn_with_length("__defineSetter__", OBJECT_DEFINE_SETTER, 2),
        ),
    ]);
    if let ValueData::Object(prototype) = object_prototype.data() {
        let mut prototype = prototype.borrow_mut();
        for name in [
            "hasOwnProperty",
            "propertyIsEnumerable",
            "isPrototypeOf",
            "__lookupGetter__",
            "__lookupSetter__",
            "__defineGetter__",
            "__defineSetter__",
        ] {
            let Some(mut descriptor) = prototype.properties.remove(name) else {
                continue;
            };
            match &mut descriptor {
                PropertyDescriptor::Data { attr, .. }
                | PropertyDescriptor::Accessor { attr, .. } => {
                    *attr = Attribute {
                        writable: true,
                        enumerable: false,
                        configurable: true,
                    };
                }
            }
            prototype.insert_string_property(name.to_string(), descriptor);
        }
    }
    // NOTE: `@@iterator` is NOT installed on `%ObjectPrototype%` here. It
    // belongs on the realm's real `%ArrayPrototype%` / `%StringPrototype%`
    // (created in `Interpreter::new`), so ordinary objects stay non-iterable
    // and a non-iterable receiver's TypeError is raised in VM code rather than
    // escaping a native call. `install_iterator_builtins` is invoked from the
    // interpreter bootstrap once those prototypes exist.
    let object_constructor = native_function_namespace(
        "Object",
        OBJECT_CTOR,
        vec![
            ("keys", native_fn_with_length("keys", OBJECT_KEYS, 1)),
            ("values", native_fn_with_length("values", OBJECT_VALUES, 1)),
            (
                "entries",
                native_fn_with_length("entries", OBJECT_ENTRIES, 1),
            ),
            ("assign", native_fn_with_length("assign", OBJECT_ASSIGN, 2)),
            ("is", native_fn_with_length("is", OBJECT_IS, 2)),
            (
                "hasOwn",
                native_fn_with_length("hasOwn", OBJECT_HAS_OWN_STATIC, 2),
            ),
            ("create", native_fn("create", OBJECT_CREATE)),
            (
                "fromEntries",
                native_fn_with_length("fromEntries", OBJECT_FROM_ENTRIES, 1),
            ),
            (
                "groupBy",
                native_fn_with_length("groupBy", OBJECT_GROUP_BY, 2),
            ),
            ("prototype", object_prototype.clone()),
            (
                "getPrototypeOf",
                native_fn_with_length("getPrototypeOf", OBJECT_GET_PROTO, 1),
            ),
            (
                "setPrototypeOf",
                native_fn_with_length("setPrototypeOf", OBJECT_SET_PROTO, 2),
            ),
            (
                "isExtensible",
                native_fn_with_length("isExtensible", OBJECT_IS_EXTENSIBLE, 1),
            ),
            (
                "preventExtensions",
                native_fn_with_length("preventExtensions", OBJECT_PREVENT_EXTENSIONS, 1),
            ),
            (
                "getOwnPropertyDescriptor",
                native_fn_with_length("getOwnPropertyDescriptor", OBJECT_GET_OWN_DESC, 2),
            ),
            (
                "getOwnPropertyDescriptors",
                native_fn_with_length("getOwnPropertyDescriptors", OBJECT_GET_OWN_DESCS, 1),
            ),
            (
                "defineProperty",
                native_fn_with_length("defineProperty", OBJECT_DEFINE_PROP, 3),
            ),
            (
                "defineProperties",
                native_fn_with_length("defineProperties", OBJECT_DEFINE_PROPS, 2),
            ),
            (
                "getOwnPropertyNames",
                native_fn("getOwnPropertyNames", OBJECT_GET_OWN_NAMES),
            ),
            (
                "getOwnPropertySymbols",
                native_fn("getOwnPropertySymbols", OBJECT_GET_OWN_SYMBOLS),
            ),
            ("freeze", native_fn("freeze", OBJECT_FREEZE)),
            ("isFrozen", native_fn("isFrozen", OBJECT_IS_FROZEN)),
            ("seal", native_fn_with_length("seal", OBJECT_SEAL, 1)),
            (
                "isSealed",
                native_fn_with_length("isSealed", OBJECT_IS_SEALED, 1),
            ),
        ],
    );
    // `%ObjectPrototype%.constructor === Object` (ECMA-262
    // sec-object.prototype.constructor). The prototype object is built before
    // the constructor, so back-fill the link now that `object_constructor`
    // exists. It is a writable, non-enumerable, configurable data property.
    match object_prototype.data() {
        js_runtime::value::ValueData::Object(proto_handle) => {
            proto_handle.borrow_mut().insert_string_property(
                "constructor".to_string(),
                js_runtime::object::PropertyDescriptor::Data {
                    value: object_constructor.clone(),
                    attr: Attribute {
                        writable: true,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        }
        _ => {}
    }
    // `%ObjectPrototype%.valueOf` / `.toString` — REAL non-enumerable methods
    // (ECMA-262 §19.1.3.7 / §19.1.3.6). They are writable, non-enumerable,
    // configurable (the spec attributes for prototype methods). Installing them
    // makes `OrdinaryToPrimitive` find a callable conversion method on every
    // ordinary object through the prototype chain, so the previous
    // `"[object Object]"` fallback in `ordinary_to_primitive` is no longer
    // needed and has been removed.
    if let js_runtime::value::ValueData::Object(proto_handle) = object_prototype.data() {
        let mut proto = proto_handle.borrow_mut();
        let attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        proto.insert_string_property(
            "valueOf".to_string(),
            js_runtime::object::PropertyDescriptor::Data {
                value: native_fn("valueOf", OBJECT_PROTO_VALUE_OF),
                attr,
            },
        );
        proto.insert_string_property(
            "__proto__".to_string(),
            js_runtime::object::PropertyDescriptor::Accessor {
                get: Some(native_fn("get __proto__", OBJECT_PROTO_PROTO_GET)),
                set: Some(native_fn("set __proto__", OBJECT_PROTO_PROTO_SET)),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        proto.insert_string_property(
            "toString".to_string(),
            js_runtime::object::PropertyDescriptor::Data {
                value: native_fn("toString", OBJECT_PROTO_TO_STRING),
                attr,
            },
        );
        proto.insert_string_property(
            "toLocaleString".to_string(),
            js_runtime::object::PropertyDescriptor::Data {
                value: native_fn("toLocaleString", OBJECT_PROTO_TO_LOCALE_STRING),
                attr,
            },
        );
    }
    globals.insert("Object".to_string(), object_constructor);
    globals.insert(
        "Reflect".to_string(),
        tagged_namespace(
            "Reflect",
            vec![
                ("apply", native_fn_with_length("apply", REFLECT_APPLY, 3)),
                (
                    "construct",
                    native_fn_with_length("construct", REFLECT_CONSTRUCT, 2),
                ),
                (
                    "defineProperty",
                    native_fn("defineProperty", REFLECT_DEFINE_PROP),
                ),
                (
                    "deleteProperty",
                    native_fn("deleteProperty", REFLECT_DELETE_PROP),
                ),
                ("get", native_fn("get", REFLECT_GET)),
                (
                    "getOwnPropertyDescriptor",
                    native_fn("getOwnPropertyDescriptor", REFLECT_GET_OWN_DESC),
                ),
                (
                    "getPrototypeOf",
                    native_fn_with_length("getPrototypeOf", REFLECT_GET_PROTO, 1),
                ),
                ("has", native_fn("has", REFLECT_HAS)),
                (
                    "isExtensible",
                    native_fn_with_length("isExtensible", REFLECT_IS_EXTENSIBLE, 1),
                ),
                (
                    "preventExtensions",
                    native_fn_with_length("preventExtensions", REFLECT_PREVENT_EXTENSIONS, 1),
                ),
                ("set", native_fn("set", REFLECT_SET)),
                (
                    "setPrototypeOf",
                    native_fn_with_length("setPrototypeOf", REFLECT_SET_PROTO, 2),
                ),
                ("ownKeys", native_fn("ownKeys", REFLECT_OWN_KEYS)),
            ],
        ),
    );

    globals.insert(
        "JSON".to_string(),
        tagged_namespace(
            "JSON",
            vec![
                (
                    "stringify",
                    native_fn_with_length("stringify", JSON_STRINGIFY, 3),
                ),
                ("parse", native_fn_with_length("parse", JSON_PARSE, 2)),
                ("rawJSON", native_fn_with_length("rawJSON", JSON_RAW_JSON, 1)),
                ("isRawJSON", native_fn_with_length("isRawJSON", JSON_IS_RAW_JSON, 1)),
            ],
        ),
    );

    let array_ctor = native_fn("Array", ARRAY_CTOR);
    install_native_static_methods(
        &array_ctor,
        &[
            ("isArray", ARRAY_IS_ARRAY, 1),
            ("from", ARRAY_FROM, 1),
            ("of", ARRAY_OF, 0),
            ("fromAsync", ARRAY_FROM_ASYNC, 1),
        ],
    );
    globals.insert("Array".to_string(), array_ctor);
    let map_ctor = native_fn("Map", MAP_CTOR);
    install_native_static_methods(&map_ctor, &[("groupBy", MAP_GROUP_BY, 2)]);
    globals.insert("Map".to_string(), map_ctor);
    globals.insert("Set".to_string(), native_fn("Set", SET_CTOR));
    // `C[Symbol.species]` (getter returns `this`) for the species-bearing
    // collection constructors. Attributes: accessor, set undefined,
    // { enumerable: false, configurable: true }.
    {
        for name in ["Array", "Map", "Set"] {
            let Some(constructor) = globals.get(name).and_then(|value| value.as_function()) else {
                continue;
            };
            let species_getter =
                native_fn_with_length("get [Symbol.species]", id::SPECIES_GETTER, 0);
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
    globals.insert("WeakMap".to_string(), native_fn("WeakMap", WEAK_MAP_CTOR));
    globals.insert("WeakSet".to_string(), native_fn("WeakSet", WEAK_SET_CTOR));
    globals.insert(
        "ArrayBuffer".to_string(),
        native_fn_with_length("ArrayBuffer", ARRAY_BUFFER_CTOR, 1),
    );
    globals.insert(
        "SharedArrayBuffer".to_string(),
        native_fn_with_length("SharedArrayBuffer", SHARED_ARRAY_BUFFER_CTOR, 1),
    );
    globals.insert(
        "DataView".to_string(),
        native_fn_with_length("DataView", DATA_VIEW_CTOR, 1),
    );
    for (name, native) in [
        ("Int8Array", INT8_ARRAY_CTOR),
        ("Uint8Array", UINT8_ARRAY_CTOR),
        ("Uint8ClampedArray", UINT8_CLAMPED_ARRAY_CTOR),
        ("Int16Array", INT16_ARRAY_CTOR),
        ("Uint16Array", UINT16_ARRAY_CTOR),
        ("Int32Array", INT32_ARRAY_CTOR),
        ("Uint32Array", UINT32_ARRAY_CTOR),
        ("Float32Array", FLOAT32_ARRAY_CTOR),
        ("Float64Array", FLOAT64_ARRAY_CTOR),
        ("BigInt64Array", BIGINT64_ARRAY_CTOR),
        ("BigUint64Array", BIGUINT64_ARRAY_CTOR),
    ] {
        globals.insert(name.to_string(), native_fn(name, native));
    }
    globals.insert(
        "BigInt".to_string(),
        {
            let bigint_ctor = native_fn_with_length("BigInt", BIGINT_FN, 1);
            install_native_static_methods(
                &bigint_ctor,
                &[
                    ("asIntN", BIGINT_AS_INT_N, 2),
                    ("asUintN", BIGINT_AS_UINT_N, 2),
                ],
            );
            bigint_ctor
        },
    );
    let symbol_ctor = native_fn("Symbol", SYMBOL_FN);
    install_native_static_methods(
        &symbol_ctor,
        &[("for", SYMBOL_FOR, 1), ("keyFor", SYMBOL_KEY_FOR, 1)],
    );
    globals.insert("Symbol".to_string(), symbol_ctor);

    globals.insert("parseInt".to_string(), native_fn("parseInt", PARSE_INT));
    globals.insert(
        "parseFloat".to_string(),
        native_fn("parseFloat", PARSE_FLOAT),
    );
    globals.insert("isNaN".to_string(), native_fn("isNaN", IS_NAN));
    globals.insert("isFinite".to_string(), native_fn("isFinite", IS_FINITE));
    for (name, native) in [
        ("decodeURI", DECODE_URI),
        ("decodeURIComponent", DECODE_URI_COMPONENT),
        ("encodeURI", ENCODE_URI),
        ("encodeURIComponent", ENCODE_URI_COMPONENT),
    ] {
        globals.insert(name.to_string(), native_fn_with_length(name, native, 1));
    }
    let number_ctor = native_fn("Number", NUMBER_FN);
    install_native_static_methods(
        &number_ctor,
        &[
            ("isInteger", NUM_IS_INTEGER, 1),
            ("isFinite", NUM_IS_FINITE, 1),
            ("isNaN", NUM_IS_NAN, 1),
            ("parseInt", NUM_PARSE_INT, 2),
            ("parseFloat", NUM_PARSE_FLOAT, 1),
        ],
    );
    globals.insert("Number".to_string(), number_ctor);
    let string_ctor = native_fn("String", STRING_FN);
    install_native_static_methods(
        &string_ctor,
        &[
            ("fromCharCode", STR_FROM_CHAR_CODE, 1),
            ("fromCodePoint", STR_FROM_CODE_POINT, 1),
            ("raw", STRING_RAW, 1),
        ],
    );
    globals.insert("String".to_string(), string_ctor);
    globals.insert("Boolean".to_string(), native_fn("Boolean", BOOLEAN_FN));
    let promise_ctor = native_fn_with_length("Promise", PROMISE_CTOR, 1);
    install_native_static_methods(
        &promise_ctor,
        &[
            ("resolve", PROMISE_RESOLVE, 1),
            ("reject", PROMISE_REJECT, 1),
            ("all", PROMISE_ALL, 1),
            ("allSettled", PROMISE_ALL_SETTLED, 1),
            ("allKeyed", PROMISE_ALL_KEYED, 1),
            ("allSettledKeyed", PROMISE_ALL_SETTLED_KEYED, 1),
            ("race", PROMISE_RACE, 1),
            ("any", PROMISE_ANY, 1),
            ("try", PROMISE_TRY, 1),
        ],
    );
    globals.insert("Promise".to_string(), promise_ctor);
    let proxy_ctor = native_fn("Proxy", PROXY_CTOR);
    if let Some(function) = proxy_ctor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "revocable".into(),
            js_runtime::object::PropertyDescriptor::Data {
                value: native_fn_with_length("revocable", PROXY_REVOCABLE, 2),
                attr: js_runtime::object::Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    globals.insert("Proxy".to_string(), proxy_ctor);
    let regexp_ctor = native_fn_with_length("RegExp", REGEXP_CTOR, 2);
    // Annex B §22.2.10: legacy statics on the constructor itself — the
    // `$1`…`$9` / `input`(`$_`) / `lastMatch`(`$&`) / `lastParen`(`$+`) /
    // `leftContext`(`$`` `) / `rightContext`(`$'`) accessors backed by the
    // per-realm last-match record. Every alias gets its own accessor function
    // object, exactly as the spec defines them separately; the shared native
    // dispatches on the accessor's own name.
    if let Some(function) = regexp_ctor.as_function() {
        let mut object = function.object.borrow_mut();
        let mut legacy_accessor = |name: &str, writable: bool| {
            let getter_name = format!("get {name}");
            let setter = if writable {
                let mut setter = JsFunction::new(format!("set {name}"), 0, 1);
                setter.native = Some(id::REGEXP_LEGACY_INPUT_SETTER);
                Some(setter)
            } else {
                None
            };
            let mut getter_fn = JsFunction::new(getter_name, 0, 0);
            getter_fn.native = Some(id::REGEXP_LEGACY_GETTER);
            object.insert_string_property(
                name.to_string(),
                PropertyDescriptor::Accessor {
                    get: Some(Value::function(getter_fn)),
                    set: setter.map(Value::function),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
        };
        legacy_accessor("input", true);
        legacy_accessor("$_", true);
        for n in 1..=9 {
            legacy_accessor(&format!("${n}"), false);
        }
        legacy_accessor("lastMatch", false);
        legacy_accessor("$&", false);
        legacy_accessor("lastParen", false);
        legacy_accessor("$+", false);
        legacy_accessor("leftContext", false);
        legacy_accessor("$`", false);
        legacy_accessor("rightContext", false);
        legacy_accessor("$'", false);
    }
    globals.insert("RegExp".to_string(), regexp_ctor);
    let date_ctor = native_fn_with_length("Date", DATE_CTOR, 7);
    if let Some(function) = date_ctor.as_function() {
        let mut object = function.object.borrow_mut();
        for (name, native, length) in [
            ("now", DATE_NOW, 0),
            ("parse", DATE_PARSE, 1),
            ("UTC", DATE_UTC, 7),
        ] {
            object.insert_string_property(
                name.into(),
                js_runtime::object::PropertyDescriptor::Data {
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
    globals.insert("Date".to_string(), date_ctor);
    globals.insert(
        "WeakRef".to_string(),
        native_fn_with_length("WeakRef", WEAK_REF_CTOR, 1),
    );
    globals.insert(
        "FinalizationRegistry".to_string(),
        native_fn_with_length("FinalizationRegistry", FINALIZATION_REGISTRY_CTOR, 1),
    );
    // Error constructors. Each constructor gets its `prototype.constructor`
    // back-link so `err.constructor === TypeError` resolves through the
    // prototype chain (ECMA-262 sec-error.prototype.constructor).
    let error_ctors = [
        ("Error", ERROR_CTOR, 1),
        ("TypeError", TYPE_ERROR_CTOR, 1),
        ("RangeError", RANGE_ERROR_CTOR, 1),
        ("SyntaxError", SYNTAX_ERROR_CTOR, 1),
        ("ReferenceError", REF_ERROR_CTOR, 1),
        ("URIError", URI_ERROR_CTOR, 1),
        ("EvalError", EVAL_ERROR_CTOR, 1),
        ("SuppressedError", SUPPRESSED_ERROR_CTOR, 3),
        ("AggregateError", AGGREGATE_ERROR_CTOR, 2),
    ];
    for (name, ctor_id, length) in error_ctors {
        let ctor = native_fn_with_length(name, ctor_id, length);
        if name == "Error" {
            install_native_static_methods(&ctor, &[("isError", ERROR_IS_ERROR, 1)]);
        }
        if name != "Error" {
            if let (Some(function), Some(error_ctor)) = (ctor.as_function(), globals.get("Error")) {
                function.object.borrow_mut().proto = Some(error_ctor.clone());
            }
        }
        if let Some(proto_value) = ctor
            .as_function()
            .and_then(|f| f.object.borrow().properties.get("prototype").cloned())
        {
            if let js_runtime::object::PropertyDescriptor::Data {
                value: proto_obj, ..
            } = proto_value
            {
                if let js_runtime::value::ValueData::Object(proto_handle) = proto_obj.data() {
                    {
                        let mut prototype = proto_handle.borrow_mut();
                        for (key, value) in [
                            ("constructor", ctor.clone()),
                            ("name", Value::string(name)),
                            ("message", Value::string("")),
                        ] {
                            prototype.properties.insert(
                                key.to_string(),
                                js_runtime::object::PropertyDescriptor::Data {
                                    value,
                                    attr: Attribute {
                                        writable: true,
                                        enumerable: false,
                                        configurable: true,
                                    },
                                },
                            );
                        }
                    }
                    if name == "Error" {
                        // `%ErrorPrototype%.toString` ("name: message") — the
                        // ONLY error toString. Subclass prototypes inherit it
                        // through their [[Prototype]] → `%ErrorPrototype%`
                        // chain, so `TypeError.prototype.toString ===
                        // Error.prototype.toString` holds (a single method, not
                        // a per-subclass clone).
                        proto_handle.borrow_mut().properties.insert(
                            "toString".to_string(),
                            js_runtime::object::PropertyDescriptor::Data {
                                value: native_fn("toString", ERROR_PROTO_TO_STRING),
                                attr: Attribute {
                                    writable: true,
                                    enumerable: false,
                                    configurable: true,
                                },
                            },
                        );
                        // `Error.prototype.stack` accessor (ES2025
                        // error-stack-accessor): the accessor lives ONLY here
                        // — NativeError prototypes inherit it two links up.
                        // (Function [[Prototype]] wiring happens later in
                        // `wire_function_constructor`'s full-object walk.)
                        let getter = native_fn_with_length("get stack", ERROR_STACK_GET, 0);
                        let setter = native_fn_with_length("set stack", ERROR_STACK_SET, 1);
                        proto_handle.borrow_mut().insert_string_property(
                            "stack".to_string(),
                            js_runtime::object::PropertyDescriptor::Accessor {
                                get: Some(getter),
                                set: Some(setter),
                                attr: Attribute {
                                    writable: false,
                                    enumerable: false,
                                    configurable: true,
                                },
                            },
                        );
                        // `%ErrorPrototype%.[[Prototype]]` is
                        // `%ObjectPrototype%` (19.5.2.1).
                        if let Some(object_ctor) = globals.get("Object") {
                            let object_proto =
                                crate::interp::get_property(object_ctor, &Value::string("prototype"));
                            if object_proto.is_object() {
                                proto_handle.borrow_mut().proto = Some(object_proto);
                            }
                        }
                    } else if let Some(error_ctor) = globals.get("Error") {
                        // A subclass prototype's [[Prototype]] is
                        // `%ErrorPrototype%` — toString/constructor resolve
                        // through the chain instead of a cloned own method.
                        let error_proto =
                            crate::interp::get_property(error_ctor, &Value::string("prototype"));
                        if error_proto.is_object() {
                            proto_handle.borrow_mut().proto = Some(error_proto);
                        }
                    }
                    if name == "AggregateError" {
                        if let Some(PropertyDescriptor::Data { attr, .. }) =
                            proto_handle.borrow_mut().properties.get_mut("constructor")
                        {
                            attr.writable = true;
                        }
                        if let Some(function) = ctor.as_function() {
                            if let Some(PropertyDescriptor::Data { attr, .. }) =
                                function.object.borrow_mut().properties.get_mut("prototype")
                            {
                                attr.writable = false;
                                attr.enumerable = false;
                                attr.configurable = false;
                            }
                        }
                    }
                }
            }
        }
        globals.insert(name.to_string(), ctor);
    }
    // Rebuild the name→prototype cache used by `error_ctor` to link instances.
    {
        let mut cache = std::collections::HashMap::new();
        for (name, _, _) in &error_ctors {
            if let Some(ctor) = globals.get(*name) {
                let proto = crate::interp::get_property(ctor, &Value::string("prototype"));
                cache.insert(name.to_string(), proto);
            }
        }
        ERROR_PROTOTYPES.with(|cell| {
            *cell.borrow_mut() = cache;
        });
    }
}

// Thread-local `%ErrorPrototype%` / `%TypeErrorPrototype%` / … objects keyed
// by constructor name, populated by `install_globals` so `error_ctor` can link
// fresh error instances to their correct prototype (so
// `err.constructor === TypeError` resolves). The realm is single-threaded for
// its lifetime, matching the existing `PROTOTYPE` thread-local above.
thread_local! {
    static ERROR_PROTOTYPES: std::cell::RefCell<std::collections::HashMap<String, Value>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static ACTIVE_ERROR_REALM: std::cell::RefCell<Option<std::rc::Weak<std::cell::RefCell<js_runtime::realm::Realm>>>> =
        const { std::cell::RefCell::new(None) };
    /// 所有曾激活过 error-prototype 视图的 realm(Weak:引擎存续期保活)。
    /// TLS 的单槽视图被后一个引擎覆盖时,前一个引擎的 prototypes 仍需
    /// 作为 GC 根存活 —— 否则交替执行期间的 GC 会把挂起引擎的对象
    /// 整体误回收(active 视图是唯一根来源)。
    static ROOTED_ERROR_REALMS: std::cell::RefCell<Vec<std::rc::Weak<std::cell::RefCell<js_runtime::realm::Realm>>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Snapshot the currently bootstrapped realm's native Error prototype map.
/// Ownership is transferred to `Realm::error_prototypes`; the thread-local is
/// retained only as the active view used by legacy free error constructors.
pub(crate) fn snapshot_error_prototypes() -> std::collections::HashMap<String, Value> {
    ensure_error_prototype_gc_roots();
    ERROR_PROTOTYPES.with(|cell| cell.borrow().clone())
}

/// 把 thread-local 的 `ERROR_PROTOTYPES` 注册为 GC 额外精确根。这是
/// Interpreter root provider 覆盖不到的存活面:其 Value 指向的 prototype
/// 对象若不登记,minor/major GC 会把"只被该 TLS 持有"的 prototype 误回收
/// (跨 realm 引擎交替时 Realm 自身不可达,恰是这种情况)。
pub(crate) fn ensure_error_prototype_gc_roots() {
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
pub(crate) fn activate_error_prototypes(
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










/// `JSON.rawJSON ( text )` (ES2025 json-parse-with-source): ToString(text)
/// must be valid JSON denoting a *primitive* (objects and arrays are
/// rejected); the result is a frozen null-prototype `{ rawJSON: text }`
/// object carrying the [[IsRawJSON]] slot.
fn json_raw_json(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let text = args.first().cloned().unwrap_or_else(Value::undefined);
    let json_string: String = match text.data() {
        ValueData::String(value) => value.as_str().to_string(),
        _ => {
            let primitive =
                interp.to_primitive(module, text, crate::interp::ToPrimitiveHint::String)?;
            crate::interp::to_string_of_primitive(&primitive)?
        }
    };
    // Validate against the ECMA-404 grammar; reject objects and arrays.
    let is_primitive = parse_json_intrinsic(json_string.as_str(), None, None)
        .ok()
        .map(|parsed| {
            !parsed.is_object() && !matches!(parsed.data(), ValueData::Object(_))
        })
        .unwrap_or(false);
    if !is_primitive {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("not a valid JSON primitive")],
            "SyntaxError",
        )));
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.is_raw_json = true;
        // OrdinaryObjectCreate(null) + CreateDataPropertyOrThrow +
        // SetIntegrityLevel(frozen): writable/configurable false.
        data.insert_string_property(
            "rawJSON".into(),
            PropertyDescriptor::Data {
                value: Value::string(json_string),
                attr: Attribute {
                    writable: false,
                    enumerable: true,
                    configurable: false,
                },
            },
        );
    }
    Ok(NativeResult::Value(Value::object(object)))
}

fn json_stringify(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let replacer = args.get(1).cloned().unwrap_or_else(Value::undefined);
    // 25.5.2.1 steps 3–4: a callable replacer, or an array-shaped one that
    // supplies an ordered duplicate-free property list.
    let (replacer_function, property_list) = if replacer.is_object() {
        let is_array = interp.is_array_value(&replacer)?;
        if interp.is_callable_value(&replacer)? {
            (Some(replacer.clone()), None)
        } else if is_array {
            (
                None,
                Some(json_replacer_property_list(interp, module, &replacer)?),
            )
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    // Steps 5–8: the gap — a number clamps to ≤10 spaces, a string to its
    // first 10 characters (with String/Number wrapper unwrapping).
    let mut space = args.get(2).cloned().unwrap_or_else(Value::undefined);
    if let ValueData::Object(object) = space.data() {
        // Only String/Number wrapper objects unwrap; any other object leaves
        // the gap empty WITHOUT running user conversion.
        let slot = object.borrow().primitive_slot.clone();
        if let Some(slot) = slot {
            space = slot.value;
        }
    }
    let gap = match space.data() {
        ValueData::Integer(n) => " ".repeat((*n).clamp(0, 10) as usize),
        ValueData::Number(n) => " ".repeat((n.trunc().clamp(0.0, 10.0)) as usize),
        ValueData::String(text) => text.as_str().chars().take(10).collect(),
        _ => String::new(),
    };
    // Step 9: serialize through the «"" → value» wrapper so the top-level
    // value observes the same replacer/toJSON pipeline as nested ones.
    let object_proto = interp.object_prototype();
    let mut context = JsonStringifyContext {
        interp,
        module,
        stack: Vec::new(),
        property_list,
        replacer_function,
        gap,
        indent: String::new(),
    };
    let wrapper = js_runtime::object::ObjectData::new_handle();
    wrapper.borrow_mut().proto = object_proto;
    wrapper.borrow_mut().insert_string_property(
        "".into(),
        PropertyDescriptor::Data {
            value,
            attr: Attribute::writable(),
        },
    );
    let wrapper = Value::object(wrapper);
    Ok(NativeResult::Value(
        match context.serialize_property(&wrapper, "")? {
            Some(serialized) => Value::string(serialized),
            None => Value::undefined(),
        },
    ))
}

struct JsonStringifyContext<'a, 'm> {
    interp: &'a mut Interpreter,
    module: &'a BytecodeGraph<'m>,
    /// Active ancestors only: repeated sibling references are not cycles.
    stack: Vec<js_runtime::object::JsObject>,
    /// Ordered, duplicate-free names supplied by an array replacer.
    property_list: Option<Vec<String>>,
    /// A callable replacer invoked as `Call(replacer, holder, «key, value»)`
    /// before unwrapping.
    replacer_function: Option<Value>,
    /// The indentation unit from the `space` argument ("" disables pretty
    /// printing).
    gap: String,
    /// Current indentation (gap repeated by nesting depth).
    indent: String,
}

fn json_replacer_property_list(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    replacer: &Value,
) -> Result<Vec<String>, InterpError> {
    let length_value =
        interp.get_property_value(module, replacer, &Value::string("length"), replacer)?;
    let length = interp.to_length_value(module, length_value)?;
    let mut names = Vec::new();
    for index in 0..length {
        let item = interp.get_property_value(
            module,
            replacer,
            &Value::string(index.to_string()),
            replacer,
        )?;
        let name = match item.data() {
            ValueData::String(_) | ValueData::Integer(_) | ValueData::Number(_) => {
                Some(crate::interp::to_string_of_primitive(&item)?)
            }
            ValueData::Object(object) => object
                .borrow()
                .primitive_slot
                .as_ref()
                .filter(|slot| {
                    matches!(
                        slot.brand,
                        js_runtime::object::PrimitiveBrand::String
                            | js_runtime::object::PrimitiveBrand::Number
                    )
                })
                .map(|slot| crate::interp::to_string_of_primitive(&slot.value))
                .transpose()?,
            _ => None,
        };
        if let Some(name) = name {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Ok(names)
}

impl JsonStringifyContext<'_, '_> {
    /// `SerializeJSONProperty(state, key, holder)` — the observable Get of
    /// `holder[key]`, then the shared value pipeline.
    fn serialize_property(
        &mut self,
        holder: &Value,
        key: &str,
    ) -> Result<Option<String>, InterpError> {
        let value = self.interp.get_property_value(
            self.module,
            holder,
            &Value::string(key),
            holder,
        )?;
        self.serialize_value(holder, key, &value)
    }

    /// SerializeJSONProperty steps 2–10: the `toJSON` hook (invoked WITH the
    /// property key), the replacer function, primitive unwrapping, and the
    /// type dispatch.
    fn serialize_value(
        &mut self,
        holder: &Value,
        key: &str,
        value: &Value,
    ) -> Result<Option<String>, InterpError> {
        // Step 2: a `toJSON` on an Object or BigInt runs first, with the key.
        // Date.prototype.toJSON routes through this — it performs a
        // number-hint ToPrimitive on the receiver before returning
        // toISOString(), so the user hook observes the conversion order.
        let value = match value.data() {
            ValueData::Object(_) | ValueData::BigInt(_) => {
                let to_json = self.interp.get_property_value(
                    self.module,
                    value,
                    &Value::string("toJSON"),
                    value,
                )?;
                if to_json.is_function() {
                    self.interp.call_value(
                        self.module,
                        to_json,
                        vec![Value::string(key)],
                        value.clone(),
                    )?
                } else {
                    value.clone()
                }
            }
            _ => value.clone(),
        };
        // Step 3: the replacer function observes (key, value) with the holder
        // as its receiver.
        let value = match &self.replacer_function {
            Some(replacer) => self.interp.call_value(
                self.module,
                replacer.clone(),
                vec![Value::string(key), value.clone()],
                holder.clone(),
            )?,
            None => value,
        };
        // Step 4: unwrap Number/String/Boolean wrapper objects.
        let value = if let ValueData::Object(object) = value.data() {
            let slot = object.borrow().primitive_slot.clone();
            match slot {
                Some(slot) => slot.value,
                None => value,
            }
        } else {
            value
        };
        // ES2025 json-parse-with-source: an [[IsRawJSON]] object serializes
        // verbatim as its `rawJSON` string (the only way a BigInt can appear
        // in JSON.stringify output).
        if let ValueData::Object(handle) = value.data() {
            if handle.borrow().is_raw_json {
                let raw = self.interp.get_property_value(
                    self.module,
                    &value,
                    &Value::string("rawJSON"),
                    &value,
                )?;
                if let ValueData::String(raw) = raw.data() {
                    return Ok(Some(raw.to_string()));
                }
            }
        }
        Ok(match value.data() {
            ValueData::Null => Some("null".to_string()),
            ValueData::Boolean(value) => Some(value.to_string()),
            ValueData::Integer(value) => Some(value.to_string()),
            ValueData::Number(value) => Some(if value.is_nan() || value.is_infinite() {
                "null".to_string()
            } else {
                json_number(*value)
            }),
            ValueData::String(value) => Some(json_quote(value.as_str())),
            ValueData::BigInt(_) => {
                // Step 8: a BigInt that did not come from rawJSON throws.
                return Err(InterpError::Throw(error_ctor(
                    &Value::undefined(),
                    &[Value::string("Do not know how to serialize a BigInt")],
                    "TypeError",
                )));
            }
            ValueData::Undefined | ValueData::Function(..) | ValueData::Symbol(_) => None,
            ValueData::Generator(_, _) => None,
            ValueData::Object(_) => {
                let object = crate::interp::obj_as_object(&value)
                    .expect("Object branch holds an object")
                    .clone();
                let is_array = self.interp.is_array_value(&value)?;
                Some(self.serialize_object_ex(object, is_array)?)
            }
        })
    }

    fn serialize_object_ex(
        &mut self,
        object: js_runtime::object::JsObject,
        is_array: bool,
    ) -> Result<String, InterpError> {
        if self
            .stack
            .iter()
            .any(|ancestor| Gc::ptr_eq(ancestor, &object))
        {
            return Err(InterpError::Throw(error_ctor(
                &Value::undefined(),
                &[Value::string("Converting circular structure to JSON")],
                "TypeError",
            )));
        }
        self.stack.push(object.clone());
        let result = if is_array {
            self.serialize_array(&object)
        } else {
            self.serialize_ordinary_object(&object)
        };
        self.stack.pop();
        result
    }

    fn serialize_array(
        &mut self,
        object: &js_runtime::object::JsObject,
    ) -> Result<String, InterpError> {
        let receiver = Value::object(object.clone());
        // Observable `Get(array, "length")` + ToLength (a Proxy's handler or
        // a length accessor runs here).
        let length_value = self.interp.get_property_value(
            self.module,
            &receiver,
            &Value::string("length"),
            &receiver,
        )?;
        let length = self.interp.to_length_value(self.module, length_value)?;
        let saved_indent = self.indent.clone();
        self.indent = format!("{}{}", self.indent, self.gap);
        let mut parts = Vec::with_capacity(length);
        for index in 0..length {
            let key = index.to_string();
            let element = self.interp.get_property_value(
                self.module,
                &receiver,
                &Value::string(key.clone()),
                &receiver,
            )?;
            parts.push(
                self.serialize_value(&receiver, &key, &element)?
                    .unwrap_or_else(|| "null".to_string()),
            );
        }
        self.indent = saved_indent;
        Ok(if parts.is_empty() {
            "[]".to_string()
        } else if self.gap.is_empty() {
            format!("[{}]", parts.join(","))
        } else {
            let step = format!("{}{}", self.indent, self.gap);
            format!(
                "[\n{}\n{}]",
                parts
                    .iter()
                    .map(|part| format!("{step}{part}"))
                    .collect::<Vec<_>>()
                    .join(",\n"),
                self.indent
            )
        })
    }

    fn serialize_ordinary_object(
        &mut self,
        object: &js_runtime::object::JsObject,
    ) -> Result<String, InterpError> {
        let uses_property_list = self.property_list.is_some();
        let receiver = Value::object(object.clone());
        let keys = match &self.property_list {
            Some(property_list) => property_list.clone(),
            None => {
                // EnumerableOwnPropertyNames(value, key) through the
                // observable [[OwnPropertyKeys]] / [[GetOwnProperty]] pair —
                // a Proxy's traps run.
                let all_keys = self.interp.own_property_keys(self.module, &receiver)?;
                let mut keys = Vec::new();
                for key in all_keys {
                    let PropertyKey::String(name) = key else { continue };
                    let is_enumerable = self
                        .interp
                        .get_own_property(self.module, &receiver, &PropertyKey::String(name.clone()))?
                        .is_some_and(|descriptor| descriptor.enumerable());
                    if is_enumerable {
                        keys.push(name);
                    }
                }
                keys
            }
        };
        let saved_indent = self.indent.clone();
        self.indent = format!("{}{}", self.indent, self.gap);
        let mut parts = Vec::new();
        for name in keys {
            let _ = uses_property_list;
            let property = self.interp.get_property_value(
                self.module,
                &receiver,
                &Value::string(name.as_str()),
                &receiver,
            )?;
            if let Some(serialized) = self.serialize_value(&receiver, &name, &property)? {
                // With a non-empty gap the key/value separator is ": ".
                let separator = if self.gap.is_empty() { ":" } else { ": " };
                parts.push(format!("{}{}{}", json_quote(&name), separator, serialized));
            }
        }
        self.indent = saved_indent;
        Ok(if parts.is_empty() {
            "{}".to_string()
        } else if self.gap.is_empty() {
            format!("{{{}}}", parts.join(","))
        } else {
            let step = format!("{}{}", self.indent, self.gap);
            format!(
                "{{\n{}\n{}}}",
                parts
                    .iter()
                    .map(|part| format!("{step}{part}"))
                    .collect::<Vec<_>>()
                    .join(",\n"),
                self.indent
            )
        })
    }
}

fn json_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}


fn json_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

// ---- Error constructors ---------------------------------------------------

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
fn define_non_enumerable_data(obj: &Value, key: &str, value: Value) {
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

pub(crate) fn active_error_prototype(name: &str) -> Option<Value> {
    ERROR_PROTOTYPES.with(|cell| cell.borrow().get(name).cloned())
}

/// AggregateError(errors, message, options). Allocation/prototype selection is
/// performed by the caller before this algorithm when invoked through
/// [[Construct]]; a direct call supplies the active realm intrinsic prototype.
/// Observable work follows the spec order: message, cause, then IteratorToList.
pub(crate) fn aggregate_error_create(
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
fn error_ctor_observable(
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
fn error_stack_get(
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
fn error_stack_set(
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

fn is_error_class(class: &str) -> bool {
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
pub(crate) fn error_ctor_name(native: u16) -> Option<&'static str> {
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
fn suppressed_error_ctor_observable(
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

fn suppressed_error_ctor(this: &Value, args: &[Value]) -> Value {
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


/// Build a fresh Test262Error object carrying `message`.
fn test262_error(msg: &str) -> Value {
    let obj = Value::object(js_runtime::object::ObjectData::new_handle());
    crate::interp::set_property(&obj, &Value::string("name"), Value::string("Test262Error"));
    crate::interp::set_property(&obj, &Value::string("message"), Value::string(msg));
    obj
}


/// `assert.sameValue` / `assert.notSameValue`. `negate` selects the latter.
fn assert_same_value(args: &[Value], negate: bool) -> Result<NativeResult, InterpError> {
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

fn assert_truthy(args: &[Value]) -> Result<NativeResult, InterpError> {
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
fn assert_throws(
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
    // Type check: prefer the native instanceof table; fall back to name match
    // (covers Test262Error / EvalError / URIError / user-defined throws).
    let type_ok = instanceof_check(&thrown, &ctor)
        || match (thrown_name(&thrown), &expected_name) {
            (Some(got), Some(want)) => got == *want,
            _ => false,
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
fn thrown_name(v: &Value) -> Option<String> {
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
fn done(interp: &mut Interpreter, args: &[Value]) -> Result<NativeResult, InterpError> {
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
fn length_to_number(value: &Value) -> f64 {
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
fn length_to_bound(length: &Value) -> usize {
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
fn compare_array_values(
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
fn compare_array_native(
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
fn assert_compare_array(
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

/// Install the test262 harness globals (`assert`, `Test262Error`, `$DONE`,
/// `$262.AbstractModuleSource`) into a realm's global map. Not installed in a
/// plain realm — the runtime conformance runner opts in.
///
/// `$262` is the host-defined object described by `test262/INTERPRETING.md`.
/// Only the `AbstractModuleSource` property is populated today (the only
/// property the source-phase-import tests exercise); other `$262` facets remain
/// to be added.
pub fn install_test262_harness(realm: &mut js_runtime::realm::Realm) {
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
    let done_value = native_fn("$DONE", DONE);
    // Global `compareArray` (the boolean-valued helper); `assert.compareArray`
    // wraps it to throw on mismatch.
    let compare_array_value = native_fn("compareArray", COMPARE_ARRAY);
    let is_primitive_value = native_fn_with_length("isPrimitive", TEST262_IS_PRIMITIVE, 1);
    let format_simple_value =
        native_fn_with_length("formatSimpleValue", TEST262_FORMAT_SIMPLE_VALUE, 1);
    let is_negative_zero = native_fn_with_length("isNegativeZero", TEST262_IS_NEGATIVE_ZERO, 1);
    let print_value = native_fn("print", CONSOLE_LOG);

    // `%AbstractModuleSource%`: host-only constructor surfaced as
    // `$262.AbstractModuleSource` per INTERPRETING.md. It is intentionally NOT
    // installed on the global object.
    let abstract_module_source = native_fn("AbstractModuleSource", ABSTRACT_MODULE_SOURCE_CTOR);
    let dollar_262 = js_runtime::object::ObjectData::new_handle();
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

    globals.insert("assert".to_string(), assert_value.clone());
    globals.insert("Test262Error".to_string(), test262_error_value.clone());
    globals.insert("$DONE".to_string(), done_value.clone());
    globals.insert("$262".to_string(), dollar_262_value.clone());
    globals.insert("compareArray".to_string(), compare_array_value.clone());
    globals.insert("isPrimitive".to_string(), is_primitive_value.clone());
    globals.insert("formatSimpleValue".to_string(), format_simple_value.clone());
    globals.insert("isNegativeZero".to_string(), is_negative_zero.clone());
    globals.insert("print".to_string(), print_value.clone());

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
            "$DONE".into(),
            js_runtime::object::PropertyDescriptor::data(done_value),
        );
        obj.properties.insert(
            "$262".into(),
            js_runtime::object::PropertyDescriptor::data(dollar_262_value),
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
            "print".into(),
            js_runtime::object::PropertyDescriptor::data(print_value),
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
fn module_source_identity() -> js_runtime::object::ConstructorIdentity {
    use id::*;
    js_runtime::object::ConstructorIdentity {
        module_instance: None,
        code: js_runtime::code::CodeId::NULL,
        function_id: 0,
        native_id: Some(ABSTRACT_MODULE_SOURCE_CTOR),
    }
}

/// Create a fresh ModuleSource object tagged with the `%AbstractModuleSource%`
/// constructor identity. Used by the module host to populate each runtime
/// module's `module_source_cell`, which source-phase imports bind to.
pub fn new_module_source(proto: Option<Value>) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    // A real prototype chain (not the legacy `constructor_chain` identity
    // table): the interpreter intrinsics block links this prototype to
    // `$262.AbstractModuleSource.prototype`, so
    // `moduleSource instanceof $262.AbstractModuleSource` resolves through
    // OrdinaryHasInstance's prototype walk.
    object.borrow_mut().proto = proto;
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

fn json_parse(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let input = args.first().cloned().unwrap_or_else(Value::undefined);
    let primitive = interp.to_primitive(module, input, crate::interp::ToPrimitiveHint::String)?;
    let source = crate::interp::to_string_of_primitive(&primitive)?;
    let unfiltered = parse_json_intrinsic(
        &source,
        interp.array_prototype(),
        interp.object_prototype(),
    )
    .map_err(|error| {
        InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(error)],
            "SyntaxError",
        ))
    })?;
    // 25.5.2.2 step 4: a callable reviver runs InternalizeJSONProperty over
    // the «"" → unfiltered» wrapper. json-parse-with-source: the reviver
    // receives a third `context` argument carrying each primitive's original
    // source text.
    let reviver = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if !reviver.is_function() {
        return Ok(NativeResult::Value(unfiltered));
    }
    let (_unfiltered_unused, source_tree) = parse_json_with_source_tree(
        &source,
        interp.array_prototype(),
        interp.object_prototype(),
    )
    .map_err(|error| {
        InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(error)],
            "SyntaxError",
        ))
    })?;
    let object_proto = interp.object_prototype();
    let root = js_runtime::object::ObjectData::new_handle();
    root.borrow_mut().proto = object_proto;
    root.borrow_mut().insert_string_property(
        "".into(),
        PropertyDescriptor::Data {
            value: unfiltered,
            attr: Attribute::writable(),
        },
    );
    let root = Value::object(root);
    let internalized =
        internalize_json_property(interp, module, &root, "", &reviver, &source_tree)?;
    Ok(NativeResult::Value(internalized))
}

/// InternalizeJSONProperty (25.5.2.2.1): a post-order walk. Children are
/// internalized first (deleting keys whose reviver returned `undefined`),
/// then the reviver itself observes each `(name, value)` pair with the
/// holder as receiver.
fn internalize_json_property(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    holder: &Value,
    name: &str,
    reviver: &Value,
    node: &std::rc::Rc<JsonSourceNode>,
) -> Result<Value, InterpError> {
    let value = interp.get_property_value(module, holder, &Value::string(name), holder)?;
    let value = if value.is_object() {
        let is_array = interp.is_array_value(&value)?;
        if is_array {
            // Observable length read + ToLength (Proxy handlers run).
            let length_value = interp.get_property_value(
                module,
                &value,
                &Value::string("length"),
                &value,
            )?;
            let length = interp.to_length_value(module, length_value)?;
            let mut index = 0usize;
            while index < length {
                let key = index.to_string();
                let child_node = node
                    .children
                    .iter()
                    .find(|(child, _)| *child == key)
                    .map(|(_, child)| child.clone())
                    .unwrap_or_else(|| {
                        std::rc::Rc::new(JsonSourceNode { source: None, children: Vec::new() })
                    });
                let new_element = internalize_json_property(
                    interp,
                    module,
                    &value,
                    &key,
                    reviver,
                    &child_node,
                )?;
                if new_element.is_undefined() {
                    // `Perform ? val.[[Delete]](P)` — a `false` result (a
                    // non-configurable property) is silently ignored.
                    let _ = interp.delete_property_value(
                        module,
                        &value,
                        &Value::string(key.clone()),
                    )?;
                } else {
                    // `Perform ? CreateDataProperty(val, P, newElement)` — no
                    // OrThrow: a rejected definition (a non-configurable
                    // existing property) is silently ignored.
                    let rejected = interp
                        .get_own_property(module, &value, &PropertyKey::from_str(key.as_str()))?
                        .is_some_and(|descriptor| !descriptor.configurable());
                    if !rejected {
                        let _ = interp.create_data_property(
                            module,
                            &value,
                            &PropertyKey::from_str(key.as_str()),
                            new_element,
                        )?;
                    }
                }
                index += 1;
            }
        } else {
            // EnumerableOwnPropertyNames(value, key) — Proxy-aware.
            let object = crate::interp::obj_as_object(&value)
                .expect("checked above")
                .clone();
            let keys = object
                .borrow_mut()
                .own_property_keys_ordered()
                .into_iter()
                .filter_map(|key| match key {
                    PropertyKey::String(name) => Some(name),
                    PropertyKey::Symbol(_) => None,
                })
                .collect::<Vec<_>>();
            for key in keys {
                let is_enumerable = interp
                    .get_own_property(module, &value, &PropertyKey::from_str(key.as_str()))?
                    .is_some_and(|descriptor| descriptor.enumerable());
                if !is_enumerable {
                    continue;
                }
                let child_node = node
                    .children
                    .iter()
                    .find(|(child, _)| *child == key)
                    .map(|(_, child)| child.clone())
                    .unwrap_or_else(|| {
                        std::rc::Rc::new(JsonSourceNode { source: None, children: Vec::new() })
                    });
                let new_element = internalize_json_property(
                    interp,
                    module,
                    &value,
                    &key,
                    reviver,
                    &child_node,
                )?;
                if new_element.is_undefined() {
                    // `Perform ? val.[[Delete]](P)` — a `false` result (a
                    // non-configurable property) is silently ignored.
                    let _ = interp.delete_property_value(
                        module,
                        &value,
                        &Value::string(key.clone()),
                    )?;
                } else {
                    // `Perform ? CreateDataProperty(val, P, newElement)` — no
                    // OrThrow: a rejected definition (a non-configurable
                    // existing property) is silently ignored.
                    let rejected = interp
                        .get_own_property(module, &value, &PropertyKey::from_str(key.as_str()))?
                        .is_some_and(|descriptor| !descriptor.configurable());
                    if !rejected {
                        let _ = interp.create_data_property(
                            module,
                            &value,
                            &PropertyKey::from_str(key.as_str()),
                            new_element,
                        )?;
                    }
                }
            }
        }
        value
    } else {
        value
    };
    // json-parse-with-source: the reviver's third argument carries the
    // primitive's original source text (containers get an empty context).
    let context = js_runtime::object::ObjectData::new_handle();
    context.borrow_mut().proto = interp.object_prototype();
    if let Some(source) = &node.source {
        context.borrow_mut().insert_string_property(
            "source".into(),
            PropertyDescriptor::Data {
                value: Value::string(source.clone()),
                attr: Attribute::writable(),
            },
        );
    }
    interp.call_value(
        module,
        reviver.clone(),
        vec![Value::string(name), value, Value::object(context)],
        holder.clone(),
    )
}

/// Parse a JSON text into a [`Value`] using the engine's intrinsic JSON parser
/// (`%JSON.parse%` semantics, minus the realm-global lookup). Host module
/// loading calls this so a synthetic JSON Module Record's default export is
/// produced by the intrinsic, never by a runtime `JSON.parse(...)` property
/// access a dependency could have mutated (`ParseJSONModule`). `array_proto` /
/// `object_proto` link the result to the realm's own prototypes. Mirrors
/// `%JSON.parse%`: a trailing non-whitespace character is an error.
pub fn parse_json_intrinsic(
    source: &str,
    array_proto: Option<Value>,
    object_proto: Option<Value>,
) -> Result<Value, String> {
    let mut parser = JsonParser {
        chars: source.chars().collect(),
        pos: 0,
        array_proto,
        object_proto,
    };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos < parser.chars.len() {
        return Err("trailing content".into());
    }
    Ok(value)
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
    /// `%ArrayPrototype%` linked onto parsed arrays.
    array_proto: Option<Value>,
    /// `%ObjectPrototype%` linked onto parsed objects.
    object_proto: Option<Value>,
}

/// A node of the json-parse-with-source parallel tree: the parsed value's
/// original source text (primitives only) plus named children.
struct JsonSourceNode {
    source: Option<String>,
    children: Vec<(String, std::rc::Rc<JsonSourceNode>)>,
}

/// Parse `source` into `(value, source_node)` — the value tree is built by
/// the ordinary parser; the source tree records each primitive's literal
/// text and each container's named children, in document order, so a
/// reviver's `context` argument can expose `source`.
fn parse_json_with_source_tree(
    source: &str,
    array_proto: Option<Value>,
    object_proto: Option<Value>,
) -> Result<(Value, std::rc::Rc<JsonSourceNode>), String> {
    let mut parser = JsonParser {
        chars: source.chars().collect(),
        pos: 0,
        array_proto,
        object_proto,
    };
    let node = parser.parse_source_node()?;
    parser.skip_ws();
    if parser.pos != parser.chars.len() {
        return Err("unexpected trailing characters".into());
    }
    // The value tree must come from the ordinary parser over the SAME text;
    // rebuild by running parse_json_intrinsic (positions already validated).
    let value = parse_json_intrinsic(
        source,
        parser.array_proto.clone(),
        parser.object_proto.clone(),
    )?;
    Ok((value, node))
}

impl JsonParser {
    fn parse_source_node(&mut self) -> Result<std::rc::Rc<JsonSourceNode>, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => {
                self.bump();
                let mut children = Vec::new();
                self.skip_ws();
                if self.peek() == Some('}') {
                    self.bump();
                    return Ok(std::rc::Rc::new(JsonSourceNode {
                        source: None,
                        children,
                    }));
                }
                loop {
                    self.skip_ws();
                    let name = self.parse_string()?;
                    self.skip_ws();
                    if self.bump() != Some(':') {
                        return Err("expected ':'".into());
                    }
                    let child = self.parse_source_node()?;
                    children.push((name, child));
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => continue,
                        Some('}') => break,
                        _ => return Err("expected ',' or '}'".into()),
                    }
                }
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: None,
                    children,
                }))
            }
            Some('[') => {
                self.bump();
                let mut children = Vec::new();
                self.skip_ws();
                if self.peek() == Some(']') {
                    self.bump();
                    return Ok(std::rc::Rc::new(JsonSourceNode {
                        source: None,
                        children,
                    }));
                }
                let mut index = 0usize;
                loop {
                    let child = self.parse_source_node()?;
                    children.push((index.to_string(), child));
                    index += 1;
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => continue,
                        Some(']') => break,
                        _ => return Err("expected ',' or ']'".into()),
                    }
                }
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: None,
                    children,
                }))
            }
            Some('"') => {
                let start = self.pos;
                let value = self.parse_string()?;
                let _ = value;
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: Some(self.chars[start..self.pos].iter().collect()),
                    children: Vec::new(),
                }))
            }
            Some('t') => self.source_lit("true"),
            Some('f') => self.source_lit("false"),
            Some('n') => self.source_lit("null"),
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let start = self.pos;
                let value = self.parse_number()?;
                let _ = value;
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: Some(self.chars[start..self.pos].iter().collect()),
                    children: Vec::new(),
                }))
            }
            _ => Err("unexpected token".into()),
        }
    }

    fn source_lit(&mut self, lit: &str) -> Result<std::rc::Rc<JsonSourceNode>, String> {
        let start = self.pos;
        let value = self.parse_lit(lit, Value::undefined())?;
        let _ = value;
        Ok(std::rc::Rc::new(JsonSourceNode {
            source: Some(self.chars[start..self.pos].iter().collect()),
            children: Vec::new(),
        }))
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }
    fn skip_ws(&mut self) {
        while matches!(
            self.peek(),
            Some(' ') | Some('\t') | Some('\n') | Some('\r')
        ) {
            self.pos += 1;
        }
    }
    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => self.parse_string().map(Value::string),
            Some('t') => self.parse_lit("true", Value::boolean(true)),
            Some('f') => self.parse_lit("false", Value::boolean(false)),
            Some('n') => self.parse_lit("null", Value::null()),
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            _ => Err("unexpected token".into()),
        }
    }
    fn parse_lit(&mut self, lit: &str, val: Value) -> Result<Value, String> {
        for lc in lit.chars() {
            if self.bump() != Some(lc) {
                return Err(format!("expected {}", lit));
            }
        }
        Ok(val)
    }
    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        if self.peek() == Some('.') {
            self.bump();
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<f64>()
            .map(|n| {
                if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 {
                    Value::integer(n as i32)
                } else {
                    Value::number(n)
                }
            })
            .map_err(|_| "invalid number".into())
    }
    fn parse_string(&mut self) -> Result<String, String> {
        self.bump(); // opening quote
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err("unterminated string".into()),
                Some('"') => break,
                Some('\\') => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000C}'),
                    Some('u') => {
                        let mut code = 0u32;
                        for _ in 0..4 {
                            let c = self.bump().ok_or("bad unicode escape")?;
                            code = code * 16 + c.to_digit(16).ok_or("bad hex")?;
                        }
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    _ => return Err("bad escape".into()),
                },
                Some(c) => out.push(c),
            }
        }
        Ok(out)
    }
    fn parse_array(&mut self) -> Result<Value, String> {
        self.bump(); // [
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(make_array(items, self.array_proto.clone()));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bump() {
                Some(',') => {
                    self.skip_ws();
                }
                Some(']') => break,
                _ => return Err("expected , or ]".into()),
            }
        }
        Ok(make_array(items, self.array_proto.clone()))
    }
    fn parse_object(&mut self) -> Result<Value, String> {
        self.bump(); // {
        self.skip_ws();
        let handle = js_runtime::object::ObjectData::new_handle();
        handle.borrow_mut().proto = self.object_proto.clone();
        let obj = Value::object(handle);
        if self.peek() == Some('}') {
            self.bump();
            return Ok(obj);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(':') {
                return Err("expected :".into());
            }
            let val = self.parse_value()?;
            crate::interp::set_property(&obj, &Value::string(key), val);
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some('}') => break,
                _ => return Err("expected , or }".into()),
            }
        }
        Ok(obj)
    }
}

// ---- Number prototype + statics ----






















fn test262_regexp_build_string(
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



fn get_method(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
    symbol: js_runtime::value::JsSymbol,
) -> Result<Option<Value>, InterpError> {
    let method = interp.get_property_value(module, value, &Value::symbol(symbol), value)?;
    if method.is_nullish() {
        return Ok(None);
    }
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "symbol protocol method is not callable",
        )));
    }
    Ok(Some(method))
}




























/// ToObject (ECMA-262 §7.1.18).
///
/// - `null` / `undefined` → TypeError.
/// - Objects (Object/Function/Generator) → returned unchanged.
/// - Number/String/Boolean/Symbol/BigInt primitives → boxed into a wrapper
///   object carrying the NON-REFLECTABLE `primitive_slot` internal slot (its
///   value returned by the family's `valueOf`); `valueOf`/`toString` are
///   inherited from the matching prototype. String wrappers additionally
///   expose indexed character data properties plus `length` (real own
///   enumerable properties), so `CopyDataProperties` and `[[OwnPropertyKeys]]`
///   observe them exactly like a spec string exotic object.
///
/// Wrapper `[[Prototype]]` resolves to the matching realm intrinsic
/// (`%NumberPrototype%` / `%BooleanPrototype%` / `%SymbolPrototype%` /
/// `%BigIntPrototype%` / `%StringPrototype%`) via [`wrapper_proto`], so
/// `Object(1) instanceof Number` walks the real prototype chain. The
/// `primitive_slot` is the load-bearing field read by `valueOf`/`toString` and
/// boxing-aware algorithms.
pub fn to_object(value: &Value, realm: &js_runtime::realm::Realm) -> Result<Value, InterpError> {
    match value.data() {
        ValueData::Null | ValueData::Undefined => Err(InterpError::Throw(type_error_value(
            "Cannot convert undefined or null to object",
        ))),
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(_, _) => {
            Ok(value.clone())
        }
        ValueData::Integer(i) => Ok(box_primitive(
            "Number",
            Value::integer(*i),
            Vec::new(),
            wrapper_proto(realm, "Number"),
        )),
        ValueData::Number(n) => Ok(box_primitive(
            "Number",
            Value::number(*n),
            Vec::new(),
            wrapper_proto(realm, "Number"),
        )),
        ValueData::Boolean(b) => Ok(box_primitive(
            "Boolean",
            Value::boolean(*b),
            Vec::new(),
            wrapper_proto(realm, "Boolean"),
        )),
        ValueData::Symbol(symbol) => Ok(box_primitive(
            "Symbol",
            Value::symbol(symbol.clone()),
            Vec::new(),
            wrapper_proto(realm, "Symbol"),
        )),
        ValueData::BigInt(b) => Ok(box_primitive(
            "BigInt",
            Value::bigint(b.clone()),
            Vec::new(),
            wrapper_proto(realm, "BigInt"),
        )),
        ValueData::String(s) => {
            // A String wrapper exposes `length` and indexed code-unit data
            // properties, mirroring a string exotic object. We materialize them
            // up front so `[[OwnPropertyKeys]]` / `CopyDataProperties` work
            // without a boxing-aware special case in every reader.
            let mut indexed: Vec<(String, PropertyDescriptor)> = Vec::with_capacity(s.len() + 1);
            for (index, code_unit) in s.code_units().iter().enumerate() {
                indexed.push((
                    index.to_string(),
                    PropertyDescriptor::Data {
                        value: Value::string(JsString::from_code_units(vec![*code_unit])),
                        attr: Attribute {
                            writable: false,
                            enumerable: true,
                            configurable: false,
                        },
                    },
                ));
            }
            indexed.push((
                "length".to_string(),
                PropertyDescriptor::Data {
                    value: Value::integer(s.len() as i32),
                    attr: Attribute::read_only(),
                },
            ));
            Ok(box_primitive(
                "String",
                Value::string(s.clone()),
                indexed,
                wrapper_proto(realm, "String"),
            ))
        }
    }
}

/// Build a primitive wrapper object: `class` is the [[Class]], `primitive` is
/// stored in the NON-REFLECTABLE `primitive_slot` internal slot (invisible to
/// `getOwnPropertyNames` / `[]` access; read only by the family's brand-checked
/// `valueOf`/`toString`), and `[[Prototype]]` is wired to the matching realm
/// intrinsic so the wrapper inherits those methods. `indexed` pairs are
/// installed as ordinary own data properties (used by the String wrapper for
/// `length` + char indices — those ARE real enumerable properties).
fn box_primitive(
    class: &'static str,
    primitive: Value,
    indexed: Vec<(String, PropertyDescriptor)>,
    proto: Option<Value>,
) -> Value {
    let handle = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = handle.borrow_mut();
        b.class = class;
        b.proto = proto;
        // The [[XxxData]] internal slot — non-reflectable, family-branded.
        b.primitive_slot = Some(js_runtime::object::PrimitiveSlot {
            brand: brand_for_class(class).expect("box_primitive: known family"),
            value: primitive,
        });
        for (name, descriptor) in indexed {
            b.insert_string_property(name, descriptor);
        }
    }
    Value::object(handle)
}

/// Resolve the wrapper `[[Prototype]]` for a primitive class to the realm's
/// matching intrinsic prototype (`%NumberPrototype%`, `%BooleanPrototype%`,
/// `%SymbolPrototype%`, `%BigIntPrototype%`, `%StringPrototype%`). Returns
/// `None` when the intrinsic is not yet bootstrapped, leaving the wrapper with
/// no explicit prototype (the ordinary property-walk fallback).
fn wrapper_proto(realm: &js_runtime::realm::Realm, class: &str) -> Option<Value> {
    let proto = match class {
        "Number" => &realm.number_proto,
        "Boolean" => &realm.boolean_proto,
        "Symbol" => &realm.symbol_proto,
        "BigInt" => &realm.bigint_proto,
        "String" => &realm.string_proto,
        _ => return None,
    };
    proto.as_ref().map(|handle| Value::object(handle.clone()))
}

// ---- builtin @@iterator installation -------------------------------------
//
// Array/String iterator creation and the shared internal-slot `next` method.























































#[cfg(test)]
mod to_object_tests {
    use super::*;

    fn realm() -> js_runtime::realm::Realm {
        // A realm always carries a real, non-zero engine id; forge one for the
        // unit test (the value is irrelevant to `to_object`).
        let id = js_runtime::code::RealmId::from_raw(1).expect("non-zero test realm id");
        js_runtime::realm::Realm::new(id)
    }

    #[test]
    fn null_and_undefined_throw() {
        assert!(matches!(
            to_object(&Value::null(), &realm()),
            Err(InterpError::Throw(_))
        ));
        assert!(matches!(
            to_object(&Value::undefined(), &realm()),
            Err(InterpError::Throw(_))
        ));
    }

    #[test]
    fn objects_return_unchanged() {
        let o = Value::object(js_runtime::object::ObjectData::new_handle());
        let boxed = to_object(&o, &realm()).unwrap();
        assert!(boxed.is_object());
    }

    #[test]
    fn number_primitive_boxes_with_primitive_value() {
        let boxed = to_object(&Value::integer(42), &realm()).unwrap();
        let handle = match boxed.data() {
            ValueData::Object(o) => o.clone(),
            _ => panic!("expected an object"),
        };
        let b = handle.borrow();
        assert_eq!(b.class, "Number");
        // The [[NumberData]] internal slot is NON-reflectable: not a property.
        assert!(b.properties.get("[[PrimitiveValue]]").is_none());
        let pv_int = b.primitive_slot.as_ref().map(|slot| {
            assert_eq!(slot.brand, js_runtime::object::PrimitiveBrand::Number);
            match slot.value.data() {
                ValueData::Integer(i) => Some(*i),
                _ => None,
            }
        });
        assert_eq!(pv_int, Some(Some(42)));
    }

    #[test]
    fn boolean_primitive_boxes() {
        let boxed = to_object(&Value::boolean(true), &realm()).unwrap();
        let b = match boxed.data() {
            ValueData::Object(o) => o.borrow().class.to_string(),
            _ => panic!("expected an object"),
        };
        assert_eq!(b, "Boolean");
    }

    #[test]
    fn string_primitive_exposes_length_and_indices() {
        let boxed = to_object(&Value::string("hi"), &realm()).unwrap();
        let handle = match boxed.data() {
            ValueData::Object(o) => o.clone(),
            _ => panic!("expected an object"),
        };
        let b = handle.borrow();
        let len = b.properties.get("length").and_then(|d| match d {
            PropertyDescriptor::Data { value, .. } => match value.data() {
                ValueData::Integer(i) => Some(*i),
                _ => None,
            },
            _ => None,
        });
        assert_eq!(len, Some(2));
        let c0 = b.properties.get("0").cloned();
        assert!(matches!(c0, Some(PropertyDescriptor::Data { .. })));
    }
}

#[cfg(test)]
mod validate_and_apply_tests {
    use super::*;
    use js_runtime::object::ObjectData;

    fn fresh_obj() -> JsObject {
        ObjectData::new_handle()
    }

    /// Tests use fully-specified data descriptors: every data/attribute field
    /// present, no get/set (which would make `desc_is_accessor` true).
    fn all_present() -> Presence {
        Presence {
            value: true,
            writable: true,
            get: false,
            set: false,
            enumerable: true,
            configurable: true,
        }
    }

    #[test]
    fn define_new_data_property_succeeds() {
        // The legacy bug: defining a brand-new property returned "incompatible".
        let obj = fresh_obj();
        let desc = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute::writable(),
        };
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("x"),
            desc,
            Presence {
                value: true,
                writable: true,
                get: false,
                set: false,
                enumerable: true,
                configurable: true,
            },
            true,
        )
        .unwrap();
        let b = obj.borrow();
        let installed = b.properties.get("x").cloned();
        assert!(matches!(installed, Some(PropertyDescriptor::Data { .. })));
    }

    #[test]
    fn define_new_on_non_extensible_throws() {
        let obj = fresh_obj();
        obj.borrow_mut().non_extensible = true;
        let desc = PropertyDescriptor::data(Value::integer(1));
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("x"),
            desc,
            Presence {
                value: true,
                writable: true,
                get: false,
                set: false,
                enumerable: true,
                configurable: true,
            },
            false,
        );
        assert!(matches!(res, Err(InterpError::Throw(_))));
    }

    #[test]
    fn redefine_non_configurable_value_with_same_value_ok() {
        let obj = fresh_obj();
        let initial = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            initial,
            all_present(),
            true,
        )
        .unwrap();
        // Same value, same attrs -> OK.
        let same = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            same,
            all_present(),
            true,
        );
        assert!(res.is_ok());
    }

    #[test]
    fn change_non_configurable_value_throws() {
        let obj = fresh_obj();
        let initial = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            initial,
            all_present(),
            true,
        )
        .unwrap();
        let attempt = PropertyDescriptor::Data {
            value: Value::integer(2),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            attempt,
            all_present(),
            true,
        );
        assert!(matches!(res, Err(InterpError::Throw(_))));
    }

    #[test]
    fn data_to_accessor_transition_on_configurable_ok() {
        let obj = fresh_obj();
        let initial = PropertyDescriptor::data(Value::integer(1));
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            initial,
            all_present(),
            true,
        )
        .unwrap();
        let accessor = PropertyDescriptor::accessor(Some(Value::undefined()), None);
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            accessor,
            Presence {
                get: true,
                set: true,
                enumerable: true,
                configurable: true,
                ..Presence::default()
            },
            true,
        );
        assert!(res.is_ok());
        assert!(obj.borrow().properties.get("k").unwrap().is_accessor());
    }
}

#[cfg(test)]
mod define_property_tests {
    use super::*;
    use js_runtime::object::ObjectData;

    fn fully_specified_data() -> Presence {
        Presence {
            value: true,
            writable: true,
            get: false,
            set: false,
            enumerable: true,
            configurable: true,
        }
    }

    #[test]
    fn object_define_property_defines_new_property() {
        let handle = ObjectData::new_handle();
        validate_and_apply_property_descriptor(
            &handle,
            PropertyKey::String("x".into()),
            PropertyDescriptor::Data {
                value: Value::integer(7),
                attr: Attribute::writable(),
            },
            fully_specified_data(),
            true,
        )
        .unwrap();
        assert!(handle.borrow().properties.contains_key("x"));
    }

    #[test]
    fn new_property_rejects_non_extensible_target() {
        let target = ObjectData::new_handle();
        let result = validate_and_apply_property_descriptor(
            &target,
            PropertyKey::String("y".into()),
            PropertyDescriptor::Data {
                value: Value::integer(1),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
            Presence {
                value: true,
                ..Presence::default()
            },
            false,
        );
        assert!(matches!(result, Err(InterpError::Throw(_))));
    }

    #[test]
    fn generic_descriptor_preserves_accessor_category() {
        let target = js_runtime::object::ObjectData::new_handle();
        let getter = native_fn("get x", id::OBJECT_PROTO_VALUE_OF);
        target.borrow_mut().insert_string_property(
            "x".into(),
            PropertyDescriptor::Accessor {
                get: Some(getter.clone()),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        validate_and_apply_property_descriptor(
            &target,
            PropertyKey::String("x".into()),
            PropertyDescriptor::Data {
                value: Value::undefined(),
                attr: Attribute {
                    writable: false,
                    enumerable: true,
                    configurable: false,
                },
            },
            Presence {
                enumerable: true,
                ..Presence::default()
            },
            true,
        )
        .unwrap();
        let descriptor = target.borrow().properties.get("x").cloned().unwrap();
        assert!(descriptor.enumerable());
        match descriptor {
            PropertyDescriptor::Accessor { get: Some(get), .. } => {
                assert!(same_value(&get, &getter));
            }
            _ => panic!("generic descriptor changed accessor into data property"),
        }
    }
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
