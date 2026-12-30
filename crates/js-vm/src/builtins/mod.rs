//! Built-in instance methods (Array, String) implemented as native functions.
//!
//! Each method has a stable id; [`builtin_method_id`] resolves `(receiver, name)`
//! to an id so `GetProp` can return a bound native. The [`Builtin`] dispatcher
//! implements [`NativeFn`] and matches on the id. Callback-taking methods
//! (`map`/`filter`/`forEach`) are deferred — they need native→JS sub-dispatch.

use crate::interp::{
    make_array, make_array_with_length, obj_as_object, to_string,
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
mod agent;
use agent::agent_method;
pub use agent::install_agent;
mod atomics;
mod error;
mod proxy;
mod function;
mod disposable;
mod shadow_realm;
mod json;
mod test262;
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
pub(crate) mod intl;
mod temporal;
pub use dispatch::*;
pub use atomics::*;
pub use error::*;
pub use proxy::*;
pub use function::*;
pub use disposable::*;
pub use shadow_realm::*;
pub use json::*;
pub use test262::*;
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
    None
}

thread_local! {
    /// Per-NativeId singleton function values for the virtual builtin-method
    /// fast path (`builtin_method_id`). Constructing a `JsFunction` costs ~10
    /// allocations (function box + object handle + prototype + three
    /// property inserts); property lookups used to pay that on EVERY hit.
    /// The table holds GC objects and is registered as an extra GC root
    /// (lazily, once) — without it the next collection would free live
    /// singleton functions.
    static NATIVE_METHOD_SINGLETONS: std::cell::RefCell<Vec<Option<Value>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Return (constructing and caching on first use) the shared function Value
/// for a builtin method id. The `name` comes from the property lookup that
/// missed, which for a given id is always the same method-name string.
pub fn builtin_method_value(id: u16, name: &str) -> Value {
    if std::env::var_os("JS_NO_SINGLETON").is_some() {
        let mut function = JsFunction::new(name.to_owned(), 0, 1);
        function.native = Some(id);
        return Value::function(function);
    }
    if let Some(value) = NATIVE_METHOD_SINGLETONS.with(|table| {
        table.borrow().get(id as usize).and_then(|slot| slot.clone())
    }) {
        return value;
    }
    let mut function = JsFunction::new(name.to_owned(), 0, 1);
    function.native = Some(id);
    let value = Value::function(function);
    // Register the table as a GC root exactly once, before first insert.
    thread_local! {
        static ROOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !ROOTED.replace(true) {
        js_runtime::gc::heap::add_extra_root_tracer(|visitor| {
            // Shared borrows only here: construction's exclusive borrow
            // never overlaps a GC safepoint (automatic GC needs
            // native_depth == 0, and the constructing caller still holds
            // the value on its stack).
            NATIVE_METHOD_SINGLETONS.with(|table| {
                for slot in table.borrow().iter().flatten() {
                    visitor.visit_value(slot);
                }
            });
        });
    }
    NATIVE_METHOD_SINGLETONS.with(|table| {
        let mut table = table.borrow_mut();
        if table.len() <= id as usize {
            table.resize(id as usize + 1, None);
        }
        table[id as usize] = Some(value.clone());
    });
    value
}

/// Resolve a method name on a receiver to a builtin id, if any.
pub fn builtin_method_id(this: &Value, name: &str) -> Option<u16> {
    use id::*;
    match this.data() {        ValueData::Function(..) => Some(match name {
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
        ValueData::Object(o) if o.borrow().is_exotic_array() => Some(match name {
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















/// Create `%WeakRefPrototype%` and replace the constructor's generic
/// placeholder with the non-writable intrinsic prototype property required by
/// WeakRef. Instances carry their target only in `ObjectData.weak_ref_target`.



/// Create the realm's `%RegExpPrototype%`, wire `%RegExp%.prototype`, and
/// install the brand-sensitive execution methods as ordinary prototype
/// properties. Literal and constructor-created regexps share this handle.




























































































































































































































































































































































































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
            .filter(|object| object.borrow().array_buffer().is_some())
            .cloned()
            .ok_or_else(|| {
                InterpError::Throw(type_error_value("DataView buffer is not an ArrayBuffer"))
            })?;
        let storage = buffer_object.borrow().array_buffer().cloned().unwrap();
        let byte_offset = match args.get(1) {
            Some(value) => interp.to_index_value(modules, value.clone())?,
            None => 0,
        };
        if storage.borrow().detached {
            return Err(InterpError::Throw(type_error_value(
                "cannot create a DataView over a detached ArrayBuffer",
            )));
        }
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
            data.set_data_view(Some(js_runtime::object::DataViewData {
                viewed_buffer: buffer_object,
                storage,
                byte_offset,
                fixed_byte_length,
            }));
        }
        return Ok(Some(Value::object(object)));
    }
    if native == DATE_CTOR {
        let value = date_value_from_args(interp, modules, args)?;
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.class = "Date";
            data.set_date_value(Some(value));
            let prototype = crate::interp::get_property(callee, &Value::string("prototype"));
            data.proto = obj_as_object(&prototype).cloned().map(Value::object);
        }
        return Ok(Some(Value::object(object)));
    }
    if native == TEMPORAL_PLAIN_DATE_CTOR {
        let year = to_integer_with_truncation(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        if !year.is_finite() || year < i32::MIN as f64 || year > i32::MAX as f64 {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainDate fields are outside the supported range",
            )));
        }
        let month = to_integer_with_truncation(
            interp,
            modules,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?;
        if !month.is_finite() || month < 0.0 || month > u8::MAX as f64 {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainDate fields are outside the supported range",
            )));
        }
        let day = to_integer_with_truncation(
            interp,
            modules,
            args.get(2).cloned().unwrap_or_else(Value::undefined),
        )?;
        if !day.is_finite() || day < 0.0 || day > u8::MAX as f64 {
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
        let month = to_integer_with_truncation(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        if !month.is_finite() || month <= 0.0 || month > u8::MAX as f64 {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainMonthDay fields are outside the supported range",
            )));
        }
        let day = to_integer_with_truncation(
            interp,
            modules,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?;
        if !day.is_finite() || day <= 0.0 || day > u8::MAX as f64 {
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
        let year = to_integer_with_truncation(
            interp,
            modules,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        if !year.is_finite() || year < i32::MIN as f64 || year > i32::MAX as f64 {
            return Err(InterpError::Throw(range_error_value(
                "Temporal.PlainYearMonth fields are outside the supported range",
            )));
        }
        let month = to_integer_with_truncation(
            interp,
            modules,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?;
        if !month.is_finite() || month <= 0.0 || month > u8::MAX as f64 {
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
                *field = to_integer_with_truncation(interp, modules, value)?;
            }
            // Validate each coerced field immediately (the spec's
            // ToIntegerWithTruncation + RegulateISODate rejects an out-of-range
            // value as soon as it is produced, before later args are coerced).
            let invalid = if index == 0 {
                !field.is_finite() || *field < i32::MIN as f64 || *field > i32::MAX as f64
            } else if (1..=5).contains(&index) {
                !field.is_finite() || *field < 0.0 || *field > u8::MAX as f64
            } else {
                !field.is_finite() || *field < 0.0 || *field > u16::MAX as f64
            };
            if invalid {
                return Err(InterpError::Throw(range_error_value(
                    "Temporal.PlainDateTime fields are outside the supported range",
                )));
            }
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
                *field = to_integer_with_truncation(interp, modules, value)?;
            }
            // Validate each coerced field immediately (an out-of-range value
            // throws before later args are coerced).
            let invalid = if index < 3 {
                !field.is_finite() || *field < 0.0 || *field > u8::MAX as f64
            } else {
                !field.is_finite() || *field < 0.0 || *field > u16::MAX as f64
            };
            if invalid {
                return Err(InterpError::Throw(range_error_value(
                    "Temporal.PlainTime fields are outside the supported range",
                )));
            }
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
        b.set_primitive_slot(Some(js_runtime::object::PrimitiveSlot {
            brand: brand_for_class(class).expect("construct_builtin: known family"),
            value: primitive.clone(),
        }));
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

/// CompletePropertyDescriptor. Proxy `[[GetOwnProperty]]` exposes a complete
/// descriptor even when the trap result omitted fields; data and accessor
/// descriptors have different completion sets.

/// IsCompatiblePropertyDescriptor, kept on the same validation path as
/// ordinary `[[DefineOwnProperty]]`. The temporary ordinary object makes the
/// check side-effect-free while preventing the compatibility rules from
/// drifting into a second implementation.
























































































































/// Install the global builtins (`console`, `Math`, `Object`, `JSON`, `Array`,
/// `parseInt`, `Number`, …) into the realm's global map.
pub fn install_globals(globals: &mut rustc_hash::FxHashMap<String, Value>) {
    use id::*;
    globals.insert("undefined".to_string(), Value::undefined());
    globals.insert("NaN".to_string(), Value::number(f64::NAN));
    globals.insert("Infinity".to_string(), Value::number(f64::INFINITY));
    globals.insert("eval".to_string(), native_fn_with_length("eval", EVAL, 1));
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
            native_fn_with_length("hasOwnProperty", OBJECT_HAS_OWN, 1),
        ),
        (
            "propertyIsEnumerable",
            native_fn_with_length("propertyIsEnumerable", OBJECT_PROP_ENUM, 1),
        ),
        (
            "isPrototypeOf",
            native_fn_with_length("isPrototypeOf", OBJECT_PROTO_IS_PROTOTYPE_OF, 1),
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
            ("create", native_fn_with_length("create", OBJECT_CREATE, 2)),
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
                native_fn_with_length("getOwnPropertyNames", OBJECT_GET_OWN_NAMES, 1),
            ),
            (
                "getOwnPropertySymbols",
                native_fn_with_length("getOwnPropertySymbols", OBJECT_GET_OWN_SYMBOLS, 1),
            ),
            ("freeze", native_fn_with_length("freeze", OBJECT_FREEZE, 1)),
            ("isFrozen", native_fn_with_length("isFrozen", OBJECT_IS_FROZEN, 1)),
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
    // §20.1.1: the `Object` constructor function's length is 1 — redefined as a
    // fresh own property (native functions' length is non-writable).
    if let Some(function) = object_constructor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "length".into(),
            PropertyDescriptor::Data {
                value: Value::integer(1),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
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
                    native_fn_with_length("defineProperty", REFLECT_DEFINE_PROP, 3),
                ),
                (
                    "deleteProperty",
                    native_fn_with_length("deleteProperty", REFLECT_DELETE_PROP, 2),
                ),
                ("get", native_fn_with_length("get", REFLECT_GET, 2)),
                (
                    "getOwnPropertyDescriptor",
                    native_fn_with_length("getOwnPropertyDescriptor", REFLECT_GET_OWN_DESC, 2),
                ),
                (
                    "getPrototypeOf",
                    native_fn_with_length("getPrototypeOf", REFLECT_GET_PROTO, 1),
                ),
                ("has", native_fn_with_length("has", REFLECT_HAS, 2)),
                (
                    "isExtensible",
                    native_fn_with_length("isExtensible", REFLECT_IS_EXTENSIBLE, 1),
                ),
                (
                    "preventExtensions",
                    native_fn_with_length("preventExtensions", REFLECT_PREVENT_EXTENSIONS, 1),
                ),
                ("set", native_fn_with_length("set", REFLECT_SET, 3)),
                (
                    "setPrototypeOf",
                    native_fn_with_length("setPrototypeOf", REFLECT_SET_PROTO, 2),
                ),
                ("ownKeys", native_fn_with_length("ownKeys", REFLECT_OWN_KEYS, 1)),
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

    let array_ctor = native_fn_with_length("Array", ARRAY_CTOR, 1);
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
        ("Float16Array", FLOAT16_ARRAY_CTOR),
        ("Float32Array", FLOAT32_ARRAY_CTOR),
        ("Float64Array", FLOAT64_ARRAY_CTOR),
        ("BigInt64Array", BIGINT64_ARRAY_CTOR),
        ("BigUint64Array", BIGUINT64_ARRAY_CTOR),
    ] {
        globals.insert(name.to_string(), native_fn_with_length(name, native, 3));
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
    // These are immutable own data properties. Materialize them once so
    // reflection, assignment, enumeration and ordinary reads agree.
    {
        use js_runtime::{value::JsSymbol, object::{Attribute, PropertyDescriptor}};
        let f = symbol_ctor.as_function().unwrap();
        let mut object=f.object.borrow_mut();
        for (name,symbol) in [
            ("toStringTag", JsSymbol::to_string_tag()),
            ("iterator", JsSymbol::iterator()),
            ("asyncIterator", JsSymbol::async_iterator()),
            ("toPrimitive", JsSymbol::to_primitive()),
            ("unscopables", JsSymbol::unscopables()),
            ("dispose", JsSymbol::dispose()),
            ("asyncDispose", JsSymbol::async_dispose()),
            ("hasInstance", JsSymbol::has_instance()),
            ("species", JsSymbol::species()),
            ("isConcatSpreadable", JsSymbol::is_concat_spreadable()),
            ("match", JsSymbol::r#match()),
            ("matchAll", JsSymbol::match_all()),
            ("replace", JsSymbol::replace()),
            ("search", JsSymbol::search()),
            ("split", JsSymbol::split()),
        ] {
            object.insert_string_property(name.into(),PropertyDescriptor::Data {
                value:Value::symbol(symbol),attr:Attribute::read_only(),
            });
        }
    }
    globals.insert("Symbol".to_string(), symbol_ctor);

    // Number.parseInt/parseFloat ARE the global intrinsics — the SAME builtin
    // object (§21.1.2.10/.11 initial values), so create once, install twice.
    let parse_int_fn = native_fn_with_length("parseInt", PARSE_INT, 2);
    let parse_float_fn = native_fn_with_length("parseFloat", PARSE_FLOAT, 1);
    globals.insert("parseInt".to_string(), parse_int_fn.clone());
    globals.insert("parseFloat".to_string(), parse_float_fn.clone());
    globals.insert(
        "isNaN".to_string(),
        native_fn_with_length("isNaN", IS_NAN, 1),
    );
    globals.insert(
        "isFinite".to_string(),
        native_fn_with_length("isFinite", IS_FINITE, 1),
    );
    for (name, native) in [
        ("decodeURI", DECODE_URI),
        ("decodeURIComponent", DECODE_URI_COMPONENT),
        ("encodeURI", ENCODE_URI),
        ("encodeURIComponent", ENCODE_URI_COMPONENT),
    ] {
        globals.insert(name.to_string(), native_fn_with_length(name, native, 1));
    }
    let number_ctor = native_fn_with_length("Number", NUMBER_FN, 1);
    install_native_static_methods(
        &number_ctor,
        &[
            ("isInteger", NUM_IS_INTEGER, 1),
            ("isFinite", NUM_IS_FINITE, 1),
            ("isNaN", NUM_IS_NAN, 1),
            ("isSafeInteger", NUM_IS_SAFE_INTEGER, 1),
        ],
    );
    // Same intrinsic object as the global parseInt/parseFloat.
    let number_ctor_object = number_ctor.as_function().unwrap().object.clone();
    number_ctor_object.borrow_mut().insert_string_property(
        "parseInt".to_string(),
        PropertyDescriptor::Data {
            value: parse_int_fn,
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    number_ctor_object.borrow_mut().insert_string_property(
        "parseFloat".to_string(),
        PropertyDescriptor::Data {
            value: parse_float_fn,
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    globals.insert("Number".to_string(), number_ctor);
    let string_ctor = native_fn_with_length("String", STRING_FN, 1);
    install_native_static_methods(
        &string_ctor,
        &[
            ("fromCharCode", STR_FROM_CHAR_CODE, 1),
            ("fromCodePoint", STR_FROM_CODE_POINT, 1),
            ("raw", STRING_RAW, 1),
        ],
    );
    globals.insert("String".to_string(), string_ctor);
    globals.insert("Boolean".to_string(), native_fn_with_length("Boolean", BOOLEAN_FN, 1));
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
    let proxy_ctor = native_fn_with_length("Proxy", PROXY_CTOR, 2);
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
        // Explicitly installed Test262 hosts may provide their own assertion
        // library. Retain a native harness constructor installed before the
        // first script when rebuilding the per-realm prototype table.
        if let Some(ctor) = globals.get("Test262Error") {
            let proto = crate::interp::get_property(ctor, &Value::string("prototype"));
            cache.insert("Test262Error".into(), proto);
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
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..) => {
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
            Value::bigint(js_runtime::value::bigint_ref(b).clone()),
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
        b.set_primitive_slot(Some(js_runtime::object::PrimitiveSlot {
            brand: brand_for_class(class).expect("box_primitive: known family"),
            value: primitive,
        }));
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
        let pv_int = b.primitive_slot().map(|slot| {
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

/// Release the active view of realm intrinsics before the worker's final GC.
pub(crate) fn clear_agent_caches() {
    NATIVE_METHOD_SINGLETONS.with(|table| table.borrow_mut().clear());
    ERROR_PROTOTYPES.with(|table| table.borrow_mut().clear());
    ACTIVE_ERROR_REALM.with(|slot| *slot.borrow_mut() = None);
}
