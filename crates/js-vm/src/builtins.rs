//! Built-in instance methods (Array, String) implemented as native functions.
//!
//! Each method has a stable id; [`builtin_method_id`] resolves `(receiver, name)`
//! to an id so `GetProp` can return a bound native. The [`Builtin`] dispatcher
//! implements [`NativeFn`] and matches on the id. Callback-taking methods
//! (`map`/`filter`/`forEach`) are deferred — they need native→JS sub-dispatch.

use crate::interp::{
    array_get, array_len, make_array, obj_as_object, to_string, BytecodeGraph, InterpError,
    Interpreter, NativeFn, NativeResult,
};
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

/// Builtin method ids (must follow the generator ids 0..=2 in `default_natives`).
pub mod id {
    pub const ARR_PUSH: u16 = 3;
    pub const ARR_POP: u16 = 4;
    pub const ARR_SHIFT: u16 = 5;
    pub const ARR_JOIN: u16 = 6;
    pub const ARR_SLICE: u16 = 7;
    pub const ARR_CONCAT: u16 = 8;
    pub const ARR_INDEX_OF: u16 = 9;
    pub const ARR_INCLUDES: u16 = 10;
    pub const ARR_REVERSE: u16 = 11;
    pub const STR_CHAR_AT: u16 = 12;
    pub const STR_CHAR_CODE_AT: u16 = 13;
    pub const STR_SLICE: u16 = 14;
    pub const STR_SUBSTRING: u16 = 15;
    pub const STR_INDEX_OF: u16 = 16;
    pub const STR_INCLUDES: u16 = 17;
    pub const STR_UPPER: u16 = 18;
    pub const STR_LOWER: u16 = 19;
    pub const STR_TRIM: u16 = 20;
    pub const STR_REPEAT: u16 = 21;
    pub const STR_SPLIT: u16 = 22;
    pub const STR_CONCAT: u16 = 23;
    pub const ARR_MAP: u16 = 24;
    pub const ARR_FILTER: u16 = 25;
    pub const ARR_FOR_EACH: u16 = 26;
    pub const ARR_REDUCE: u16 = 27;
    pub const ARR_FIND: u16 = 28;
    pub const ARR_SOME: u16 = 29;
    pub const ARR_EVERY: u16 = 30;
    // Globals: console, Math, Object, JSON, coercion, etc.
    pub const CONSOLE_LOG: u16 = 31;
    pub const CONSOLE_ERROR: u16 = 32;
    pub const CONSOLE_WARN: u16 = 33;
    pub const MATH_MAX: u16 = 34;
    pub const MATH_MIN: u16 = 35;
    pub const MATH_ABS: u16 = 36;
    pub const MATH_FLOOR: u16 = 37;
    pub const MATH_CEIL: u16 = 38;
    pub const MATH_ROUND: u16 = 39;
    pub const MATH_SQRT: u16 = 40;
    pub const MATH_POW: u16 = 41;
    pub const MATH_SIGN: u16 = 42;
    pub const OBJECT_KEYS: u16 = 43;
    pub const OBJECT_VALUES: u16 = 44;
    pub const OBJECT_ENTRIES: u16 = 45;
    pub const OBJECT_ASSIGN: u16 = 46;
    pub const JSON_STRINGIFY: u16 = 47;
    pub const PARSE_INT: u16 = 48;
    pub const PARSE_FLOAT: u16 = 49;
    pub const IS_NAN: u16 = 50;
    pub const IS_FINITE: u16 = 51;
    pub const NUMBER_FN: u16 = 52;
    pub const STRING_FN: u16 = 53;
    pub const BOOLEAN_FN: u16 = 54;
    pub const ARRAY_IS_ARRAY: u16 = 55;
    pub const ARR_SORT: u16 = 56;
    pub const ARR_FLAT: u16 = 57;
    pub const ARR_FILL: u16 = 58;
    pub const ARR_AT: u16 = 59;
    pub const STR_PAD_START: u16 = 60;
    pub const STR_PAD_END: u16 = 61;
    pub const STR_STARTS_WITH: u16 = 62;
    pub const STR_ENDS_WITH: u16 = 63;
    pub const STR_REPLACE: u16 = 64;
    pub const STR_AT: u16 = 65;
    pub const ERROR_CTOR: u16 = 66;
    pub const TYPE_ERROR_CTOR: u16 = 67;
    pub const RANGE_ERROR_CTOR: u16 = 68;
    pub const SYNTAX_ERROR_CTOR: u16 = 69;
    pub const REF_ERROR_CTOR: u16 = 70;
    pub const JSON_PARSE: u16 = 71;
    pub const NUM_TO_FIXED: u16 = 72;
    pub const NUM_TO_STRING: u16 = 73;
    pub const NUM_IS_INTEGER: u16 = 74;
    pub const NUM_IS_FINITE: u16 = 75;
    pub const NUM_IS_NAN: u16 = 76;
    pub const NUM_PARSE_INT: u16 = 77;
    pub const NUM_PARSE_FLOAT: u16 = 78;
    pub const STR_TRIM_START: u16 = 79;
    pub const STR_TRIM_END: u16 = 80;
    pub const STR_FROM_CHAR_CODE: u16 = 81;
    pub const STR_CODE_POINT_AT: u16 = 82;
    pub const REGEX_TEST: u16 = 83;
    pub const REGEX_EXEC: u16 = 84;
    pub const STR_MATCH: u16 = 85;
    pub const STR_SEARCH: u16 = 86;
    // test262 harness (assert.*, Test262Error, $DONE). Installed on demand via
    // `install_test262_harness`, not present in a plain realm.
    pub const TEST262_ERROR_CTOR: u16 = 87;
    pub const ASSERT_SAME_VALUE: u16 = 88;
    pub const ASSERT_NOT_SAME_VALUE: u16 = 89;
    pub const ASSERT_THROWS: u16 = 90;
    pub const DONE: u16 = 91;
    pub const PROMISE_CTOR: u16 = 92;
    pub const PROMISE_RESOLVE: u16 = 93;
    pub const PROMISE_REJECT: u16 = 94;
    pub const PROMISE_THEN: u16 = 95;
    pub const PROMISE_CATCH: u16 = 96;
    pub const PROMISE_RESOLVING_FULFILL: u16 = 97;
    pub const PROMISE_RESOLVING_REJECT: u16 = 98;
    pub const ARRAY_CTOR: u16 = 99;
    pub const MAP_CTOR: u16 = 100;
    pub const SET_CTOR: u16 = 101;
    pub const WRAPPER_VALUE_OF: u16 = 102;
    pub const SYMBOL_FN: u16 = 103;
    pub const SYMBOL_TO_STRING: u16 = 104;
    pub const FUNCTION_CALL: u16 = 105;
    pub const OBJECT_HAS_OWN: u16 = 106;
    pub const OBJECT_PROP_ENUM: u16 = 107;
    pub const OBJECT_GET_PROTO: u16 = 108;
    pub const OBJECT_SET_PROTO: u16 = 109;
    pub const OBJECT_IS_EXTENSIBLE: u16 = 110;
    pub const OBJECT_PREVENT_EXTENSIONS: u16 = 111;
    pub const OBJECT_GET_OWN_DESC: u16 = 112;
    pub const OBJECT_DEFINE_PROP: u16 = 113;
    pub const OBJECT_GET_OWN_NAMES: u16 = 114;
    pub const OBJECT_GET_OWN_SYMBOLS: u16 = 115;
    pub const OBJECT_FREEZE: u16 = 116;
    pub const OBJECT_IS_FROZEN: u16 = 117;
    pub const REFLECT_DEFINE_PROP: u16 = 118;
    pub const REFLECT_DELETE_PROP: u16 = 119;
    pub const REFLECT_HAS: u16 = 120;
    pub const REFLECT_PREVENT_EXTENSIONS: u16 = 121;
    pub const REFLECT_SET: u16 = 122;
    pub const REFLECT_OWN_KEYS: u16 = 123;
    pub const REFLECT_GET: u16 = 124;
    pub const ASSERT: u16 = 125;
    pub const FUNCTION_BIND: u16 = 126;
    pub const EVAL: u16 = 127;
    pub const OBJECT_CREATE: u16 = 128;
    pub const OBJECT_LOOKUP_GETTER: u16 = 129;
    pub const OBJECT_LOOKUP_SETTER: u16 = 130;
    pub const OBJECT_CTOR: u16 = 131;
    pub const PROMISE_ALL: u16 = 132;
    pub const PROXY_CTOR: u16 = 133;
    /// Test262 host surface: `%AbstractModuleSource%`. Installed on demand via
    /// `install_test262_harness` (as `$262.AbstractModuleSource`), not present
    /// in a plain realm. Objects exposed by source-phase imports carry this
    /// constructor identity so `x instanceof $262.AbstractModuleSource` holds.
    pub const ABSTRACT_MODULE_SOURCE_CTOR: u16 = 134;
    /// `%ArrayPrototype%.values` / `%StringPrototype%[Symbol.iterator]`.
    pub const ARRAY_PROTO_ITERATOR: u16 = 135;
    pub const STRING_PROTO_ITERATOR: u16 = 136;
    /// Shared `next` implementation for Array/String/Map/Set iterators. State
    /// lives in ObjectData.iterator, never in reflectable properties.
    pub const INDEX_ITERATOR_NEXT: u16 = 137;
    /// Legacy generic `valueOf`/`toString` ids (no longer installed on any
    /// prototype — superseded by the per-family `*_PROTO_VALUE_OF` /
    /// `*_PROTO_TO_STRING` natives, which carry the family brand). The dispatch
    /// arms remain as correct generic readers (return the `primitive_slot` of a
    /// wrapper receiver) in case a stale function object still references them.
    pub const WRAPPER_PROTO_VALUE_OF: u16 = 138;
    pub const WRAPPER_PROTO_TO_STRING: u16 = 139;
    /// `%ThrowTypeError%` — the shared accessor function used as both the getter
    /// and setter of the unmapped arguments-object `callee` / `caller` own
    /// accessors (§10.4.4.6 / OrdinaryCallBindArguments). Any call throws
    /// `TypeError`.
    pub const THROW_TYPE_ERROR: u16 = 140;
    /// `%SuppressedError%` (Explicit Resource Management): an error that
    /// aggregates a disposer error over an already-pending completion.
    pub const SUPPRESSED_ERROR_CTOR: u16 = 141;
    /// Internal wrapper for an `await using` resource that fell back to a
    /// *synchronous* `@@dispose`. ECMA-262 GetDisposeMethod: an async `await
    /// using` falls back to `@@dispose` and MUST NOT await the disposer's return
    /// value, but a synchronous throw from it still rejects the async disposal
    /// state machine. The wrapper synchronously calls the real disposer: on
    /// success it returns the raw value (the async branch awaits it via the
    /// usual mechanism); on a synchronous throw it returns a rejected Promise so
    /// the throw seeds the `%SuppressedError%` aggregation chain. The bound
    /// disposer is carried in `bound_object`.
    pub const SYNC_DISPOSE_FALLBACK: u16 = 142;
    /// Global `compareArray(actual, expected)` — the test262 harness helper
    /// returning a Boolean (equal length + element-wise SameValue). Exposed both
    /// as a global and as the comparison core of `assert.compareArray`.
    pub const COMPARE_ARRAY: u16 = 143;
    /// `assert.compareArray(actual, expected[, message])` — throws Test262Error
    /// unless `compareArray(actual, expected)` is true.
    pub const ASSERT_COMPARE_ARRAY: u16 = 144;
    /// `%AsyncFromSyncIteratorPrototype%.next` — wraps the sync iterator's
    /// `next()` result in an `AsyncFromSyncIteratorContinuation` promise.
    pub const ASYNC_FROM_SYNC_NEXT: u16 = 145;
    /// `%AsyncFromSyncIteratorPrototype%.return`.
    pub const ASYNC_FROM_SYNC_RETURN: u16 = 146;
    /// `%AsyncFromSyncIteratorPrototype%.throw`.
    pub const ASYNC_FROM_SYNC_THROW: u16 = 147;
    /// The `F` function passed to `Invoke(valueWrapperPromise, "then", « F »)`
    /// inside `AsyncFromSyncIteratorContinuation`: maps the awaited value `v`
    /// to `CreateIterResultObject(v, done)`. Bound with `done` as `bound_args`.
    pub const ASYNC_FROM_SYNC_VALUE_HANDLER: u16 = 148;
    /// `%AsyncIteratorPrototype%[Symbol.asyncIterator]` — the identity method
    /// (returns `this`), ECMA-262 27.1.4.2.
    pub const ASYNC_ITERATOR_IDENTITY: u16 = 149;
    /// `%ObjectPrototype%.valueOf` — ECMA-262 §19.1.3.7: returns `ToObject(this
    /// value)` (for an object receiver, `this` itself). Installed as a REAL
    /// non-enumerable method on `%ObjectPrototype%` so `OrdinaryToPrimitive` finds
    /// a callable `valueOf` on every ordinary object through the prototype chain.
    pub const OBJECT_PROTO_VALUE_OF: u16 = 150;
    /// `%ObjectPrototype%.toString` — ECMA-262 §19.1.3.6: returns
    /// `` `[object <tag>]` ``, where `<tag>` is an own `Symbol.toStringTag` (if a
    /// String) else the object's `[[Class]]`. The string result is what lets a
    /// plain object convert to a primitive via `OrdinaryToPrimitive`.
    pub const OBJECT_PROTO_TO_STRING: u16 = 151;
    /// `%ArrayPrototype%.toString` — ECMA-262 §23.1.3.30: joins the array with
    /// `","`. Installed as a real non-enumerable method on `%ArrayPrototype%` so
    /// it shadows the generic `%ObjectPrototype%.toString` and `String([1,2,3])`
    /// / `` `${arr}` `` / `arr + ""` once again produce `"1,2,3"` (previously
    /// this lived only in the now-removed `ordinary_to_primitive` fallback).
    pub const ARRAY_PROTO_TO_STRING: u16 = 152;
    /// `%ErrorPrototype%.toString` — ECMA-262 §20.5.3.1: `"name: message"`
    /// (omitting the `: message` when the message is empty, and the `name:` when
    /// the name is empty). Installed on every error prototype for the same reason
    /// as `ARRAY_PROTO_TO_STRING`.
    pub const ERROR_PROTO_TO_STRING: u16 = 153;
    /// `%SymbolPrototype%[Symbol.toPrimitive]` — ECMA-262 §19.4.3.4.1:
    /// `ThisSymbolValue(this)` returns the symbol for a Symbol primitive OR a
    /// Symbol wrapper (it does NOT throw on a wrapper), so
    /// `Object(s)[Symbol.toPrimitive]() === s`. The throw for
    /// `String(Object(Symbol()))` therefore happens later, at `ToString(symbol)`
    /// — not inside `@@toPrimitive`. (The bare `String(Symbol())` descriptive
    /// special case stays allowed.)
    pub const SYMBOL_TO_PRIMITIVE: u16 = 154;
    /// Per-family `Xxx.prototype.valueOf` (§20.x.3.1): each performs the
    /// brand-checked `ThisXxxValue` — a primitive of the family, or a wrapper
    /// object carrying the family's `primitive_slot`, else TypeError — and
    /// returns the primitive. The brand check makes cross-family calls throw
    /// (`Number.prototype.valueOf.call(new Boolean(true))` → TypeError) and the
    /// non-reflectable slot makes `Object.getOwnPropertyNames(new Number(1))`
    /// empty.
    pub const NUMBER_PROTO_VALUE_OF: u16 = 155;
    pub const BOOLEAN_PROTO_VALUE_OF: u16 = 156;
    pub const STRING_PROTO_VALUE_OF: u16 = 157;
    pub const BIGINT_PROTO_VALUE_OF: u16 = 158;
    pub const SYMBOL_PROTO_VALUE_OF: u16 = 159;
    /// Per-family `Xxx.prototype.toString`: brand-checked `ThisXxxValue` then
    /// `ToString` of the primitive (Number honours a `radix` argument;
    /// String returns the string itself; Symbol yields the descriptive
    /// `"Symbol(desc)"`). Cross-family calls throw.
    pub const NUMBER_PROTO_TO_STRING: u16 = 160;
    pub const BOOLEAN_PROTO_TO_STRING: u16 = 161;
    pub const STRING_PROTO_TO_STRING: u16 = 162;
    pub const BIGINT_PROTO_TO_STRING: u16 = 163;
    pub const SYMBOL_PROTO_TO_STRING: u16 = 164;
    /// One-past-the-last id (for registering the dispatch table).
    /// `Reflect.construct(target, argumentsList[, newTarget])`.
    pub const REFLECT_CONSTRUCT: u16 = 165;
    /// `%Function%` and the callable (but non-constructable)
    /// `%FunctionPrototype%`.
    pub const FUNCTION_CTOR: u16 = 166;
    pub const FUNCTION_PROTO_CALL: u16 = 167;
    pub const URI_ERROR_CTOR: u16 = 168;
    pub const EVAL_ERROR_CTOR: u16 = 169;
    pub const DATE_CTOR: u16 = 170;
    pub const DATE_NOW: u16 = 171;
    /// `%FunctionPrototype%.apply` — invokes the callable receiver with a
    /// `CreateListFromArrayLike` argument list.
    pub const FUNCTION_APPLY: u16 = 172;
    /// `Object.is` — ECMA-262 SameValue comparison.
    pub const OBJECT_IS: u16 = 173;
    pub const ITERATOR_IDENTITY: u16 = 174;
    pub const ARRAY_PROTO_KEYS: u16 = 175;
    pub const ARRAY_PROTO_ENTRIES: u16 = 176;
    pub const MAP_PROTO_SET: u16 = 177;
    pub const MAP_PROTO_GET: u16 = 178;
    pub const MAP_PROTO_HAS: u16 = 179;
    pub const MAP_PROTO_DELETE: u16 = 180;
    pub const MAP_PROTO_CLEAR: u16 = 181;
    pub const MAP_PROTO_KEYS: u16 = 182;
    pub const MAP_PROTO_VALUES: u16 = 183;
    pub const MAP_PROTO_ENTRIES: u16 = 184;
    pub const MAP_PROTO_SIZE: u16 = 185;
    pub const MAP_PROTO_FOR_EACH: u16 = 186;
    pub const SET_PROTO_ADD: u16 = 187;
    pub const SET_PROTO_HAS: u16 = 188;
    pub const SET_PROTO_DELETE: u16 = 189;
    pub const SET_PROTO_CLEAR: u16 = 190;
    pub const SET_PROTO_KEYS: u16 = 191;
    pub const SET_PROTO_VALUES: u16 = 192;
    pub const SET_PROTO_ENTRIES: u16 = 193;
    pub const SET_PROTO_SIZE: u16 = 194;
    pub const SET_PROTO_FOR_EACH: u16 = 195;
    pub const WEAK_MAP_CTOR: u16 = 196;
    pub const WEAK_SET_CTOR: u16 = 197;
    pub const WEAK_MAP_PROTO_SET: u16 = 198;
    pub const WEAK_MAP_PROTO_GET: u16 = 199;
    pub const WEAK_MAP_PROTO_HAS: u16 = 200;
    pub const WEAK_MAP_PROTO_DELETE: u16 = 201;
    pub const WEAK_SET_PROTO_ADD: u16 = 202;
    pub const WEAK_SET_PROTO_HAS: u16 = 203;
    pub const WEAK_SET_PROTO_DELETE: u16 = 204;
    pub const SYMBOL_FOR: u16 = 205;
    pub const SYMBOL_KEY_FOR: u16 = 206;
    pub const WEAK_MAP_PROTO_GET_OR_INSERT: u16 = 207;
    pub const WEAK_MAP_PROTO_GET_OR_INSERT_COMPUTED: u16 = 208;
    pub const ARRAY_BUFFER_CTOR: u16 = 209;
    pub const INT8_ARRAY_CTOR: u16 = 210;
    pub const UINT8_ARRAY_CTOR: u16 = 211;
    pub const UINT8_CLAMPED_ARRAY_CTOR: u16 = 212;
    pub const INT16_ARRAY_CTOR: u16 = 213;
    pub const UINT16_ARRAY_CTOR: u16 = 214;
    pub const INT32_ARRAY_CTOR: u16 = 215;
    pub const UINT32_ARRAY_CTOR: u16 = 216;
    pub const FLOAT32_ARRAY_CTOR: u16 = 217;
    pub const FLOAT64_ARRAY_CTOR: u16 = 218;
    pub const BIGINT64_ARRAY_CTOR: u16 = 219;
    pub const BIGUINT64_ARRAY_CTOR: u16 = 220;
    pub const TYPED_ARRAY_PROTO_BUFFER: u16 = 221;
    pub const TYPED_ARRAY_PROTO_LENGTH: u16 = 222;
    pub const TYPED_ARRAY_PROTO_BYTE_LENGTH: u16 = 223;
    pub const TYPED_ARRAY_PROTO_BYTE_OFFSET: u16 = 224;
    pub const OBJECT_PROTO_PROTO_GET: u16 = 225;
    pub const OBJECT_PROTO_PROTO_SET: u16 = 226;
    pub const ARRAY_BUFFER_PROTO_BYTE_LENGTH: u16 = 227;
    pub const ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH: u16 = 228;
    pub const ARRAY_BUFFER_PROTO_RESIZABLE: u16 = 229;
    pub const ARRAY_BUFFER_PROTO_RESIZE: u16 = 230;
    pub const TEST262_IS_PRIMITIVE: u16 = 231;
    pub const TYPED_ARRAY_CTOR: u16 = 232;
    pub const BIGINT_FN: u16 = 233;
    pub const OBJECT_DEFINE_PROPS: u16 = 234;
    pub const REFLECT_GET_OWN_DESC: u16 = 235;
    pub const TYPED_ARRAY_PROTO_SUBARRAY: u16 = 236;
    pub const ARRAY_FROM: u16 = 237;
    pub const SHARED_ARRAY_BUFFER_CTOR: u16 = 238;
    pub const SHARED_ARRAY_BUFFER_PROTO_BYTE_LENGTH: u16 = 239;
    pub const SHARED_ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH: u16 = 240;
    pub const SHARED_ARRAY_BUFFER_PROTO_GROWABLE: u16 = 241;
    pub const SHARED_ARRAY_BUFFER_PROTO_GROW: u16 = 242;
    pub const SHARED_ARRAY_BUFFER_PROTO_SLICE: u16 = 243;
    pub const DATA_VIEW_CTOR: u16 = 244;
    pub const DATA_VIEW_PROTO_BUFFER: u16 = 245;
    pub const DATA_VIEW_PROTO_BYTE_LENGTH: u16 = 246;
    pub const DATA_VIEW_PROTO_BYTE_OFFSET: u16 = 247;
    pub const DATA_VIEW_PROTO_GET_UINT8: u16 = 248;
    pub const TYPED_ARRAY_PROTO_SET: u16 = 249;
    pub const TYPED_ARRAY_FROM: u16 = 250;
    pub const TYPED_ARRAY_OF: u16 = 251;
    pub const DATA_VIEW_PROTO_GET_INT8: u16 = 252;
    pub const DATA_VIEW_PROTO_GET_INT16: u16 = 253;
    pub const DATA_VIEW_PROTO_GET_UINT16: u16 = 254;
    pub const DATA_VIEW_PROTO_GET_INT32: u16 = 255;
    pub const DATA_VIEW_PROTO_GET_UINT32: u16 = 256;
    pub const DATA_VIEW_PROTO_GET_FLOAT16: u16 = 257;
    pub const DATA_VIEW_PROTO_GET_FLOAT32: u16 = 258;
    pub const DATA_VIEW_PROTO_GET_FLOAT64: u16 = 259;
    pub const DATA_VIEW_PROTO_GET_BIGINT64: u16 = 260;
    pub const DATA_VIEW_PROTO_GET_BIGUINT64: u16 = 261;
    pub const DATA_VIEW_PROTO_SET_INT8: u16 = 262;
    pub const DATA_VIEW_PROTO_SET_UINT8: u16 = 263;
    pub const DATA_VIEW_PROTO_SET_INT16: u16 = 264;
    pub const DATA_VIEW_PROTO_SET_UINT16: u16 = 265;
    pub const DATA_VIEW_PROTO_SET_INT32: u16 = 266;
    pub const DATA_VIEW_PROTO_SET_UINT32: u16 = 267;
    pub const DATA_VIEW_PROTO_SET_FLOAT16: u16 = 268;
    pub const DATA_VIEW_PROTO_SET_FLOAT32: u16 = 269;
    pub const DATA_VIEW_PROTO_SET_FLOAT64: u16 = 270;
    pub const DATA_VIEW_PROTO_SET_BIGINT64: u16 = 271;
    pub const DATA_VIEW_PROTO_SET_BIGUINT64: u16 = 272;
    pub const ARRAY_BUFFER_PROTO_IMMUTABLE: u16 = 273;
    pub const ARRAY_BUFFER_PROTO_TRANSFER_TO_IMMUTABLE: u16 = 274;
    pub const ARRAY_BUFFER_PROTO_SLICE_TO_IMMUTABLE: u16 = 275;
    pub const ARRAY_PROTO_SPLICE: u16 = 276;
    pub const TEST262_FORMAT_SIMPLE_VALUE: u16 = 277;
    pub const TEST262_IS_NEGATIVE_ZERO: u16 = 278;
    pub const ARRAY_BUFFER_PROTO_DETACHED: u16 = 279;
    pub const TYPED_ARRAY_PROTO_SLICE: u16 = 280;
    pub const ARRAY_BUFFER_IS_VIEW: u16 = 281;
    pub const ARRAY_BUFFER_SPECIES: u16 = 282;
    pub const ARRAY_BUFFER_PROTO_SLICE: u16 = 283;
    pub const ARRAY_BUFFER_PROTO_TRANSFER: u16 = 284;
    pub const ARRAY_BUFFER_PROTO_TRANSFER_TO_FIXED_LENGTH: u16 = 285;
    pub const REFLECT_SET_PROTO: u16 = 286;
    pub const NUMBER_PROTO_TO_EXPONENTIAL: u16 = 287;
    pub const OBJECT_PROTO_IS_PROTOTYPE_OF: u16 = 288;
    pub const MATH_SIN: u16 = 289;
    pub const REGEXP_CTOR: u16 = 290;
    pub const MATH_EXP: u16 = 291;
    pub const MATH_ACOS: u16 = 292;
    pub const MATH_ASIN: u16 = 293;
    pub const MATH_ATAN: u16 = 294;
    pub const MATH_ATAN2: u16 = 295;
    pub const MATH_COS: u16 = 296;
    pub const MATH_LOG: u16 = 297;
    pub const MATH_RANDOM: u16 = 298;
    pub const MATH_TAN: u16 = 299;
    pub const STR_LAST_INDEX_OF: u16 = 300;
    pub const PROXY_REVOCABLE: u16 = 301;
    pub const PROXY_REVOKE: u16 = 302;
    pub const REGEX_TO_STRING: u16 = 303;
    pub const OBJECT_SEAL: u16 = 304;
    pub const OBJECT_IS_SEALED: u16 = 305;
    /// Test262 host hook: parse and execute the argument as a fresh classic
    /// Script in the current realm (not as eval code).
    pub const TEST262_EVAL_SCRIPT: u16 = 306;
    /// Test262 host hook: allocate a new Realm Record sharing this agent's
    /// persistent VM state and expose its global object/evalScript entry.
    pub const TEST262_CREATE_REALM: u16 = 307;
    pub const DATE_PARSE: u16 = 308;
    pub const DATE_UTC: u16 = 309;
    /// Shared dispatch body for Date prototype methods. Each installed native
    /// keeps its own spec name/length; the implementation selects the exact
    /// algorithm from that function name.
    pub const DATE_PROTO_METHOD: u16 = 310;
    pub const AGGREGATE_ERROR_CTOR: u16 = 311;
    pub const WEAK_REF_CTOR: u16 = 312;
    pub const WEAK_REF_DEREF: u16 = 313;
    pub const FINALIZATION_REGISTRY_CTOR: u16 = 314;
    pub const FINALIZATION_REGISTRY_REGISTER: u16 = 315;
    pub const FINALIZATION_REGISTRY_UNREGISTER: u16 = 316;
    /// `Reflect.apply(target, thisArgument, argumentsList)`.
    pub const REFLECT_APPLY: u16 = 317;
    /// `%GeneratorFunction%` dynamic function constructor.
    pub const GENERATOR_FUNCTION_CTOR: u16 = 318;
    /// `%AsyncGeneratorFunction%` dynamic function constructor.
    pub const ASYNC_GENERATOR_FUNCTION_CTOR: u16 = 319;
    pub const PROMISE_WITH_RESOLVERS: u16 = 320;
    pub const PROMISE_CAPABILITY_EXECUTOR: u16 = 321;
    pub const PROMISE_ALL_RESOLVE_ELEMENT: u16 = 322;
    pub const PROMISE_FINALLY: u16 = 323;
    pub const PROMISE_FINALLY_HANDLER: u16 = 324;
    pub const PROMISE_FINALLY_VALUE: u16 = 325;
    pub const ARR_REDUCE_RIGHT: u16 = 326;
    pub const ARR_LAST_INDEX_OF: u16 = 327;
    pub const DECODE_URI: u16 = 328;
    pub const DECODE_URI_COMPONENT: u16 = 329;
    pub const ENCODE_URI: u16 = 330;
    pub const ENCODE_URI_COMPONENT: u16 = 331;
    pub const STR_REPLACE_ALL: u16 = 332;
    pub const ITERATOR_CTOR: u16 = 333;
    pub const ITERATOR_PROTO_CONSTRUCTOR_GET: u16 = 334;
    pub const ITERATOR_PROTO_CONSTRUCTOR_SET: u16 = 335;
    pub const ITERATOR_PROTO_TAG_GET: u16 = 336;
    pub const ITERATOR_PROTO_TAG_SET: u16 = 337;
    pub const ITERATOR_PROTO_DISPOSE: u16 = 338;
    pub const ITERATOR_PROTO_MAP: u16 = 339;
    pub const ITERATOR_HELPER_NEXT: u16 = 340;
    pub const ITERATOR_HELPER_RETURN: u16 = 341;
    pub const ITERATOR_PROTO_FILTER: u16 = 342;
    pub const ITERATOR_PROTO_TAKE: u16 = 343;
    pub const ITERATOR_PROTO_DROP: u16 = 344;
    pub const ITERATOR_PROTO_EVERY: u16 = 345;
    pub const ITERATOR_PROTO_SOME: u16 = 346;
    pub const ITERATOR_PROTO_FIND: u16 = 347;
    pub const ITERATOR_PROTO_FOR_EACH: u16 = 348;
    pub const ITERATOR_PROTO_TO_ARRAY: u16 = 349;
    pub const ITERATOR_PROTO_REDUCE: u16 = 350;
    pub const ITERATOR_PROTO_FLAT_MAP: u16 = 351;
    pub const ITERATOR_FROM: u16 = 352;
    pub const ITERATOR_WRAPPER_NEXT: u16 = 353;
    pub const ITERATOR_WRAPPER_RETURN: u16 = 354;
    pub const ITERATOR_CONCAT: u16 = 355;
    pub const ITERATOR_ZIP: u16 = 356;
    pub const ITERATOR_ZIP_KEYED: u16 = 357;
    pub const TYPED_ARRAY_PROTO_AT: u16 = 358;
    pub const TYPED_ARRAY_PROTO_INCLUDES: u16 = 359;
    pub const TYPED_ARRAY_PROTO_INDEX_OF: u16 = 360;
    pub const TYPED_ARRAY_PROTO_LAST_INDEX_OF: u16 = 361;
    pub const TYPED_ARRAY_PROTO_EVERY: u16 = 362;
    pub const TYPED_ARRAY_PROTO_SOME: u16 = 363;
    pub const TYPED_ARRAY_PROTO_FIND: u16 = 364;
    pub const TYPED_ARRAY_PROTO_FIND_INDEX: u16 = 365;
    pub const TYPED_ARRAY_PROTO_FIND_LAST: u16 = 366;
    pub const TYPED_ARRAY_PROTO_FIND_LAST_INDEX: u16 = 367;
    pub const TYPED_ARRAY_PROTO_FOR_EACH: u16 = 368;
    pub const TYPED_ARRAY_PROTO_REDUCE: u16 = 369;
    pub const TYPED_ARRAY_PROTO_REDUCE_RIGHT: u16 = 370;
    pub const TYPED_ARRAY_PROTO_FILL: u16 = 371;
    pub const ARR_UNSHIFT: u16 = 372;
    pub const TYPED_ARRAY_PROTO_MAP: u16 = 373;
    pub const TYPED_ARRAY_PROTO_FILTER: u16 = 374;
    pub const TYPED_ARRAY_PROTO_COPY_WITHIN: u16 = 375;
    pub const TYPED_ARRAY_PROTO_REVERSE: u16 = 376;
    pub const TYPED_ARRAY_PROTO_TO_REVERSED: u16 = 377;
    pub const TYPED_ARRAY_PROTO_VALUES: u16 = 378;
    pub const TYPED_ARRAY_PROTO_KEYS: u16 = 379;
    pub const TYPED_ARRAY_PROTO_ENTRIES: u16 = 380;
    pub const TYPED_ARRAY_PROTO_JOIN: u16 = 381;
    pub const TYPED_ARRAY_PROTO_TO_STRING_TAG: u16 = 382;
    pub const TYPED_ARRAY_PROTO_SORT: u16 = 383;
    pub const TYPED_ARRAY_PROTO_TO_SORTED: u16 = 384;
    pub const TYPED_ARRAY_PROTO_WITH: u16 = 385;
    pub const TYPED_ARRAY_PROTO_TO_LOCALE_STRING: u16 = 386;
    pub const ARR_TO_LOCALE_STRING: u16 = 387;
    pub const TEMPORAL_PLAIN_DATE_CTOR: u16 = 388;
    pub const TEMPORAL_PLAIN_DATE_FROM: u16 = 389;
    pub const TEMPORAL_PLAIN_DATE_COMPARE: u16 = 390;
    pub const TEMPORAL_PLAIN_DATE_YEAR: u16 = 391;
    pub const TEMPORAL_PLAIN_DATE_MONTH: u16 = 392;
    pub const TEMPORAL_PLAIN_DATE_MONTH_CODE: u16 = 393;
    pub const TEMPORAL_PLAIN_DATE_DAY: u16 = 394;
    pub const TEMPORAL_PLAIN_DATE_DAY_OF_WEEK: u16 = 395;
    pub const TEMPORAL_PLAIN_DATE_DAY_OF_YEAR: u16 = 396;
    pub const TEMPORAL_PLAIN_DATE_WEEK_OF_YEAR: u16 = 397;
    pub const TEMPORAL_PLAIN_DATE_YEAR_OF_WEEK: u16 = 398;
    pub const TEMPORAL_PLAIN_DATE_DAYS_IN_WEEK: u16 = 399;
    pub const TEMPORAL_PLAIN_DATE_DAYS_IN_MONTH: u16 = 400;
    pub const TEMPORAL_PLAIN_DATE_DAYS_IN_YEAR: u16 = 401;
    pub const TEMPORAL_PLAIN_DATE_MONTHS_IN_YEAR: u16 = 402;
    pub const TEMPORAL_PLAIN_DATE_IN_LEAP_YEAR: u16 = 403;
    pub const TEMPORAL_PLAIN_DATE_CALENDAR_ID: u16 = 404;
    pub const TEMPORAL_PLAIN_DATE_ERA: u16 = 405;
    pub const TEMPORAL_PLAIN_DATE_ERA_YEAR: u16 = 406;
    pub const TEMPORAL_PLAIN_DATE_EQUALS: u16 = 407;
    pub const TEMPORAL_PLAIN_DATE_TO_STRING: u16 = 408;
    pub const TEMPORAL_PLAIN_DATE_TO_JSON: u16 = 409;
    pub const TEMPORAL_PLAIN_DATE_VALUE_OF: u16 = 410;
    pub const TEMPORAL_DURATION_CTOR: u16 = 411;
    pub const TEMPORAL_DURATION_FROM: u16 = 412;
    pub const TEMPORAL_DURATION_YEARS: u16 = 413;
    pub const TEMPORAL_DURATION_MONTHS: u16 = 414;
    pub const TEMPORAL_DURATION_WEEKS: u16 = 415;
    pub const TEMPORAL_DURATION_DAYS: u16 = 416;
    pub const TEMPORAL_DURATION_HOURS: u16 = 417;
    pub const TEMPORAL_DURATION_MINUTES: u16 = 418;
    pub const TEMPORAL_DURATION_SECONDS: u16 = 419;
    pub const TEMPORAL_DURATION_MILLISECONDS: u16 = 420;
    pub const TEMPORAL_DURATION_MICROSECONDS: u16 = 421;
    pub const TEMPORAL_DURATION_NANOSECONDS: u16 = 422;
    pub const TEMPORAL_DURATION_SIGN: u16 = 423;
    pub const TEMPORAL_DURATION_BLANK: u16 = 424;
    pub const TEMPORAL_DURATION_NEGATED: u16 = 425;
    pub const TEMPORAL_DURATION_ABS: u16 = 426;
    pub const TEMPORAL_DURATION_TO_STRING: u16 = 427;
    pub const TEMPORAL_DURATION_TO_JSON: u16 = 428;
    pub const TEMPORAL_DURATION_VALUE_OF: u16 = 429;
    pub const TEMPORAL_PLAIN_DATE_ADD: u16 = 430;
    pub const TEMPORAL_PLAIN_DATE_SUBTRACT: u16 = 431;
    pub const TEMPORAL_DURATION_ADD: u16 = 432;
    pub const TEMPORAL_DURATION_SUBTRACT: u16 = 433;
    pub const TEMPORAL_DURATION_WITH: u16 = 434;
    pub const TEMPORAL_DURATION_TO_LOCALE_STRING: u16 = 435;
    pub const TEMPORAL_DURATION_COMPARE: u16 = 436;
    pub const TEMPORAL_ZONED_DATE_TIME_CTOR: u16 = 437;
    pub const TEMPORAL_ZONED_DATE_TIME_FROM: u16 = 438;
    pub const TEMPORAL_ZONED_DATE_TIME_COMPARE: u16 = 439;
    pub const TEMPORAL_ZONED_DATE_TIME_EPOCH_MILLISECONDS: u16 = 440;
    pub const TEMPORAL_ZONED_DATE_TIME_EPOCH_NANOSECONDS: u16 = 441;
    pub const TEMPORAL_ZONED_DATE_TIME_TIME_ZONE_ID: u16 = 442;
    pub const TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID: u16 = 443;
    pub const TEMPORAL_ZONED_DATE_TIME_YEAR: u16 = 444;
    pub const TEMPORAL_ZONED_DATE_TIME_MONTH: u16 = 445;
    pub const TEMPORAL_ZONED_DATE_TIME_MONTH_CODE: u16 = 446;
    pub const TEMPORAL_ZONED_DATE_TIME_DAY: u16 = 447;
    pub const TEMPORAL_ZONED_DATE_TIME_HOUR: u16 = 448;
    pub const TEMPORAL_ZONED_DATE_TIME_MINUTE: u16 = 449;
    pub const TEMPORAL_ZONED_DATE_TIME_SECOND: u16 = 450;
    pub const TEMPORAL_ZONED_DATE_TIME_MILLISECOND: u16 = 451;
    pub const TEMPORAL_ZONED_DATE_TIME_MICROSECOND: u16 = 452;
    pub const TEMPORAL_ZONED_DATE_TIME_NANOSECOND: u16 = 453;
    pub const TEMPORAL_ZONED_DATE_TIME_OFFSET: u16 = 454;
    pub const TEMPORAL_ZONED_DATE_TIME_OFFSET_NANOSECONDS: u16 = 455;
    pub const TEMPORAL_ZONED_DATE_TIME_DAY_OF_WEEK: u16 = 456;
    pub const TEMPORAL_ZONED_DATE_TIME_DAY_OF_YEAR: u16 = 457;
    pub const TEMPORAL_ZONED_DATE_TIME_WEEK_OF_YEAR: u16 = 458;
    pub const TEMPORAL_ZONED_DATE_TIME_YEAR_OF_WEEK: u16 = 459;
    pub const TEMPORAL_ZONED_DATE_TIME_DAYS_IN_WEEK: u16 = 460;
    pub const TEMPORAL_ZONED_DATE_TIME_DAYS_IN_MONTH: u16 = 461;
    pub const TEMPORAL_ZONED_DATE_TIME_DAYS_IN_YEAR: u16 = 462;
    pub const TEMPORAL_ZONED_DATE_TIME_MONTHS_IN_YEAR: u16 = 463;
    pub const TEMPORAL_ZONED_DATE_TIME_IN_LEAP_YEAR: u16 = 464;
    pub const TEMPORAL_ZONED_DATE_TIME_HOURS_IN_DAY: u16 = 465;
    pub const TEMPORAL_ZONED_DATE_TIME_ERA: u16 = 466;
    pub const TEMPORAL_ZONED_DATE_TIME_ERA_YEAR: u16 = 467;
    pub const TEMPORAL_ZONED_DATE_TIME_EQUALS: u16 = 468;
    pub const TEMPORAL_ZONED_DATE_TIME_ADD: u16 = 469;
    pub const TEMPORAL_ZONED_DATE_TIME_SUBTRACT: u16 = 470;
    pub const TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE: u16 = 471;
    pub const TEMPORAL_ZONED_DATE_TIME_TO_STRING: u16 = 472;
    pub const TEMPORAL_ZONED_DATE_TIME_TO_JSON: u16 = 473;
    pub const TEMPORAL_ZONED_DATE_TIME_TO_LOCALE_STRING: u16 = 474;
    pub const TEMPORAL_ZONED_DATE_TIME_VALUE_OF: u16 = 475;
    pub const TEMPORAL_ZONED_DATE_TIME_WITH_TIME_ZONE: u16 = 476;
    pub const TEMPORAL_PLAIN_DATE_TIME_CTOR: u16 = 477;
    pub const TEMPORAL_PLAIN_DATE_TIME_FROM: u16 = 478;
    pub const TEMPORAL_PLAIN_DATE_TIME_COMPARE: u16 = 479;
    pub const TEMPORAL_PLAIN_DATE_TIME_YEAR: u16 = 480;
    pub const TEMPORAL_PLAIN_DATE_TIME_MONTH: u16 = 481;
    pub const TEMPORAL_PLAIN_DATE_TIME_MONTH_CODE: u16 = 482;
    pub const TEMPORAL_PLAIN_DATE_TIME_DAY: u16 = 483;
    pub const TEMPORAL_PLAIN_DATE_TIME_HOUR: u16 = 484;
    pub const TEMPORAL_PLAIN_DATE_TIME_MINUTE: u16 = 485;
    pub const TEMPORAL_PLAIN_DATE_TIME_SECOND: u16 = 486;
    pub const TEMPORAL_PLAIN_DATE_TIME_MILLISECOND: u16 = 487;
    pub const TEMPORAL_PLAIN_DATE_TIME_MICROSECOND: u16 = 488;
    pub const TEMPORAL_PLAIN_DATE_TIME_NANOSECOND: u16 = 489;
    pub const TEMPORAL_PLAIN_DATE_TIME_CALENDAR_ID: u16 = 490;
    pub const TEMPORAL_PLAIN_DATE_TIME_DAY_OF_WEEK: u16 = 491;
    pub const TEMPORAL_PLAIN_DATE_TIME_DAY_OF_YEAR: u16 = 492;
    pub const TEMPORAL_PLAIN_DATE_TIME_WEEK_OF_YEAR: u16 = 493;
    pub const TEMPORAL_PLAIN_DATE_TIME_YEAR_OF_WEEK: u16 = 494;
    pub const TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_WEEK: u16 = 495;
    pub const TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_MONTH: u16 = 496;
    pub const TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_YEAR: u16 = 497;
    pub const TEMPORAL_PLAIN_DATE_TIME_MONTHS_IN_YEAR: u16 = 498;
    pub const TEMPORAL_PLAIN_DATE_TIME_IN_LEAP_YEAR: u16 = 499;
    pub const TEMPORAL_PLAIN_DATE_TIME_ERA: u16 = 500;
    pub const TEMPORAL_PLAIN_DATE_TIME_ERA_YEAR: u16 = 501;
    pub const TEMPORAL_PLAIN_DATE_TIME_EQUALS: u16 = 502;
    pub const TEMPORAL_PLAIN_DATE_TIME_ADD: u16 = 503;
    pub const TEMPORAL_PLAIN_DATE_TIME_SUBTRACT: u16 = 504;
    pub const TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_DATE: u16 = 505;
    pub const TEMPORAL_PLAIN_DATE_TIME_TO_STRING: u16 = 506;
    pub const TEMPORAL_PLAIN_DATE_TIME_TO_JSON: u16 = 507;
    pub const TEMPORAL_PLAIN_DATE_TIME_TO_LOCALE_STRING: u16 = 508;
    pub const TEMPORAL_PLAIN_DATE_TIME_VALUE_OF: u16 = 509;
    pub const TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE_TIME: u16 = 510;
    pub const TEMPORAL_PLAIN_TIME_CTOR: u16 = 511;
    pub const TEMPORAL_PLAIN_TIME_FROM: u16 = 512;
    pub const TEMPORAL_PLAIN_TIME_COMPARE: u16 = 513;
    pub const TEMPORAL_PLAIN_TIME_HOUR: u16 = 514;
    pub const TEMPORAL_PLAIN_TIME_MINUTE: u16 = 515;
    pub const TEMPORAL_PLAIN_TIME_SECOND: u16 = 516;
    pub const TEMPORAL_PLAIN_TIME_MILLISECOND: u16 = 517;
    pub const TEMPORAL_PLAIN_TIME_MICROSECOND: u16 = 518;
    pub const TEMPORAL_PLAIN_TIME_NANOSECOND: u16 = 519;
    pub const TEMPORAL_PLAIN_TIME_EQUALS: u16 = 520;
    pub const TEMPORAL_PLAIN_TIME_ADD: u16 = 521;
    pub const TEMPORAL_PLAIN_TIME_SUBTRACT: u16 = 522;
    pub const TEMPORAL_PLAIN_TIME_TO_STRING: u16 = 523;
    pub const TEMPORAL_PLAIN_TIME_TO_JSON: u16 = 524;
    pub const TEMPORAL_PLAIN_TIME_TO_LOCALE_STRING: u16 = 525;
    pub const TEMPORAL_PLAIN_TIME_VALUE_OF: u16 = 526;
    pub const TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_TIME: u16 = 527;
    pub const TEMPORAL_PLAIN_DATE_TIME_WITH_PLAIN_TIME: u16 = 528;
    pub const TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_TIME: u16 = 529;
    pub const TEMPORAL_ZONED_DATE_TIME_WITH_PLAIN_TIME: u16 = 530;
    pub const TEMPORAL_INSTANT_CTOR: u16 = 531;
    pub const TEMPORAL_INSTANT_FROM: u16 = 532;
    pub const TEMPORAL_INSTANT_FROM_EPOCH_MILLISECONDS: u16 = 533;
    pub const TEMPORAL_INSTANT_FROM_EPOCH_NANOSECONDS: u16 = 534;
    pub const TEMPORAL_INSTANT_COMPARE: u16 = 535;
    pub const TEMPORAL_INSTANT_EPOCH_MILLISECONDS: u16 = 536;
    pub const TEMPORAL_INSTANT_EPOCH_NANOSECONDS: u16 = 537;
    pub const TEMPORAL_INSTANT_EQUALS: u16 = 538;
    pub const TEMPORAL_INSTANT_ADD: u16 = 539;
    pub const TEMPORAL_INSTANT_SUBTRACT: u16 = 540;
    pub const TEMPORAL_INSTANT_TO_ZONED_DATE_TIME_ISO: u16 = 541;
    pub const TEMPORAL_INSTANT_TO_STRING: u16 = 542;
    pub const TEMPORAL_INSTANT_TO_JSON: u16 = 543;
    pub const TEMPORAL_INSTANT_TO_LOCALE_STRING: u16 = 544;
    pub const TEMPORAL_INSTANT_VALUE_OF: u16 = 545;
    pub const TEMPORAL_ZONED_DATE_TIME_TO_INSTANT: u16 = 546;
    pub const MATH_TRUNC: u16 = 547;
    pub const TEMPORAL_PLAIN_TIME_ROUND: u16 = 548;
    pub const TEMPORAL_PLAIN_DATE_TIME_ROUND: u16 = 549;
    pub const TEMPORAL_INSTANT_ROUND: u16 = 550;
    pub const TEMPORAL_ZONED_DATE_TIME_ROUND: u16 = 551;
    pub const TEMPORAL_PLAIN_TIME_UNTIL: u16 = 552;
    pub const TEMPORAL_PLAIN_TIME_SINCE: u16 = 553;
    pub const TEMPORAL_PLAIN_DATE_TIME_UNTIL: u16 = 554;
    pub const TEMPORAL_PLAIN_DATE_TIME_SINCE: u16 = 555;
    pub const TEMPORAL_INSTANT_UNTIL: u16 = 556;
    pub const TEMPORAL_INSTANT_SINCE: u16 = 557;
    pub const TEMPORAL_ZONED_DATE_TIME_UNTIL: u16 = 558;
    pub const TEMPORAL_ZONED_DATE_TIME_SINCE: u16 = 559;
    pub const TEMPORAL_PLAIN_DATE_TIME_WITH_CALENDAR: u16 = 560;
    pub const TEMPORAL_ZONED_DATE_TIME_WITH_CALENDAR: u16 = 561;
    pub const TEMPORAL_PLAIN_DATE_TIME_TO_ZONED_DATE_TIME: u16 = 562;
    pub const TEMPORAL_ZONED_DATE_TIME_START_OF_DAY: u16 = 563;
    pub const TEMPORAL_ZONED_DATE_TIME_GET_TIME_ZONE_TRANSITION: u16 = 564;
    pub const TEMPORAL_PLAIN_TIME_WITH: u16 = 565;
    pub const TEMPORAL_PLAIN_DATE_TIME_WITH: u16 = 566;
    pub const TEMPORAL_ZONED_DATE_TIME_WITH: u16 = 567;
    pub const TEMPORAL_PLAIN_DATE_TO_ZONED_DATE_TIME: u16 = 568;
    pub const TEMPORAL_PLAIN_MONTH_DAY_CTOR: u16 = 569;
    pub const TEMPORAL_PLAIN_MONTH_DAY_FROM: u16 = 570;
    pub const TEMPORAL_PLAIN_MONTH_DAY_MONTH_CODE: u16 = 571;
    pub const TEMPORAL_PLAIN_MONTH_DAY_DAY: u16 = 572;
    pub const TEMPORAL_PLAIN_MONTH_DAY_CALENDAR_ID: u16 = 573;
    pub const TEMPORAL_PLAIN_MONTH_DAY_EQUALS: u16 = 574;
    pub const TEMPORAL_PLAIN_MONTH_DAY_TO_PLAIN_DATE: u16 = 575;
    pub const TEMPORAL_PLAIN_MONTH_DAY_TO_STRING: u16 = 576;
    pub const TEMPORAL_PLAIN_MONTH_DAY_TO_JSON: u16 = 577;
    pub const TEMPORAL_PLAIN_MONTH_DAY_TO_LOCALE_STRING: u16 = 578;
    pub const TEMPORAL_PLAIN_MONTH_DAY_VALUE_OF: u16 = 579;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_CTOR: u16 = 580;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_FROM: u16 = 581;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_COMPARE: u16 = 582;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_YEAR: u16 = 583;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_MONTH: u16 = 584;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_MONTH_CODE: u16 = 585;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_MONTH: u16 = 586;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_YEAR: u16 = 587;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_MONTHS_IN_YEAR: u16 = 588;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_IN_LEAP_YEAR: u16 = 589;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_CALENDAR_ID: u16 = 590;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_ERA: u16 = 591;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_ERA_YEAR: u16 = 592;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_EQUALS: u16 = 593;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_TO_PLAIN_DATE: u16 = 594;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_TO_STRING: u16 = 595;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_TO_JSON: u16 = 596;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_TO_LOCALE_STRING: u16 = 597;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_VALUE_OF: u16 = 598;
    pub const TEMPORAL_PLAIN_MONTH_DAY_WITH: u16 = 599;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_WITH: u16 = 600;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_ADD: u16 = 601;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_SUBTRACT: u16 = 602;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_UNTIL: u16 = 603;
    pub const TEMPORAL_PLAIN_YEAR_MONTH_SINCE: u16 = 604;
    pub const TEMPORAL_NOW_INSTANT: u16 = 605;
    pub const TEMPORAL_NOW_ZONED_DATE_TIME_ISO: u16 = 606;
    pub const TEMPORAL_NOW_PLAIN_DATE_TIME_ISO: u16 = 607;
    pub const TEMPORAL_NOW_PLAIN_DATE_ISO: u16 = 608;
    pub const TEMPORAL_NOW_PLAIN_TIME_ISO: u16 = 609;
    pub const TEMPORAL_NOW_TIME_ZONE_ID: u16 = 610;
    pub const TEMPORAL_PLAIN_DATE_WITH: u16 = 611;
    pub const TEMPORAL_PLAIN_DATE_WITH_CALENDAR: u16 = 612;
    pub const TEMPORAL_PLAIN_DATE_UNTIL: u16 = 613;
    pub const TEMPORAL_PLAIN_DATE_SINCE: u16 = 614;
    pub const TEMPORAL_PLAIN_DATE_TO_PLAIN_DATE_TIME: u16 = 615;
    pub const TEMPORAL_PLAIN_DATE_TO_PLAIN_MONTH_DAY: u16 = 616;
    pub const TEMPORAL_PLAIN_DATE_TO_PLAIN_YEAR_MONTH: u16 = 617;
    pub const TEMPORAL_PLAIN_DATE_TO_LOCALE_STRING: u16 = 618;
    pub const OBJECT_GET_OWN_DESCS: u16 = 619;
    pub const TEMPORAL_DURATION_ROUND: u16 = 620;
    pub const TEMPORAL_DURATION_TOTAL: u16 = 621;
    pub const NUMBER_PROTO_TO_PRECISION: u16 = 622;
    pub const MATH_LOG10: u16 = 623;
    pub const REGEXP_SYMBOL_MATCH: u16 = 624;
    pub const REGEXP_SYMBOL_SEARCH: u16 = 625;
    pub const REGEXP_SYMBOL_REPLACE: u16 = 626;
    pub const REGEXP_SYMBOL_SPLIT: u16 = 627;
    pub const STR_IS_WELL_FORMED: u16 = 628;
    pub const STR_TO_WELL_FORMED: u16 = 629;
    pub const STR_NORMALIZE: u16 = 630;
    pub const STR_MATCH_ALL: u16 = 631;
    pub const REGEXP_SYMBOL_MATCH_ALL: u16 = 632;
    pub const REGEXP_STRING_ITERATOR_NEXT: u16 = 633;
    // `get %RegExpPrototype%.{source,flags,…}`: brand-checked accessor getters
    // (ECMA-262 22.2.5). Each reads the receiver's `[[OriginalSource]]` /
    // `[[OriginalFlags]]` internal slot, throwing a TypeError for any non-
    // RegExp receiver except `%RegExpPrototype%` itself (which returns the
    // specified sentinel). Installed as accessor properties so a user
    // `Object.defineProperty(re, "flags", …)` is observable via the ordinary
    // Get — unlike a data property, which would silently win the descriptor
    // walk and never reach the internal slot.
    pub const REGEXP_PROTO_SOURCE: u16 = 634;
    pub const REGEXP_PROTO_FLAGS: u16 = 635;
    pub const REGEXP_PROTO_GLOBAL: u16 = 636;
    pub const REGEXP_PROTO_HAS_INDICES: u16 = 637;
    pub const REGEXP_PROTO_IGNORE_CASE: u16 = 638;
    pub const REGEXP_PROTO_MULTILINE: u16 = 639;
    pub const REGEXP_PROTO_DOT_ALL: u16 = 640;
    pub const REGEXP_PROTO_UNICODE: u16 = 641;
    pub const REGEXP_PROTO_UNICODE_SETS: u16 = 642;
    pub const REGEXP_PROTO_STICKY: u16 = 643;
    pub const STR_FROM_CODE_POINT: u16 = 644;
    pub const TEST262_REGEXP_BUILD_STRING: u16 = 645;
    pub const REGEXP_ESCAPE: u16 = 646;
    pub const OBJECT_PROTO_TO_LOCALE_STRING: u16 = 647;
    pub const FUNCTION_PROTO_TO_STRING: u16 = 648;
    pub const STR_LOCALE_COMPARE: u16 = 649;
    pub const COUNT: u16 = 650;
}

fn typed_array_kind_from_native(native: u16) -> Option<TypedArrayKind> {
    use id::*;
    Some(match native {
        INT8_ARRAY_CTOR => TypedArrayKind::Int8,
        UINT8_ARRAY_CTOR => TypedArrayKind::Uint8,
        UINT8_CLAMPED_ARRAY_CTOR => TypedArrayKind::Uint8Clamped,
        INT16_ARRAY_CTOR => TypedArrayKind::Int16,
        UINT16_ARRAY_CTOR => TypedArrayKind::Uint16,
        INT32_ARRAY_CTOR => TypedArrayKind::Int32,
        UINT32_ARRAY_CTOR => TypedArrayKind::Uint32,
        FLOAT32_ARRAY_CTOR => TypedArrayKind::Float32,
        FLOAT64_ARRAY_CTOR => TypedArrayKind::Float64,
        BIGINT64_ARRAY_CTOR => TypedArrayKind::BigInt64,
        BIGUINT64_ARRAY_CTOR => TypedArrayKind::BigUint64,
        _ => return None,
    })
}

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
        ValueData::Function(_) => Some(match name {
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
            _ => return None,
        }),
        ValueData::Object(o) if o.borrow().class == "RegExp" => Some(match name {
            "test" => REGEX_TEST,
            "exec" => REGEX_EXEC,
            "toString" => REGEX_TO_STRING,
            _ => return None,
        }),
        ValueData::Object(o)
            if name == "valueOf"
                && matches!(
                    o.borrow().class,
                    "Number" | "String" | "Boolean" | "Symbol" | "BigInt"
                ) =>
        {
            // A wrapper's own valueOf is the family's brand-checked native (the
            // fast path fires only for a matching receiver, where the brand
            // check trivially passes; cross-family `.call(...)` rejects via the
            // prototype-installed native).
            let class = o.borrow().class;
            Some(match class {
                "Number" => NUMBER_PROTO_VALUE_OF,
                "Boolean" => BOOLEAN_PROTO_VALUE_OF,
                "String" => STRING_PROTO_VALUE_OF,
                "Symbol" => SYMBOL_PROTO_VALUE_OF,
                "BigInt" => BIGINT_PROTO_VALUE_OF,
                _ => return None,
            })
        }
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

struct Builtin {
    id: u16,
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
            ARR_INCLUDES => Value::boolean(arr_find(&this, &args).is_some()),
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
            ARR_FLAT => arr_flat(&this, args, interp.array_prototype()),
            ARR_FILL => arr_fill(&this, args),
            ARR_AT => arr_at(&this, args),
            ARRAY_PROTO_SPLICE => return array_proto_splice(interp, module, &this, &args),
            ARRAY_BUFFER_IS_VIEW => Value::boolean(
                args.first()
                    .and_then(crate::interp::obj_as_object)
                    .is_some_and(|object| {
                        let object = object.borrow();
                        object.typed_array.is_some() || object.data_view.is_some()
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
            MATH_MAX => math_min_max(args, false),
            MATH_MIN => math_min_max(args, true),
            MATH_ABS => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).abs()),
            MATH_FLOOR => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).floor()),
            MATH_CEIL => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).ceil()),
            MATH_ROUND => Value::number(math_round(arg_f64(&args, 0).unwrap_or(f64::NAN))),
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
            MATH_SQRT => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).sqrt()),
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
            MATH_TAN => Value::number(arg_f64(&args, 0).unwrap_or(f64::NAN).tan()),
            MATH_POW => Value::number(
                arg_f64(&args, 0)
                    .unwrap_or(0.0)
                    .powf(arg_f64(&args, 1).unwrap_or(0.0)),
            ),
            MATH_SIGN => math_sign(arg_f64(&args, 0).unwrap_or(f64::NAN)),
            OBJECT_KEYS | OBJECT_VALUES | OBJECT_ENTRIES | OBJECT_ASSIGN => {
                if let Some(target) = args.first() {
                    interp.ensure_deferred_namespace(module, target)?;
                    if matches!(self.id, OBJECT_KEYS | OBJECT_VALUES | OBJECT_ENTRIES) {
                        validate_namespace_bindings(target)?;
                    }
                }
                match self.id {
                    OBJECT_KEYS => object_keys(&args, interp.array_prototype()),
                    OBJECT_VALUES => object_values(&args, interp.array_prototype()),
                    OBJECT_ENTRIES => object_entries(&args, interp.array_prototype()),
                    OBJECT_ASSIGN => object_assign(args),
                    _ => unreachable!(),
                }
            }
            OBJECT_CREATE => return object_create(interp, module, &args),
            JSON_STRINGIFY => return json_stringify(interp, module, &args),
            PARSE_INT => parse_int(&args),
            PARSE_FLOAT => parse_float(&args),
            IS_NAN => Value::boolean(arg_f64(&args, 0).unwrap_or(f64::NAN).is_nan()),
            IS_FINITE => Value::boolean(arg_f64(&args, 0).map(|n| n.is_finite()).unwrap_or(false)),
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
                        o.borrow().primitive_slot.as_ref().map(|s| s.value.clone())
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
                        .primitive_slot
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
                        bi.0.clone()
                    } else {
                        bi.to_radix(radix as u32)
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
                let prototype = crate::interp::obj_as_object(&object)
                    .and_then(|object| object.borrow().proto.clone())
                    .unwrap_or_else(Value::null);
                return Ok(NativeResult::Value(prototype));
            }
            OBJECT_PROTO_PROTO_SET => {
                if this.is_nullish() {
                    return Err(InterpError::Throw(type_error_value(
                        "Object.prototype.__proto__ setter receiver is null or undefined",
                    )));
                }
                let prototype = args.first().cloned().unwrap_or_else(Value::undefined);
                if !prototype.is_null() && !prototype.is_object() {
                    return Ok(NativeResult::Value(Value::undefined()));
                }
                let Some(object) = crate::interp::obj_as_object(&this) else {
                    return Ok(NativeResult::Value(Value::undefined()));
                };
                let mut data = object.borrow_mut();
                let same = match (&data.proto, prototype.data()) {
                    (None, ValueData::Null) => true,
                    (Some(current), _) => value_eq_strict(current, &prototype),
                    _ => false,
                };
                if same {
                    return Ok(NativeResult::Value(Value::undefined()));
                }
                if data.non_extensible {
                    return Err(InterpError::Throw(type_error_value(
                        "cannot set the prototype of a non-extensible object",
                    )));
                }
                data.proto = Some(prototype);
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
                Value::symbol(js_runtime::value::JsSymbol::new(
                    args.first().map(to_string),
                ))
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
            FUNCTION_BIND => return bind_function(&this, args),
            FUNCTION_CTOR => {
                return dynamic_function(interp, module, args).map(NativeResult::Value)
            }
            GENERATOR_FUNCTION_CTOR => {
                return dynamic_generator_function(interp, module, args).map(NativeResult::Value)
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
                    .map(|function| function.name.as_str())
                    .unwrap_or("");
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
            OBJECT_HAS_OWN | OBJECT_PROP_ENUM => {
                return object_prototype_query(&this, &args, self.id == OBJECT_PROP_ENUM)
            }
            OBJECT_LOOKUP_GETTER => {
                let key = to_property_key_arg(interp, module, args, 0)?;
                return Ok(NativeResult::Value(object_lookup_getter(&this, &key)));
            }
            OBJECT_LOOKUP_SETTER => {
                let key = to_property_key_arg(interp, module, args, 0)?;
                return Ok(NativeResult::Value(object_lookup_accessor(
                    &this, &key, false,
                )));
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
                        .is_some_and(|target| std::rc::Rc::ptr_eq(target, &_f.object));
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
            OBJECT_GET_PROTO => object_get_prototype(&args),
            OBJECT_IS => Value::boolean(same_value(
                args.first().unwrap_or(&Value::undefined()),
                args.get(1).unwrap_or(&Value::undefined()),
            )),
            OBJECT_SET_PROTO => return object_set_prototype(&args, false),
            OBJECT_IS_EXTENSIBLE => Value::boolean(object_is_extensible(&args)),
            OBJECT_PREVENT_EXTENSIONS => return object_prevent_extensions(&args, false),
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
                if let Some(target) = args.first() {
                    interp.ensure_deferred_namespace(module, target)?;
                }
                object_own_keys(&args, OwnKeyKind::Strings, interp.array_prototype())
            }
            OBJECT_GET_OWN_SYMBOLS => {
                if let Some(target) = args.first() {
                    interp.ensure_deferred_namespace(module, target)?;
                }
                object_own_keys(&args, OwnKeyKind::Symbols, interp.array_prototype())
            }
            OBJECT_FREEZE => return object_freeze(&args),
            OBJECT_IS_FROZEN => Value::boolean(object_is_frozen(&args)),
            OBJECT_SEAL => return object_seal(&args),
            OBJECT_IS_SEALED => Value::boolean(object_is_sealed(&args)),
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
            REFLECT_PREVENT_EXTENSIONS => return object_prevent_extensions(&args, true),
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
                if let Some(target) = args.first() {
                    interp.ensure_deferred_namespace(module, target)?;
                }
                object_own_keys(&args, OwnKeyKind::All, interp.array_prototype())
            }
            REFLECT_SET_PROTO => return object_set_prototype(&args, true),
            ARRAY_IS_ARRAY => Value::boolean(
                matches!(args.get(0).map(|v| v.data().clone()), Some(ValueData::Object(o)) if o.borrow().is_exotic_array),
            ),
            ERROR_CTOR => return Ok(NativeResult::Value(error_ctor(&this, &args, "Error"))),
            SUPPRESSED_ERROR_CTOR => {
                return Ok(NativeResult::Value(suppressed_error_ctor(&this, &args)))
            }
            TYPE_ERROR_CTOR => {
                return Ok(NativeResult::Value(error_ctor(&this, &args, "TypeError")))
            }
            RANGE_ERROR_CTOR => {
                return Ok(NativeResult::Value(error_ctor(&this, &args, "RangeError")))
            }
            SYNTAX_ERROR_CTOR => {
                return Ok(NativeResult::Value(error_ctor(&this, &args, "SyntaxError")))
            }
            REF_ERROR_CTOR => {
                return Ok(NativeResult::Value(error_ctor(
                    &this,
                    &args,
                    "ReferenceError",
                )))
            }
            URI_ERROR_CTOR => return Ok(NativeResult::Value(error_ctor(&this, &args, "URIError"))),
            EVAL_ERROR_CTOR => {
                return Ok(NativeResult::Value(error_ctor(&this, &args, "EvalError")))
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
            NUMBER_PROTO_TO_EXPONENTIAL => return num_to_exponential(&this, &args),
            NUMBER_PROTO_TO_PRECISION => return num_to_precision(interp, module, &this, &args),
            NUM_TO_STRING => {
                let radix = resolve_radix(interp, module, &args)?;
                return num_to_string(&this, radix);
            }
            NUM_IS_INTEGER => Value::boolean(num_is_integer(&args)),
            NUM_IS_FINITE => {
                Value::boolean(arg_f64(&args, 0).map(|n| n.is_finite()).unwrap_or(false))
            }
            NUM_IS_NAN => Value::boolean(arg_f64(&args, 0).map(|n| n.is_nan()).unwrap_or(true)),
            NUM_PARSE_INT => parse_int(&args),
            NUM_PARSE_FLOAT => parse_float(&args),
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
            ASSERT_SAME_VALUE => return assert_same_value(&args, false),
            ASSERT_NOT_SAME_VALUE => return assert_same_value(&args, true),
            ASSERT => return assert_truthy(&args),
            ASSERT_COMPARE_ARRAY => return assert_compare_array(interp, module, &args),
            COMPARE_ARRAY => return compare_array_native(interp, module, &args),
            DONE => return done(interp, &args),
            PROMISE_CTOR => return promise_constructor(interp, module, &this, args),
            PROMISE_RESOLVE => {
                return Ok(NativeResult::Value(promise_resolve(interp, module, args)?))
            }
            PROMISE_REJECT => {
                return Ok(NativeResult::Value(promise_rejected(
                    interp,
                    args.into_iter().next().unwrap_or_else(Value::undefined),
                )))
            }
            PROMISE_ALL => {
                let iterable = args.into_iter().next().unwrap_or_else(Value::undefined);
                return Ok(NativeResult::Value(
                    interp.perform_promise_all(module, this, iterable)?,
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
            PROMISE_THEN => return promise_then(interp, &this, args),
            PROMISE_CATCH => {
                let on_rejected = args.into_iter().next().unwrap_or_else(Value::undefined);
                return promise_then(interp, &this, vec![Value::undefined(), on_rejected]);
            }
            PROMISE_WITH_RESOLVERS => {
                return promise_with_resolvers(interp, module, &this).map(NativeResult::Value)
            }
            PROMISE_CAPABILITY_EXECUTOR => return promise_capability_executor(_f, args),
            PROMISE_ALL_RESOLVE_ELEMENT => {
                return promise_all_resolve_element(interp, module, _f, args)
            }
            PROMISE_FINALLY => return promise_finally(interp, module, &this, args),
            PROMISE_FINALLY_HANDLER => return promise_finally_handler(interp, module, _f, args),
            PROMISE_FINALLY_VALUE => return promise_finally_value(_f),
            PROMISE_RESOLVING_FULFILL | PROMISE_RESOLVING_REJECT => {
                let promise = _f.bound_object.clone().ok_or_else(|| {
                    InterpError::Internal("Promise resolving function lost its promise".into())
                })?;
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
            ARRAY_FROM => return array_from(interp, module, &args),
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

pub(crate) enum AwaitedPromise {
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

pub(crate) fn promise_object(value: &Value) -> Option<JsObject> {
    match value.data() {
        ValueData::Object(object) if object.borrow().promise.is_some() => Some(object.clone()),
        _ => None,
    }
}

/// Construct a fresh `%ThrowTypeError%` function object — a native function that
/// throws `TypeError` on any invocation. ECMA-262 specifies a single shared
/// intrinsic; the engine mints a fresh one per unmapped arguments object (the
/// observable contract — read/write/call throws — is preserved, and minting
/// keeps `ArgumentsData` self-contained).
pub(crate) fn make_throw_type_error() -> Value {
    native_fn("%ThrowTypeError%", id::THROW_TYPE_ERROR)
}

/// Construct a fresh Promise belonging to the CURRENT realm: its
/// `[[Prototype]]` is that realm's `%PromisePrototype%`
/// (`Interpreter::promise_prototype_value`), so `promise.constructor` and the
/// real `.then`/`.catch` methods resolve through the realm's own prototype —
/// never through per-access virtual method objects or a foreign realm.
fn new_promise(interp: &Interpreter) -> JsObject {
    let promise = js_runtime::object::ObjectData::promise();
    {
        let mut object = promise.borrow_mut();
        object.proto = Some(interp.promise_prototype_value());
        object
            .constructor_chain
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
pub(crate) fn wire_promise_constructor(realm: &mut js_runtime::Realm) {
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
            ("then", native_fn("then", id::PROMISE_THEN)),
            ("catch", native_fn("catch", id::PROMISE_CATCH)),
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
        function.object.borrow_mut().proto = realm.function_proto.clone();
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
        if object.borrow().proto.is_none() && !Rc::ptr_eq(object, &object_proto) {
            object.borrow_mut().proto = Some(Value::object(object_proto.clone()));
        }
    }
}

/// Turn the Date constructor's placeholder prototype into the realm's
/// `%DatePrototype%`. Date instances and subclasses share this object through
/// ordinary `GetPrototypeFromConstructor`; the time value itself remains in
/// the non-reflectable `ObjectData::date_value` internal slot.
pub(crate) fn wire_date_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("Date").cloned() else {
        return;
    };
    let prototype = crate::interp::get_property(&constructor, &Value::string("prototype"));
    let Some(prototype) = obj_as_object(&prototype).cloned() else {
        return;
    };
    let attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    {
        let mut data = prototype.borrow_mut();
        data.class = "Date";
        data.proto = realm.object_proto.clone().map(Value::object);
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor,
                attr,
            },
        );
        for (name, length) in [
            ("toString", 0),
            ("toDateString", 0),
            ("toTimeString", 0),
            ("toLocaleString", 0),
            ("toLocaleDateString", 0),
            ("toLocaleTimeString", 0),
            ("valueOf", 0),
            ("getTime", 0),
            ("getFullYear", 0),
            ("getUTCFullYear", 0),
            ("getMonth", 0),
            ("getUTCMonth", 0),
            ("getDate", 0),
            ("getUTCDate", 0),
            ("getDay", 0),
            ("getUTCDay", 0),
            ("getHours", 0),
            ("getUTCHours", 0),
            ("getMinutes", 0),
            ("getUTCMinutes", 0),
            ("getSeconds", 0),
            ("getUTCSeconds", 0),
            ("getMilliseconds", 0),
            ("getUTCMilliseconds", 0),
            ("getTimezoneOffset", 0),
            ("setTime", 1),
            ("setMilliseconds", 1),
            ("setUTCMilliseconds", 1),
            ("setSeconds", 2),
            ("setUTCSeconds", 2),
            ("setMinutes", 3),
            ("setUTCMinutes", 3),
            ("setHours", 4),
            ("setUTCHours", 4),
            ("setDate", 1),
            ("setUTCDate", 1),
            ("setMonth", 2),
            ("setUTCMonth", 2),
            ("setFullYear", 3),
            ("setUTCFullYear", 3),
            ("toUTCString", 0),
            ("toGMTString", 0),
            ("toISOString", 0),
            ("toJSON", 1),
            ("toTemporalInstant", 0),
            ("getYear", 0),
            ("setYear", 1),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: native_fn_with_length(name, id::DATE_PROTO_METHOD, length),
                    attr,
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_primitive().id,
            PropertyDescriptor::Data {
                value: native_fn_with_length("[Symbol.toPrimitive]", id::DATE_PROTO_METHOD, 1),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.date_proto = Some(prototype);
}

pub(crate) fn install_temporal_intrinsics(realm: &mut js_runtime::Realm) {
    use id::*;
    let function_proto = realm.function_proto.clone();
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Temporal.PlainDate";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let constructor = native_fn_with_length("PlainDate", TEMPORAL_PLAIN_DATE_CTOR, 3);
    if let Some(function) = constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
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
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_DATE_FROM, 1),
            ("compare", TEMPORAL_PLAIN_DATE_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: Attribute {
                        writable: true,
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
    {
        let mut data = prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_DATE_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_DATE_WITH, 1),
            ("withCalendar", TEMPORAL_PLAIN_DATE_WITH_CALENDAR, 1),
            ("until", TEMPORAL_PLAIN_DATE_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_DATE_SINCE, 1),
            ("add", TEMPORAL_PLAIN_DATE_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_DATE_SUBTRACT, 1),
            ("toPlainDateTime", TEMPORAL_PLAIN_DATE_TO_PLAIN_DATE_TIME, 0),
            ("toPlainMonthDay", TEMPORAL_PLAIN_DATE_TO_PLAIN_MONTH_DAY, 0),
            (
                "toPlainYearMonth",
                TEMPORAL_PLAIN_DATE_TO_PLAIN_YEAR_MONTH,
                0,
            ),
            ("toZonedDateTime", TEMPORAL_PLAIN_DATE_TO_ZONED_DATE_TIME, 1),
            ("toString", TEMPORAL_PLAIN_DATE_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_DATE_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_PLAIN_DATE_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_PLAIN_DATE_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("year", TEMPORAL_PLAIN_DATE_YEAR),
            ("month", TEMPORAL_PLAIN_DATE_MONTH),
            ("monthCode", TEMPORAL_PLAIN_DATE_MONTH_CODE),
            ("day", TEMPORAL_PLAIN_DATE_DAY),
            ("dayOfWeek", TEMPORAL_PLAIN_DATE_DAY_OF_WEEK),
            ("dayOfYear", TEMPORAL_PLAIN_DATE_DAY_OF_YEAR),
            ("weekOfYear", TEMPORAL_PLAIN_DATE_WEEK_OF_YEAR),
            ("yearOfWeek", TEMPORAL_PLAIN_DATE_YEAR_OF_WEEK),
            ("daysInWeek", TEMPORAL_PLAIN_DATE_DAYS_IN_WEEK),
            ("daysInMonth", TEMPORAL_PLAIN_DATE_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_PLAIN_DATE_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_PLAIN_DATE_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_PLAIN_DATE_IN_LEAP_YEAR),
            ("calendarId", TEMPORAL_PLAIN_DATE_CALENDAR_ID),
            ("era", TEMPORAL_PLAIN_DATE_ERA),
            ("eraYear", TEMPORAL_PLAIN_DATE_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainDate"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_date_proto = Some(prototype);

    let duration_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = duration_prototype.borrow_mut();
        data.class = "Temporal.Duration";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let duration_constructor = native_fn_with_length("Duration", TEMPORAL_DURATION_CTOR, 0);
    if let Some(function) = duration_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(duration_prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        let from = native_fn_with_length("from", TEMPORAL_DURATION_FROM, 1);
        if let Some(function) = from.as_function() {
            function.object.borrow_mut().proto = function_proto.clone();
        }
        object.insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: from,
                attr: method_attr,
            },
        );
        let compare = native_fn_with_length("compare", TEMPORAL_DURATION_COMPARE, 2);
        if let Some(function) = compare.as_function() {
            function.object.borrow_mut().proto = function_proto.clone();
        }
        object.insert_string_property(
            "compare".into(),
            PropertyDescriptor::Data {
                value: compare,
                attr: method_attr,
            },
        );
    }
    {
        let mut data = duration_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: duration_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("add", TEMPORAL_DURATION_ADD, 1),
            ("subtract", TEMPORAL_DURATION_SUBTRACT, 1),
            ("with", TEMPORAL_DURATION_WITH, 1),
            ("round", TEMPORAL_DURATION_ROUND, 1),
            ("total", TEMPORAL_DURATION_TOTAL, 1),
            ("negated", TEMPORAL_DURATION_NEGATED, 0),
            ("abs", TEMPORAL_DURATION_ABS, 0),
            ("toString", TEMPORAL_DURATION_TO_STRING, 0),
            ("toJSON", TEMPORAL_DURATION_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_DURATION_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_DURATION_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("years", TEMPORAL_DURATION_YEARS),
            ("months", TEMPORAL_DURATION_MONTHS),
            ("weeks", TEMPORAL_DURATION_WEEKS),
            ("days", TEMPORAL_DURATION_DAYS),
            ("hours", TEMPORAL_DURATION_HOURS),
            ("minutes", TEMPORAL_DURATION_MINUTES),
            ("seconds", TEMPORAL_DURATION_SECONDS),
            ("milliseconds", TEMPORAL_DURATION_MILLISECONDS),
            ("microseconds", TEMPORAL_DURATION_MICROSECONDS),
            ("nanoseconds", TEMPORAL_DURATION_NANOSECONDS),
            ("sign", TEMPORAL_DURATION_SIGN),
            ("blank", TEMPORAL_DURATION_BLANK),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.Duration"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_duration_proto = Some(duration_prototype);

    let plain_date_time_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = plain_date_time_prototype.borrow_mut();
        data.class = "Temporal.PlainDateTime";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let plain_date_time_constructor =
        native_fn_with_length("PlainDateTime", TEMPORAL_PLAIN_DATE_TIME_CTOR, 3);
    if let Some(function) = plain_date_time_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(plain_date_time_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_DATE_TIME_FROM, 1),
            ("compare", TEMPORAL_PLAIN_DATE_TIME_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = plain_date_time_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: plain_date_time_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_DATE_TIME_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_DATE_TIME_WITH, 1),
            ("round", TEMPORAL_PLAIN_DATE_TIME_ROUND, 1),
            ("until", TEMPORAL_PLAIN_DATE_TIME_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_DATE_TIME_SINCE, 1),
            ("withCalendar", TEMPORAL_PLAIN_DATE_TIME_WITH_CALENDAR, 1),
            (
                "toZonedDateTime",
                TEMPORAL_PLAIN_DATE_TIME_TO_ZONED_DATE_TIME,
                1,
            ),
            ("add", TEMPORAL_PLAIN_DATE_TIME_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_DATE_TIME_SUBTRACT, 1),
            ("toPlainDate", TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_DATE, 0),
            ("toPlainTime", TEMPORAL_PLAIN_DATE_TIME_TO_PLAIN_TIME, 0),
            ("withPlainTime", TEMPORAL_PLAIN_DATE_TIME_WITH_PLAIN_TIME, 0),
            ("toString", TEMPORAL_PLAIN_DATE_TIME_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_DATE_TIME_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_PLAIN_DATE_TIME_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_PLAIN_DATE_TIME_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("year", TEMPORAL_PLAIN_DATE_TIME_YEAR),
            ("month", TEMPORAL_PLAIN_DATE_TIME_MONTH),
            ("monthCode", TEMPORAL_PLAIN_DATE_TIME_MONTH_CODE),
            ("day", TEMPORAL_PLAIN_DATE_TIME_DAY),
            ("hour", TEMPORAL_PLAIN_DATE_TIME_HOUR),
            ("minute", TEMPORAL_PLAIN_DATE_TIME_MINUTE),
            ("second", TEMPORAL_PLAIN_DATE_TIME_SECOND),
            ("millisecond", TEMPORAL_PLAIN_DATE_TIME_MILLISECOND),
            ("microsecond", TEMPORAL_PLAIN_DATE_TIME_MICROSECOND),
            ("nanosecond", TEMPORAL_PLAIN_DATE_TIME_NANOSECOND),
            ("calendarId", TEMPORAL_PLAIN_DATE_TIME_CALENDAR_ID),
            ("dayOfWeek", TEMPORAL_PLAIN_DATE_TIME_DAY_OF_WEEK),
            ("dayOfYear", TEMPORAL_PLAIN_DATE_TIME_DAY_OF_YEAR),
            ("weekOfYear", TEMPORAL_PLAIN_DATE_TIME_WEEK_OF_YEAR),
            ("yearOfWeek", TEMPORAL_PLAIN_DATE_TIME_YEAR_OF_WEEK),
            ("daysInWeek", TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_WEEK),
            ("daysInMonth", TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_PLAIN_DATE_TIME_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_PLAIN_DATE_TIME_IN_LEAP_YEAR),
            ("era", TEMPORAL_PLAIN_DATE_TIME_ERA),
            ("eraYear", TEMPORAL_PLAIN_DATE_TIME_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainDateTime"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_date_time_proto = Some(plain_date_time_prototype);

    let plain_time_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = plain_time_prototype.borrow_mut();
        data.class = "Temporal.PlainTime";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let plain_time_constructor = native_fn_with_length("PlainTime", TEMPORAL_PLAIN_TIME_CTOR, 0);
    if let Some(function) = plain_time_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(plain_time_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_TIME_FROM, 1),
            ("compare", TEMPORAL_PLAIN_TIME_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = plain_time_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: plain_time_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_TIME_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_TIME_WITH, 1),
            ("round", TEMPORAL_PLAIN_TIME_ROUND, 1),
            ("until", TEMPORAL_PLAIN_TIME_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_TIME_SINCE, 1),
            ("add", TEMPORAL_PLAIN_TIME_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_TIME_SUBTRACT, 1),
            ("toString", TEMPORAL_PLAIN_TIME_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_TIME_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_PLAIN_TIME_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_PLAIN_TIME_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("hour", TEMPORAL_PLAIN_TIME_HOUR),
            ("minute", TEMPORAL_PLAIN_TIME_MINUTE),
            ("second", TEMPORAL_PLAIN_TIME_SECOND),
            ("millisecond", TEMPORAL_PLAIN_TIME_MILLISECOND),
            ("microsecond", TEMPORAL_PLAIN_TIME_MICROSECOND),
            ("nanosecond", TEMPORAL_PLAIN_TIME_NANOSECOND),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainTime"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_time_proto = Some(plain_time_prototype);

    let instant_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = instant_prototype.borrow_mut();
        data.class = "Temporal.Instant";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let instant_constructor = native_fn_with_length("Instant", TEMPORAL_INSTANT_CTOR, 1);
    if let Some(function) = instant_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(instant_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_INSTANT_FROM, 1),
            (
                "fromEpochMilliseconds",
                TEMPORAL_INSTANT_FROM_EPOCH_MILLISECONDS,
                1,
            ),
            (
                "fromEpochNanoseconds",
                TEMPORAL_INSTANT_FROM_EPOCH_NANOSECONDS,
                1,
            ),
            ("compare", TEMPORAL_INSTANT_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = instant_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: instant_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_INSTANT_EQUALS, 1),
            ("round", TEMPORAL_INSTANT_ROUND, 1),
            ("until", TEMPORAL_INSTANT_UNTIL, 1),
            ("since", TEMPORAL_INSTANT_SINCE, 1),
            ("add", TEMPORAL_INSTANT_ADD, 1),
            ("subtract", TEMPORAL_INSTANT_SUBTRACT, 1),
            (
                "toZonedDateTimeISO",
                TEMPORAL_INSTANT_TO_ZONED_DATE_TIME_ISO,
                1,
            ),
            ("toString", TEMPORAL_INSTANT_TO_STRING, 0),
            ("toJSON", TEMPORAL_INSTANT_TO_JSON, 0),
            ("toLocaleString", TEMPORAL_INSTANT_TO_LOCALE_STRING, 0),
            ("valueOf", TEMPORAL_INSTANT_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("epochMilliseconds", TEMPORAL_INSTANT_EPOCH_MILLISECONDS),
            ("epochNanoseconds", TEMPORAL_INSTANT_EPOCH_NANOSECONDS),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.Instant"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_instant_proto = Some(instant_prototype);

    let zoned_prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = zoned_prototype.borrow_mut();
        data.class = "Temporal.ZonedDateTime";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let zoned_constructor =
        native_fn_with_length("ZonedDateTime", TEMPORAL_ZONED_DATE_TIME_CTOR, 2);
    if let Some(function) = zoned_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(zoned_prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_ZONED_DATE_TIME_FROM, 1),
            ("compare", TEMPORAL_ZONED_DATE_TIME_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = zoned_prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: zoned_constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_ZONED_DATE_TIME_EQUALS, 1),
            ("with", TEMPORAL_ZONED_DATE_TIME_WITH, 1),
            ("round", TEMPORAL_ZONED_DATE_TIME_ROUND, 1),
            ("until", TEMPORAL_ZONED_DATE_TIME_UNTIL, 1),
            ("since", TEMPORAL_ZONED_DATE_TIME_SINCE, 1),
            ("withCalendar", TEMPORAL_ZONED_DATE_TIME_WITH_CALENDAR, 1),
            ("startOfDay", TEMPORAL_ZONED_DATE_TIME_START_OF_DAY, 0),
            (
                "getTimeZoneTransition",
                TEMPORAL_ZONED_DATE_TIME_GET_TIME_ZONE_TRANSITION,
                1,
            ),
            ("add", TEMPORAL_ZONED_DATE_TIME_ADD, 1),
            ("subtract", TEMPORAL_ZONED_DATE_TIME_SUBTRACT, 1),
            ("withTimeZone", TEMPORAL_ZONED_DATE_TIME_WITH_TIME_ZONE, 1),
            ("toInstant", TEMPORAL_ZONED_DATE_TIME_TO_INSTANT, 0),
            ("toPlainDate", TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE, 0),
            ("toPlainTime", TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_TIME, 0),
            (
                "toPlainDateTime",
                TEMPORAL_ZONED_DATE_TIME_TO_PLAIN_DATE_TIME,
                0,
            ),
            ("withPlainTime", TEMPORAL_ZONED_DATE_TIME_WITH_PLAIN_TIME, 0),
            ("toString", TEMPORAL_ZONED_DATE_TIME_TO_STRING, 0),
            ("toJSON", TEMPORAL_ZONED_DATE_TIME_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_ZONED_DATE_TIME_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_ZONED_DATE_TIME_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            (
                "epochMilliseconds",
                TEMPORAL_ZONED_DATE_TIME_EPOCH_MILLISECONDS,
            ),
            (
                "epochNanoseconds",
                TEMPORAL_ZONED_DATE_TIME_EPOCH_NANOSECONDS,
            ),
            ("timeZoneId", TEMPORAL_ZONED_DATE_TIME_TIME_ZONE_ID),
            ("calendarId", TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID),
            ("calendar", TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID),
            ("year", TEMPORAL_ZONED_DATE_TIME_YEAR),
            ("month", TEMPORAL_ZONED_DATE_TIME_MONTH),
            ("monthCode", TEMPORAL_ZONED_DATE_TIME_MONTH_CODE),
            ("day", TEMPORAL_ZONED_DATE_TIME_DAY),
            ("hour", TEMPORAL_ZONED_DATE_TIME_HOUR),
            ("minute", TEMPORAL_ZONED_DATE_TIME_MINUTE),
            ("second", TEMPORAL_ZONED_DATE_TIME_SECOND),
            ("millisecond", TEMPORAL_ZONED_DATE_TIME_MILLISECOND),
            ("microsecond", TEMPORAL_ZONED_DATE_TIME_MICROSECOND),
            ("nanosecond", TEMPORAL_ZONED_DATE_TIME_NANOSECOND),
            ("offset", TEMPORAL_ZONED_DATE_TIME_OFFSET),
            (
                "offsetNanoseconds",
                TEMPORAL_ZONED_DATE_TIME_OFFSET_NANOSECONDS,
            ),
            ("dayOfWeek", TEMPORAL_ZONED_DATE_TIME_DAY_OF_WEEK),
            ("dayOfYear", TEMPORAL_ZONED_DATE_TIME_DAY_OF_YEAR),
            ("weekOfYear", TEMPORAL_ZONED_DATE_TIME_WEEK_OF_YEAR),
            ("yearOfWeek", TEMPORAL_ZONED_DATE_TIME_YEAR_OF_WEEK),
            ("daysInWeek", TEMPORAL_ZONED_DATE_TIME_DAYS_IN_WEEK),
            ("daysInMonth", TEMPORAL_ZONED_DATE_TIME_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_ZONED_DATE_TIME_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_ZONED_DATE_TIME_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_ZONED_DATE_TIME_IN_LEAP_YEAR),
            ("hoursInDay", TEMPORAL_ZONED_DATE_TIME_HOURS_IN_DAY),
            ("era", TEMPORAL_ZONED_DATE_TIME_ERA),
            ("eraYear", TEMPORAL_ZONED_DATE_TIME_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.ZonedDateTime"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_zoned_date_time_proto = Some(zoned_prototype);

    let plain_month_day_constructor =
        install_temporal_plain_month_day_intrinsic(realm, &function_proto, method_attr);
    let plain_year_month_constructor =
        install_temporal_plain_year_month_intrinsic(realm, &function_proto, method_attr);
    let temporal_now = install_temporal_now_intrinsic(realm, &function_proto, method_attr);

    let temporal = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = temporal.borrow_mut();
        data.class = "Temporal";
        data.proto = realm.object_proto.clone().map(Value::object);
        for (name, value) in [
            ("PlainDate", constructor),
            ("PlainDateTime", plain_date_time_constructor),
            ("PlainTime", plain_time_constructor),
            ("Instant", instant_constructor),
            ("Duration", duration_constructor),
            ("ZonedDateTime", zoned_constructor),
            ("PlainMonthDay", plain_month_day_constructor),
            ("PlainYearMonth", plain_year_month_constructor),
            ("Now", temporal_now),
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
                value: Value::string("Temporal"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm
        .globals
        .insert("Temporal".into(), Value::object(temporal));
}

fn install_temporal_now_intrinsic(
    realm: &mut js_runtime::Realm,
    function_proto: &Option<Value>,
    method_attr: Attribute,
) -> Value {
    use id::*;
    let now = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = now.borrow_mut();
        data.class = "Temporal.Now";
        data.proto = realm.object_proto.clone().map(Value::object);
        for (name, native, length) in [
            ("instant", TEMPORAL_NOW_INSTANT, 0),
            ("zonedDateTimeISO", TEMPORAL_NOW_ZONED_DATE_TIME_ISO, 0),
            ("plainDateTimeISO", TEMPORAL_NOW_PLAIN_DATE_TIME_ISO, 0),
            ("plainDateISO", TEMPORAL_NOW_PLAIN_DATE_ISO, 0),
            ("plainTimeISO", TEMPORAL_NOW_PLAIN_TIME_ISO, 0),
            ("timeZoneId", TEMPORAL_NOW_TIME_ZONE_ID, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.Now"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    Value::object(now)
}

fn install_temporal_plain_month_day_intrinsic(
    realm: &mut js_runtime::Realm,
    function_proto: &Option<Value>,
    method_attr: Attribute,
) -> Value {
    use id::*;
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Temporal.PlainMonthDay";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let constructor = native_fn_with_length("PlainMonthDay", TEMPORAL_PLAIN_MONTH_DAY_CTOR, 2);
    if let Some(function) = constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        let from = native_fn_with_length("from", TEMPORAL_PLAIN_MONTH_DAY_FROM, 1);
        if let Some(function) = from.as_function() {
            function.object.borrow_mut().proto = function_proto.clone();
        }
        object.insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: from,
                attr: method_attr,
            },
        );
    }
    {
        let mut data = prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_MONTH_DAY_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_MONTH_DAY_WITH, 1),
            ("toPlainDate", TEMPORAL_PLAIN_MONTH_DAY_TO_PLAIN_DATE, 1),
            ("toString", TEMPORAL_PLAIN_MONTH_DAY_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_MONTH_DAY_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_PLAIN_MONTH_DAY_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_PLAIN_MONTH_DAY_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("monthCode", TEMPORAL_PLAIN_MONTH_DAY_MONTH_CODE),
            ("day", TEMPORAL_PLAIN_MONTH_DAY_DAY),
            ("calendarId", TEMPORAL_PLAIN_MONTH_DAY_CALENDAR_ID),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainMonthDay"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_month_day_proto = Some(prototype);
    constructor
}

fn install_temporal_plain_year_month_intrinsic(
    realm: &mut js_runtime::Realm,
    function_proto: &Option<Value>,
    method_attr: Attribute,
) -> Value {
    use id::*;
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Temporal.PlainYearMonth";
        data.proto = realm.object_proto.clone().map(Value::object);
    }
    let constructor = native_fn_with_length("PlainYearMonth", TEMPORAL_PLAIN_YEAR_MONTH_CTOR, 2);
    if let Some(function) = constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute::read_only(),
            },
        );
        for (name, native, length) in [
            ("from", TEMPORAL_PLAIN_YEAR_MONTH_FROM, 1),
            ("compare", TEMPORAL_PLAIN_YEAR_MONTH_COMPARE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            object.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
    }
    {
        let mut data = prototype.borrow_mut();
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr: method_attr,
            },
        );
        for (name, native, length) in [
            ("equals", TEMPORAL_PLAIN_YEAR_MONTH_EQUALS, 1),
            ("with", TEMPORAL_PLAIN_YEAR_MONTH_WITH, 1),
            ("add", TEMPORAL_PLAIN_YEAR_MONTH_ADD, 1),
            ("subtract", TEMPORAL_PLAIN_YEAR_MONTH_SUBTRACT, 1),
            ("until", TEMPORAL_PLAIN_YEAR_MONTH_UNTIL, 1),
            ("since", TEMPORAL_PLAIN_YEAR_MONTH_SINCE, 1),
            ("toPlainDate", TEMPORAL_PLAIN_YEAR_MONTH_TO_PLAIN_DATE, 1),
            ("toString", TEMPORAL_PLAIN_YEAR_MONTH_TO_STRING, 0),
            ("toJSON", TEMPORAL_PLAIN_YEAR_MONTH_TO_JSON, 0),
            (
                "toLocaleString",
                TEMPORAL_PLAIN_YEAR_MONTH_TO_LOCALE_STRING,
                0,
            ),
            ("valueOf", TEMPORAL_PLAIN_YEAR_MONTH_VALUE_OF, 0),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        for (name, native) in [
            ("year", TEMPORAL_PLAIN_YEAR_MONTH_YEAR),
            ("month", TEMPORAL_PLAIN_YEAR_MONTH_MONTH),
            ("monthCode", TEMPORAL_PLAIN_YEAR_MONTH_MONTH_CODE),
            ("daysInMonth", TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_MONTH),
            ("daysInYear", TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_YEAR),
            ("monthsInYear", TEMPORAL_PLAIN_YEAR_MONTH_MONTHS_IN_YEAR),
            ("inLeapYear", TEMPORAL_PLAIN_YEAR_MONTH_IN_LEAP_YEAR),
            ("calendarId", TEMPORAL_PLAIN_YEAR_MONTH_CALENDAR_ID),
            ("era", TEMPORAL_PLAIN_YEAR_MONTH_ERA),
            ("eraYear", TEMPORAL_PLAIN_YEAR_MONTH_ERA_YEAR),
        ] {
            let getter = native_fn_with_length(&format!("get {name}"), native, 0);
            if let Some(function) = getter.as_function() {
                function.object.borrow_mut().proto = function_proto.clone();
            }
            data.insert_string_property(
                name.into(),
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
        data.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Temporal.PlainYearMonth"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.temporal_plain_year_month_proto = Some(prototype);
    constructor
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

/// `%AggregateError%.[[Prototype]]` is `%Error%`, not
/// `%FunctionPrototype%`. Run after `wire_function_constructor`, whose graph
/// walk first assigns the common function prototype to every native callable.
pub(crate) fn wire_aggregate_error_constructor_inheritance(realm: &mut js_runtime::Realm) {
    let Some(error) = realm.globals.get("Error").cloned() else {
        return;
    };
    let Some(aggregate) = realm.globals.get("AggregateError") else {
        return;
    };
    if let Some(function) = aggregate.as_function() {
        function.object.borrow_mut().proto = Some(error);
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
    let identity = Rc::as_ptr(&object) as usize;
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

/// Mint the realm's `%AsyncIteratorPrototype%` (ECMA-262 27.1.4): a fresh
/// ordinary object whose `[[Prototype]]` is `%ObjectPrototype%` and whose
/// `%Symbol.asyncIterator%` is the identity (returns `this`). This is the
/// `[[Prototype]]` of `%AsyncFromSyncIteratorPrototype%`, completing the wrapper
/// chain `wrapper → %AsyncFromSyncIteratorPrototype% → %AsyncIteratorPrototype%
/// → %ObjectPrototype%`. Cached on `realm.async_iterator_proto`. Idempotent.
pub(crate) fn install_async_iterator_prototype(realm: &mut js_runtime::Realm) {
    if realm.async_iterator_proto.is_some() {
        return;
    }
    let proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut p = proto.borrow_mut();
        p.proto = realm
            .object_proto
            .as_ref()
            .map(|h| Value::object(h.clone()));
        // %Symbol.asyncIterator% is the identity method (27.1.4.2): `this`.
        p.symbol_properties.insert(
            js_runtime::value::JsSymbol::async_iterator().id,
            PropertyDescriptor::Data {
                value: native_fn("[Symbol.asyncIterator]", id::ASYNC_ITERATOR_IDENTITY),
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.async_iterator_proto = Some(proto);
}

/// Install the async-generator intrinsic prototype chain:
///
/// `async generator instance → function.prototype → %AsyncGeneratorPrototype%
/// → %AsyncIteratorPrototype% → %ObjectPrototype%`, while async generator
/// functions themselves inherit from `%AsyncGeneratorFunctionPrototype%`.
pub(crate) fn install_async_generator_intrinsics(realm: &mut js_runtime::Realm) {
    if realm.async_generator_proto.is_some() {
        return;
    }
    install_async_iterator_prototype(realm);
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };

    let generator_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = generator_proto.borrow_mut();
        prototype.class = "AsyncGenerator";
        prototype.proto = realm
            .async_iterator_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()));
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
                value: Value::string("AsyncGenerator"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    let function_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = function_proto.borrow_mut();
        prototype.class = "Function";
        prototype.proto = realm.function_proto.clone();
        prototype.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(generator_proto.clone()),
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
                value: Value::string("AsyncGeneratorFunction"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    let mut constructor = native_fn_with_length(
        "AsyncGeneratorFunction",
        id::ASYNC_GENERATOR_FUNCTION_CTOR,
        1,
    );
    if let Some(function) = constructor.as_function_mut() {
        function.object.borrow_mut().function_realm = Some(realm.realm_id);
        function.object.borrow_mut().proto = realm.function_proto.clone();
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(function_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    function_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: constructor,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    generator_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: Value::object(function_proto.clone()),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    realm.async_generator_function_proto = Some(function_proto);
    realm.async_generator_proto = Some(generator_proto);
}

// ---- %AsyncFromSyncIterator% (ECMA-262 25.1.4) -------------------------------
//
// `for await (x of syncIterable)` adapts the sync iterator into an async
// iterator via `CreateAsyncFromSyncIterator`: a wrapper object whose
// `[[Prototype]]` is `%AsyncFromSyncIteratorPrototype%` and whose
// `[[SyncIteratorRecord]]` slot holds the sync record. The prototype's
// `next`/`return`/`throw` are native methods that build the
// `AsyncFromSyncIteratorContinuation` promise, so the `for await` opcodes treat
// a wrapper exactly like a native async iterator — they call `.next()`, await
// the returned Promise, and read `done`/`value` off the resolved IteratorResult.
// The value unwrap (PromiseResolve + await) happens INSIDE the continuation, so
// no `AwaitIfAsyncFromSync` opcode is needed.

/// Mint the realm's `%AsyncFromSyncIteratorPrototype%` with the intrinsic
/// `next`/`return`/`throw` and cache it on the realm. Called once during
/// interpreter bootstrap.
pub(crate) fn install_async_from_sync_prototype(realm: &mut js_runtime::Realm) {
    use id::*;
    // %AsyncFromSyncIteratorPrototype%.[[Prototype]] is %AsyncIteratorPrototype%
    // (ECMA-262 27.1.5.2), NOT %ObjectPrototype% — mint it first so the chain
    // wrapper → %AsyncFromSyncIteratorPrototype% → %AsyncIteratorPrototype% →
    // %ObjectPrototype% is correct.
    install_async_iterator_prototype(realm);
    let proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut p = proto.borrow_mut();
        p.proto = realm
            .async_iterator_proto
            .as_ref()
            .map(|h| Value::object(h.clone()));
        let method = |id: u16| PropertyDescriptor::Data {
            value: native_fn("", id),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        };
        p.properties
            .insert("next".to_string(), method(ASYNC_FROM_SYNC_NEXT));
        p.properties
            .insert("return".to_string(), method(ASYNC_FROM_SYNC_RETURN));
        p.properties
            .insert("throw".to_string(), method(ASYNC_FROM_SYNC_THROW));
        p.symbol_properties.insert(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Async-from-Sync Iterator"),
                attr: Attribute::read_only(),
            },
        );
    }
    realm.async_from_sync_proto = Some(proto);
}

/// Build a `%AsyncFromSyncIterator%` wrapper around `sync_record`. The wrapper
/// is an ordinary object linked to `%AsyncFromSyncIteratorPrototype%` carrying
/// the sync record in its `async_from_sync` slot; its `next`/`return`/`throw`
/// resolve through the prototype.
pub(crate) fn make_async_from_sync_iterator(
    proto: Value,
    sync_record: js_runtime::value::IteratorRecord,
) -> Value {
    let wrapper = js_runtime::object::ObjectData::new_handle();
    {
        let mut w = wrapper.borrow_mut();
        w.proto = Some(proto);
        w.async_from_sync = Some(Box::new(sync_record));
    }
    Value::object(wrapper)
}

/// Read the `[[SyncIteratorRecord]]` slot off an async-from-sync wrapper
/// (`this` of a prototype method). Throws if `this` is not such a wrapper.
fn async_from_sync_record(this: &Value) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    match this.data() {
        ValueData::Object(o) => o
            .borrow()
            .async_from_sync
            .as_ref()
            .map(|r| (**r).clone())
            .ok_or_else(|| InterpError::Throw(type_error_value("not an Async-from-Sync iterator"))),
        _ => Err(InterpError::Throw(type_error_value(
            "not an Async-from-Sync iterator",
        ))),
    }
}

/// Unwrap a step result from an %AsyncFromSyncIteratorPrototype% method,
/// converting an abrupt Throw into a rejected-Promise `NativeResult`
/// (ECMA-262 27.5.1.1.1 IfAbruptRejectPromise): the wrapper's methods surface
/// every sync-iterator abrupt (a `next()`/`return()`/`throw()` call throw, a
/// `done`/`value` getter throw, a non-callable lookup) as a rejected Promise —
/// never a synchronous throw. Internal (non-throw) errors still propagate.
macro_rules! afs_reject_on_throw {
    ($interp:expr, $expr:expr) => {
        match $expr {
            Ok(value) => value,
            Err(InterpError::Throw(reason)) => {
                return Ok(NativeResult::Value(promise_rejected($interp, reason)));
            }
            Err(error) => return Err(error),
        }
    };
}

/// The `F` passed to `Invoke(valueWrapperPromise, "then", « F »)` in
/// `AsyncFromSyncIteratorContinuation`: maps the awaited value `v` to
/// `CreateIterResultObject(v, done)` (ECMA-262 27.1.5.4 step 9). `done` is
/// bound as the single bound argument; the fulfilled value arrives as the call
/// argument. The value is NOT forced to undefined when done — IteratorValue is
/// always read, and the result carries the resolved value verbatim.
fn async_from_sync_value_fn(done: bool) -> Value {
    let mut f = JsFunction::new("AsyncFromSyncIterator value unwrap", 0, 1);
    f.native = Some(id::ASYNC_FROM_SYNC_VALUE_HANDLER);
    f.bound_args = vec![Value::boolean(done)];
    Value::function(f)
}

/// `AsyncFromSyncIteratorContinuation(result)` (ECMA-262 27.1.5.4): adapt a
/// sync iterator `result` into a Promise resolving to `{value, done}` with the
/// value awaited through `PromiseResolve`. Steps: read `done` (Get + ToBoolean);
/// read `value` via IteratorValue (ALWAYS, regardless of done); PromiseResolve
/// the value (an OBSERVABLE `constructor` lookup — the microtask-precision tests
/// count it); return `Invoke(valueWrapperPromise, "then", « F »)`. Each `?`
/// rejects the capability (IfAbruptRejectPromise) rather than throwing.
fn async_from_sync_continuation(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    result: Value,
) -> Result<NativeResult, InterpError> {
    if !result.is_object() {
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator result is not an object"),
        )));
    }
    let done_v = afs_reject_on_throw!(
        interp,
        interp.get_property_value(modules, &result, &Value::string("done"), &result)
    );
    let done = is_truthy(&done_v);
    // IteratorValue(result) — Get(result, "value") is ALWAYS performed, even
    // when done is true (27.1.5.4 step 4); an abrupt getter rejects here.
    let value_wrapper = afs_reject_on_throw!(
        interp,
        interp.get_property_value(modules, &result, &Value::string("value"), &result)
    );
    // PromiseResolve(%Promise%, valueWrapper) — IfAbruptRejectPromise.
    let value_wrapper_promise =
        afs_reject_on_throw!(interp, promise_resolved(interp, modules, value_wrapper));
    // Invoke(valueWrapperPromise, "then", « F ») — F builds {value: v, done}.
    let f = async_from_sync_value_fn(done);
    promise_then(interp, &value_wrapper_promise, vec![f])
}

/// `%AsyncFromSyncIteratorPrototype%.next ( [ value ] )` (ECMA-262 27.1.5.2.1):
/// `IteratorNext` the sync iterator (presence-aware value arg), then build the
/// continuation. Every abrupt rejects the capability (IfAbruptRejectPromise).
pub(crate) fn async_from_sync_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let record = afs_reject_on_throw!(interp, async_from_sync_record(this));
    let value_arg = args.into_iter().next();
    // IteratorNext: Call(nextMethod, iterator, « value ») when value is present,
    // else Call(nextMethod, iterator) — presence, not undefined-ness, decides.
    let next_args = match &value_arg {
        Some(v) => vec![v.clone()],
        None => Vec::new(),
    };
    let result = afs_reject_on_throw!(
        interp,
        interp.call_value(
            modules,
            record.next_method.clone(),
            next_args,
            record.iterator.clone()
        )
    );
    // IteratorNext step 3: non-object result throws TypeError → IfAbruptRejectPromise.
    if !result.is_object() {
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator result is not an object"),
        )));
    }
    async_from_sync_continuation(interp, modules, result)
}

/// `%AsyncFromSyncIteratorPrototype%.return ( [ value ] )` (ECMA-262
/// 27.1.5.2.2): `GetMethod(iterator, "return")`; if absent, resolve to
/// `{value: suppliedValue, done: true}`; else call it (presence-aware) and build
/// the continuation. Every abrupt rejects the capability.
pub(crate) fn async_from_sync_return(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let record = afs_reject_on_throw!(interp, async_from_sync_record(this));
    let value_arg = args.into_iter().next();
    let return_method = afs_reject_on_throw!(
        interp,
        interp.get_optional_method(modules, &record.iterator, Value::string("return"))
    );
    let Some(return_method) = return_method else {
        // No sync `return` → resolve to {value: suppliedValue, done: true}
        // (27.1.5.2.2 step 8). suppliedValue is the arg, or undefined if absent.
        let v = value_arg.unwrap_or_else(Value::undefined);
        let p = promise_resolved(interp, modules, crate::interp::iter_result(v, true))?;
        return Ok(NativeResult::Value(p));
    };
    // Call return with « value » when value is present, else with no args
    // (27.1.5.2.2 step 9-10) — presence, not undefined-ness, decides.
    let call_args = match &value_arg {
        Some(v) => vec![v.clone()],
        None => Vec::new(),
    };
    let result = afs_reject_on_throw!(
        interp,
        interp.call_value(modules, return_method, call_args, record.iterator.clone())
    );
    if !result.is_object() {
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator result is not an object"),
        )));
    }
    async_from_sync_continuation(interp, modules, result)
}

/// `%AsyncFromSyncIteratorPrototype%.throw ( [ value ] )` (ECMA-262
/// 27.1.5.2.3): `GetMethod(iterator, "throw")`; if absent, close the sync
/// iterator with a NORMAL completion (cleanup) and then reject with a fresh
/// TypeError — the input value is NOT the rejection (step 8). Else call it
/// (presence-aware) and build the continuation. Every abrupt rejects the
/// capability.
pub(crate) fn async_from_sync_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let record = afs_reject_on_throw!(interp, async_from_sync_record(this));
    let value_arg = args.into_iter().next();
    let throw_method = afs_reject_on_throw!(
        interp,
        interp.get_optional_method(modules, &record.iterator, Value::string("throw"))
    );
    let Some(throw_method) = throw_method else {
        // No sync `throw`: close the sync iterator with a NormalCompletion
        // (27.1.5.2.3 step 8c — cleanup; an abrupt from the `return` getter/call
        // rejects here), then reject with a newly created TypeError. The input
        // value is deliberately NOT the rejection (step 8g).
        afs_reject_on_throw!(interp, interp.close_sync_iterator_normal(modules, record));
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator does not have a 'throw' method"),
        )));
    };
    let call_args = match &value_arg {
        Some(v) => vec![v.clone()],
        None => Vec::new(),
    };
    let result = afs_reject_on_throw!(
        interp,
        interp.call_value(modules, throw_method, call_args, record.iterator.clone())
    );
    if !result.is_object() {
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator result is not an object"),
        )));
    }
    async_from_sync_continuation(interp, modules, result)
}

pub(crate) fn promise_pending(interp: &Interpreter) -> JsObject {
    new_promise(interp)
}

pub(crate) fn promise_rejected(interp: &Interpreter, value: Value) -> Value {
    let promise = new_promise(interp);
    promise.borrow_mut().promise.as_mut().unwrap().state = PromiseState::Rejected(value);
    Value::object(promise)
}

pub(crate) fn promise_result(value: &Value) -> Option<AwaitedPromise> {
    let promise = promise_object(value)?;
    let state = promise.borrow().promise.as_ref().unwrap().state.clone();
    Some(match state {
        PromiseState::Pending => AwaitedPromise::Pending,
        PromiseState::Fulfilled(value) => AwaitedPromise::Fulfilled(value),
        PromiseState::Rejected(value) => AwaitedPromise::Rejected(value),
    })
}

fn settle_promise(interp: &mut Interpreter, promise: JsObject, rejected: bool, value: Value) {
    let reactions = {
        let mut object = promise.borrow_mut();
        let data = object.promise.as_mut().expect("Promise object data");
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

pub(crate) fn fulfill_promise(interp: &mut Interpreter, promise: JsObject, value: Value) {
    settle_promise(interp, promise, false, value);
}

pub(crate) fn reject_promise(interp: &mut Interpreter, promise: JsObject, reason: Value) {
    settle_promise(interp, promise, true, reason);
}

pub(crate) fn resolve_promise(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    promise: JsObject,
    value: Value,
) -> Result<(), InterpError> {
    if matches!(value.data(), ValueData::Object(object) if std::rc::Rc::ptr_eq(object, &promise)) {
        reject_promise(
            interp,
            promise,
            type_error_value("a Promise cannot resolve to itself"),
        );
        return Ok(());
    }

    if let Some(source) = promise_object(&value) {
        let reaction = PromiseReaction {
            on_fulfilled: None,
            on_rejected: None,
            result: promise,
            await_id: None,
            promise_all: None,
        };
        let state = {
            let mut source = source.borrow_mut();
            let data = source.promise.as_mut().unwrap();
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
pub(crate) fn promise_resolved(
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
        promise_all: None,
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

fn promise_resolve(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<Value, InterpError> {
    let value = args.into_iter().next().unwrap_or_else(Value::undefined);
    // `Promise.resolve(x)` IS `PromiseResolve(%Promise%, x)` — share the
    // species-aware path so the observable `constructor` lookup and abrupt
    // propagation match `await` and the Async-from-Sync continuation exactly.
    promise_resolved(interp, modules, value)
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

fn promise_constructor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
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
        object_data.promise = Some(PromiseData {
            state: PromiseState::Pending,
            reactions: Vec::new(),
        });
    }
    let executor = args.into_iter().next().unwrap_or_else(Value::undefined);
    if !executor.is_function() {
        return Err(InterpError::Throw(type_error_value(
            "Promise executor is not callable",
        )));
    }
    let (fulfill, reject) = resolving_functions(&object);
    if let Err(error) =
        interp.call_value(modules, executor, vec![fulfill, reject], Value::undefined())
    {
        match error {
            InterpError::Throw(reason) => reject_promise(interp, object.clone(), reason),
            error => return Err(error),
        }
    }
    Ok(NativeResult::Value(Value::object(object)))
}

fn promise_then(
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
        await_id: None,
        promise_all: None,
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
pub(crate) fn new_promise_capability(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    constructor: &Value,
) -> Result<(Value, Value, Value), InterpError> {
    let capability = js_runtime::object::ObjectData::new_handle();
    capability.borrow_mut().proto = interp.object_prototype();

    let mut executor = JsFunction::new("", 0, 2);
    executor.native = Some(id::PROMISE_CAPABILITY_EXECUTOR);
    executor.bound_object = Some(capability.clone());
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

fn promise_with_resolvers(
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

fn promise_all_resolve_element(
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

fn promise_capability_executor(
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let capability = function.bound_object.clone().ok_or_else(|| {
        InterpError::Internal("Promise capability executor lost its record".into())
    })?;
    let mut capability = capability.borrow_mut();
    if capability.properties.contains_key("resolve") || capability.properties.contains_key("reject")
    {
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

fn promise_finally(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let on_finally = args.into_iter().next().unwrap_or_else(Value::undefined);
    if !on_finally.is_function() {
        return promise_then(interp, this, vec![on_finally.clone(), on_finally]);
    }
    let handler = |rejected: bool| {
        let mut function = JsFunction::new("", 0, 1);
        function.native = Some(id::PROMISE_FINALLY_HANDLER);
        function.bound_args = vec![on_finally.clone(), Value::boolean(rejected)];
        Value::function(function)
    };
    let _ = modules;
    promise_then(interp, this, vec![handler(false), handler(true)])
}

fn promise_finally_handler(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let on_finally =
        function.bound_args.first().cloned().ok_or_else(|| {
            InterpError::Internal("Promise finally handler lost its callback".into())
        })?;
    let rejected = function
        .bound_args
        .get(1)
        .is_some_and(|value| value.to_boolean());
    // Native invocation prepends `bound_args` to the dynamic argument list;
    // the Promise reaction's original value/reason follows that prefix.
    let original = args
        .get(function.bound_args.len())
        .cloned()
        .unwrap_or_else(Value::undefined);
    let callback_result = interp.call_value(modules, on_finally, Vec::new(), Value::undefined())?;
    let callback_promise = promise_resolved(interp, modules, callback_result)?;

    let mut pass = JsFunction::new("", 0, 0);
    pass.native = Some(id::PROMISE_FINALLY_VALUE);
    pass.bound_args = vec![original, Value::boolean(rejected)];
    promise_then(interp, &callback_promise, vec![Value::function(pass)])
}

fn promise_finally_value(function: &JsFunction) -> Result<NativeResult, InterpError> {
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

pub(crate) fn resolving_functions(promise: &JsObject) -> (Value, Value) {
    let resolving = |id: u16| {
        // Promise resolving functions are anonymous built-ins (`name === ""`)
        // with length 1, including those exposed by Promise.withResolvers.
        let mut function = JsFunction::new("", 0, 1);
        function.native = Some(id);
        function.bound_object = Some(promise.clone());
        Value::function(function)
    };
    (
        resolving(id::PROMISE_RESOLVING_FULFILL),
        resolving(id::PROMISE_RESOLVING_REJECT),
    )
}

fn type_error_value(message: &str) -> Value {
    error_ctor(&Value::undefined(), &[Value::string(message)], "TypeError")
}

/// Construct a fresh `RangeError` value (a catchable JS error, used by
/// `toString` radix validation in place of an `Internal` error which cannot be
/// caught by user `try/catch`).
fn range_error_value(message: &str) -> Value {
    error_ctor(&Value::undefined(), &[Value::string(message)], "RangeError")
}

// ---- Date ---------------------------------------------------------------

const MS_PER_SECOND: i64 = 1_000;
const MS_PER_MINUTE: i64 = 60 * MS_PER_SECOND;
const MS_PER_HOUR: i64 = 60 * MS_PER_MINUTE;
const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;
const MAX_DATE_MILLIS: f64 = 8.64e15;

#[derive(Clone, Copy)]
struct DateParts {
    year: i64,
    month: i64,
    date: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millisecond: i64,
}

fn current_time_millis() -> f64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64() * 1_000.0,
        Err(error) => -(error.duration().as_secs_f64() * 1_000.0),
    }
}

fn time_clip(value: f64) -> f64 {
    if value.is_finite() && value.abs() <= MAX_DATE_MILLIS {
        let integer = value.trunc();
        if integer == 0.0 {
            0.0
        } else {
            integer
        }
    } else {
        f64::NAN
    }
}

/// Days since 1970-01-01 for a proleptic-Gregorian civil date. `date` may be
/// outside the month's ordinary range, which is required for Date component
/// overflow normalization.
fn days_from_civil(mut year: i64, month: i64, date: i64) -> i64 {
    year -= i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + date - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, date)
}

fn make_date_value(
    year: f64,
    month: f64,
    date: f64,
    hour: f64,
    minute: f64,
    second: f64,
    millisecond: f64,
) -> f64 {
    if [year, month, date, hour, minute, second, millisecond]
        .iter()
        .any(|value| !value.is_finite())
    {
        return f64::NAN;
    }
    let year = year.trunc() as i64;
    let month = month.trunc() as i64;
    let normalized_year = year + month.div_euclid(12);
    let normalized_month = month.rem_euclid(12) + 1;
    let days = days_from_civil(normalized_year, normalized_month, date.trunc() as i64);
    time_clip(
        days as f64 * MS_PER_DAY as f64
            + hour.trunc() * MS_PER_HOUR as f64
            + minute.trunc() * MS_PER_MINUTE as f64
            + second.trunc() * MS_PER_SECOND as f64
            + millisecond.trunc(),
    )
}

fn date_parts(value: f64) -> Option<DateParts> {
    if !value.is_finite() {
        return None;
    }
    let millis = value.trunc() as i64;
    let days = millis.div_euclid(MS_PER_DAY);
    let within_day = millis.rem_euclid(MS_PER_DAY);
    let (year, month, date) = civil_from_days(days);
    Some(DateParts {
        year,
        month: month - 1,
        date,
        day: (days + 4).rem_euclid(7),
        hour: within_day / MS_PER_HOUR,
        minute: (within_day % MS_PER_HOUR) / MS_PER_MINUTE,
        second: (within_day % MS_PER_MINUTE) / MS_PER_SECOND,
        millisecond: within_day % MS_PER_SECOND,
    })
}

fn date_to_number(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    Ok(match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    })
}

fn date_argument_numbers(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Vec<f64>, InterpError> {
    args.iter()
        .cloned()
        .map(|value| date_to_number(interp, module, value))
        .collect()
}

fn date_value_from_args(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<f64, InterpError> {
    if args.is_empty() {
        return Ok(time_clip(current_time_millis()));
    }
    if args.len() == 1 {
        if let Some(value) = obj_as_object(&args[0]).and_then(|object| object.borrow().date_value) {
            return Ok(value);
        }
        let primitive = interp.to_primitive(
            module,
            args[0].clone(),
            crate::interp::ToPrimitiveHint::Default,
        )?;
        return match primitive.data() {
            ValueData::String(source) => Ok(time_clip(
                parse_date_string(source.as_str()).unwrap_or(f64::NAN),
            )),
            _ => {
                let number = crate::interp::to_number_of_primitive(&primitive)?;
                Ok(time_clip(match number.data() {
                    ValueData::Integer(value) => *value as f64,
                    ValueData::Number(value) => *value,
                    _ => unreachable!("ToNumber returned a non-number"),
                }))
            }
        };
    }
    let values = date_argument_numbers(interp, module, args)?;
    let mut year = values[0].trunc();
    if (0.0..=99.0).contains(&year) {
        year += 1900.0;
    }
    Ok(make_date_value(
        year,
        values[1],
        values.get(2).copied().unwrap_or(1.0),
        values.get(3).copied().unwrap_or(0.0),
        values.get(4).copied().unwrap_or(0.0),
        values.get(5).copied().unwrap_or(0.0),
        values.get(6).copied().unwrap_or(0.0),
    ))
}

fn date_utc(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<f64, InterpError> {
    if args.is_empty() {
        return Ok(f64::NAN);
    }
    let values = date_argument_numbers(interp, module, args)?;
    let mut year = values[0].trunc();
    if (0.0..=99.0).contains(&year) {
        year += 1900.0;
    }
    Ok(make_date_value(
        year,
        values.get(1).copied().unwrap_or(0.0),
        values.get(2).copied().unwrap_or(1.0),
        values.get(3).copied().unwrap_or(0.0),
        values.get(4).copied().unwrap_or(0.0),
        values.get(5).copied().unwrap_or(0.0),
        values.get(6).copied().unwrap_or(0.0),
    ))
}

fn date_this_value(this: &Value) -> Result<(JsObject, f64), InterpError> {
    let object = obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value("Date method receiver is not a Date"))
    })?;
    let value = object.borrow().date_value.ok_or_else(|| {
        InterpError::Throw(type_error_value("Date method receiver is not a Date"))
    })?;
    Ok((object, value))
}

fn format_year(year: i64) -> String {
    if (0..=9_999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{year_abs:06}", year_abs = year.unsigned_abs())
    } else {
        format!("+{year:06}")
    }
}

fn format_display_year(year: i64) -> String {
    if year < 0 {
        format!("-{year_abs:04}", year_abs = year.unsigned_abs())
    } else {
        format!("{year:04}")
    }
}

fn format_iso_date(value: f64) -> Option<String> {
    let parts = date_parts(value)?;
    Some(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        format_year(parts.year),
        parts.month + 1,
        parts.date,
        parts.hour,
        parts.minute,
        parts.second,
        parts.millisecond
    ))
}

fn format_date_string(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (UTC)",
        DAYS[parts.day as usize],
        MONTHS[parts.month as usize],
        parts.date,
        format_display_year(parts.year),
        parts.hour,
        parts.minute,
        parts.second
    )
}

fn format_utc_string(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[parts.day as usize],
        parts.date,
        MONTHS[parts.month as usize],
        format_display_year(parts.year),
        parts.hour,
        parts.minute,
        parts.second
    )
}

fn parse_date_string(source: &str) -> Option<f64> {
    let source = source.trim();
    if source.starts_with("-000000-") {
        return None;
    }
    if let Some(value) = parse_implementation_date_string(source) {
        return Some(value);
    }
    let source = source.strip_suffix('Z').unwrap_or(source);
    let (date, time) = source
        .split_once('T')
        .map_or((source, None), |(date, time)| (date, Some(time)));
    let (year, rest) = if date.starts_with(['+', '-']) {
        if date.len() < 7 {
            return None;
        }
        (date[..7].parse::<f64>().ok()?, date.get(7..).unwrap_or(""))
    } else {
        let split = date.find('-').unwrap_or(date.len());
        (date[..split].parse::<f64>().ok()?, &date[split..])
    };
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    let mut date_fields = rest.split('-').filter(|field| !field.is_empty());
    let month = date_fields.next().unwrap_or("1").parse::<f64>().ok()? - 1.0;
    let day = date_fields.next().unwrap_or("1").parse::<f64>().ok()?;
    if date_fields.next().is_some() {
        return None;
    }
    let (hour, minute, second, millisecond) = if let Some(time) = time {
        let mut fields = time.split(':');
        let hour = fields.next()?.parse::<f64>().ok()?;
        let minute = fields.next().unwrap_or("0").parse::<f64>().ok()?;
        let seconds = fields.next().unwrap_or("0");
        if fields.next().is_some() {
            return None;
        }
        let (second, millisecond) = if let Some((second, fraction)) = seconds.split_once('.') {
            let digits = fraction.chars().take(3).collect::<String>();
            (
                second.parse::<f64>().ok()?,
                format!("{digits:0<3}").parse::<f64>().ok()?,
            )
        } else {
            (seconds.parse::<f64>().ok()?, 0.0)
        };
        (hour, minute, second, millisecond)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    Some(make_date_value(
        year,
        month,
        day,
        hour,
        minute,
        second,
        millisecond,
    ))
}

fn parse_implementation_date_string(source: &str) -> Option<f64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let fields: Vec<&str> = source.split_whitespace().collect();
    let (date, month, year, time) = if fields.first().is_some_and(|field| field.ends_with(',')) {
        // `toUTCString`: Thu, 01 Jan 1970 00:00:00 GMT
        (
            fields.get(1)?,
            fields.get(2)?,
            fields.get(3)?,
            fields.get(4)?,
        )
    } else if fields.len() >= 5 {
        // `toString`: Thu Jan 01 1970 00:00:00 GMT+0000 (UTC)
        (
            fields.get(2)?,
            fields.get(1)?,
            fields.get(3)?,
            fields.get(4)?,
        )
    } else {
        return None;
    };
    let month = MONTHS.iter().position(|candidate| candidate == month)? as f64;
    let mut time_fields = time.split(':');
    let hour = time_fields.next()?.parse::<f64>().ok()?;
    let minute = time_fields.next()?.parse::<f64>().ok()?;
    let second = time_fields.next()?.parse::<f64>().ok()?;
    Some(make_date_value(
        year.parse::<f64>().ok()?,
        month,
        date.parse::<f64>().ok()?,
        hour,
        minute,
        second,
        0.0,
    ))
}

fn format_date_only(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {} {:02} {}",
        DAYS[parts.day as usize],
        MONTHS[parts.month as usize],
        parts.date,
        format_display_year(parts.year)
    )
}

fn format_time_only(value: f64) -> String {
    let Some(parts) = date_parts(value) else {
        return "Invalid Date".to_string();
    };
    format!(
        "{:02}:{:02}:{:02} GMT+0000 (UTC)",
        parts.hour, parts.minute, parts.second
    )
}

fn date_component(value: f64, name: &str) -> Value {
    let Some(parts) = date_parts(value) else {
        return Value::number(f64::NAN);
    };
    let value = match name {
        "getFullYear" | "getUTCFullYear" => parts.year,
        "getMonth" | "getUTCMonth" => parts.month,
        "getDate" | "getUTCDate" => parts.date,
        "getDay" | "getUTCDay" => parts.day,
        "getHours" | "getUTCHours" => parts.hour,
        "getMinutes" | "getUTCMinutes" => parts.minute,
        "getSeconds" | "getUTCSeconds" => parts.second,
        "getMilliseconds" | "getUTCMilliseconds" => parts.millisecond,
        "getYear" => parts.year - 1900,
        "getTimezoneOffset" => 0,
        _ => unreachable!("unknown Date getter"),
    };
    i32::try_from(value)
        .map(Value::integer)
        .unwrap_or_else(|_| Value::number(value as f64))
}

fn date_setter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &JsObject,
    current: f64,
    name: &str,
    args: &[Value],
) -> Result<Value, InterpError> {
    let first = date_to_number(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if name == "setTime" {
        let value = time_clip(first);
        object.borrow_mut().date_value = Some(value);
        return Ok(Value::number(value));
    }
    let mut optional = Vec::with_capacity(args.len().saturating_sub(1));
    for value in args.iter().skip(1).cloned() {
        optional.push(date_to_number(interp, module, value)?);
    }
    let full_year_setter = matches!(name, "setFullYear" | "setUTCFullYear" | "setYear");
    let Some(parts) = date_parts(if current.is_finite() {
        current
    } else if full_year_setter {
        0.0
    } else {
        f64::NAN
    }) else {
        // The receiver's time value is captured before argument coercion.
        // Coercion may mutate the same Date (for example valueOf calls
        // setTime); an invalid captured value returns NaN without overwriting
        // that side effect.
        return Ok(Value::number(f64::NAN));
    };
    let optional =
        |index: usize, fallback: i64| optional.get(index).copied().unwrap_or(fallback as f64);
    let (mut year, mut month, mut date) =
        (parts.year as f64, parts.month as f64, parts.date as f64);
    let (mut hour, mut minute, mut second, mut millisecond) = (
        parts.hour as f64,
        parts.minute as f64,
        parts.second as f64,
        parts.millisecond as f64,
    );
    match name {
        "setMilliseconds" | "setUTCMilliseconds" => millisecond = first,
        "setSeconds" | "setUTCSeconds" => {
            second = first;
            millisecond = optional(0, parts.millisecond);
        }
        "setMinutes" | "setUTCMinutes" => {
            minute = first;
            second = optional(0, parts.second);
            millisecond = optional(1, parts.millisecond);
        }
        "setHours" | "setUTCHours" => {
            hour = first;
            minute = optional(0, parts.minute);
            second = optional(1, parts.second);
            millisecond = optional(2, parts.millisecond);
        }
        "setDate" | "setUTCDate" => date = first,
        "setMonth" | "setUTCMonth" => {
            month = first;
            date = optional(0, parts.date);
        }
        "setFullYear" | "setUTCFullYear" => {
            year = first;
            month = optional(0, parts.month);
            date = optional(1, parts.date);
        }
        "setYear" => {
            year = first;
            if (0.0..=99.0).contains(&year) {
                year += 1900.0;
            }
        }
        _ => unreachable!("unknown Date setter"),
    }
    let value = make_date_value(year, month, date, hour, minute, second, millisecond);
    object.borrow_mut().date_value = Some(value);
    Ok(Value::number(value))
}

fn date_prototype_method(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    name: &str,
) -> Result<NativeResult, InterpError> {
    if name == "[Symbol.toPrimitive]" {
        if !this.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Date @@toPrimitive receiver is not an object",
            )));
        }
        let hint = args.first().and_then(|value| match value.data() {
            ValueData::String(value) => Some(value.as_str()),
            _ => None,
        });
        let hint = match hint {
            Some("number") => crate::interp::ToPrimitiveHint::Number,
            Some("default" | "string") => crate::interp::ToPrimitiveHint::String,
            _ => {
                return Err(InterpError::Throw(type_error_value(
                    "invalid Date @@toPrimitive hint",
                )))
            }
        };
        return interp
            .ordinary_to_primitive(module, this.clone(), hint)
            .map(NativeResult::Value);
    }
    if name == "toJSON" {
        let object = interp.to_object_value(this)?;
        let primitive = interp.to_primitive(
            module,
            object.clone(),
            crate::interp::ToPrimitiveHint::Number,
        )?;
        if matches!(primitive.data(), ValueData::Number(value) if !value.is_finite()) {
            return Ok(NativeResult::Value(Value::null()));
        }
        let method =
            interp.get_property_value(module, &object, &Value::string("toISOString"), &object)?;
        if !method.is_function() {
            return Err(InterpError::Throw(type_error_value(
                "toISOString is not callable",
            )));
        }
        return interp
            .call_value(module, method, Vec::new(), object)
            .map(NativeResult::Value);
    }
    let (object, value) = date_this_value(this)?;
    let result = match name {
        "valueOf" | "getTime" => Value::number(value),
        "getFullYear" | "getUTCFullYear" | "getMonth" | "getUTCMonth" | "getDate"
        | "getUTCDate" | "getDay" | "getUTCDay" | "getHours" | "getUTCHours" | "getMinutes"
        | "getUTCMinutes" | "getSeconds" | "getUTCSeconds" | "getMilliseconds"
        | "getUTCMilliseconds" | "getTimezoneOffset" | "getYear" => date_component(value, name),
        "toISOString" => Value::string(
            format_iso_date(value)
                .ok_or_else(|| InterpError::Throw(range_error_value("invalid time value")))?,
        ),
        "toUTCString" | "toGMTString" => Value::string(format_utc_string(value)),
        "toString" | "toLocaleString" => Value::string(format_date_string(value)),
        "toDateString" | "toLocaleDateString" => Value::string(format_date_only(value)),
        "toTimeString" | "toLocaleTimeString" => Value::string(format_time_only(value)),
        "toTemporalInstant" => {
            if !value.is_finite() {
                return Err(InterpError::Throw(range_error_value("invalid time value")));
            }
            let milliseconds = js_runtime::value::JsBigInt::parse(&format!("{value:.0}"))
                .ok_or_else(|| InterpError::Internal("valid Date value was not integral".into()))?;
            let nanoseconds = milliseconds.mul(&js_runtime::value::JsBigInt::from_i64(1_000_000));
            let instant = js_runtime::object::ObjectData::new_handle();
            {
                let mut data = instant.borrow_mut();
                data.class = "Temporal.Instant";
                data.insert_string_property(
                    "epochNanoseconds".into(),
                    PropertyDescriptor::Data {
                        value: Value::bigint(nanoseconds),
                        attr: Attribute::read_only(),
                    },
                );
            }
            Value::object(instant)
        }
        name if name.starts_with("set") => {
            return date_setter(interp, module, &object, value, name, args).map(NativeResult::Value)
        }
        _ => {
            return Err(InterpError::Internal(format!(
                "unknown Date prototype method {name}"
            )))
        }
    };
    Ok(NativeResult::Value(result))
}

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
fn resolve_radix(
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

fn collection_object(class: &'static str) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = class;
        data.collection = Some(match class {
            "Map" => CollectionData::Map(Vec::new()),
            "Set" => CollectionData::Set(Vec::new()),
            "WeakMap" => CollectionData::WeakMap(Vec::new()),
            "WeakSet" => CollectionData::WeakSet(Vec::new()),
            _ => unreachable!("unknown collection class"),
        });
    }
    Value::object(object)
}

fn typed_array_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray accessor receiver has no TypedArray internal slots",
            ))
        })?;
    let length = view.current_length();
    let value = match slot {
        "buffer" => Value::object(view.viewed_buffer),
        "length" => Value::number(length.unwrap_or(0) as f64),
        "byteLength" => Value::number(view.current_byte_length().unwrap_or(0) as f64),
        "byteOffset" => Value::number(if length.is_some() {
            view.byte_offset as f64
        } else {
            0.0
        }),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

fn validate_typed_array(this: &Value) -> Result<(TypedArrayData, usize), InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray method called on incompatible receiver",
            ))
        })?;
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    Ok((view, length))
}

fn typed_array_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let relative = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let index = if relative >= 0.0 {
        relative
    } else {
        length as f64 + relative
    };
    let value = if index < 0.0 || index >= length as f64 {
        Value::undefined()
    } else {
        view.get(index as usize).unwrap_or_else(Value::undefined)
    };
    Ok(NativeResult::Value(value))
}

#[derive(Clone, Copy)]
enum TypedArraySearch {
    Includes,
    IndexOf,
    LastIndexOf,
}

fn typed_array_search(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: TypedArraySearch,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if length == 0 {
        return Ok(NativeResult::Value(match kind {
            TypedArraySearch::Includes => Value::boolean(false),
            TypedArraySearch::IndexOf | TypedArraySearch::LastIndexOf => Value::integer(-1),
        }));
    }
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    let from = match (kind, args.get(1)) {
        (TypedArraySearch::LastIndexOf, None) => length as f64 - 1.0,
        (_, None) => 0.0,
        (_, Some(value)) => to_integer_or_infinity(interp, module, value.clone())?,
    };
    let matches = |value: &Value| match kind {
        TypedArraySearch::Includes => same_value_zero(value, &search),
        TypedArraySearch::IndexOf | TypedArraySearch::LastIndexOf => {
            value_eq_strict(value, &search)
        }
    };
    let found = match kind {
        TypedArraySearch::Includes | TypedArraySearch::IndexOf => {
            if from == f64::INFINITY || from >= length as f64 {
                None
            } else {
                let start = if from == f64::NEG_INFINITY {
                    0
                } else if from < 0.0 {
                    (length as f64 + from).max(0.0) as usize
                } else {
                    from as usize
                };
                (start..length).find(|&index| {
                    let value = view.get(index);
                    match kind {
                        TypedArraySearch::Includes => {
                            matches(&value.unwrap_or_else(Value::undefined))
                        }
                        TypedArraySearch::IndexOf => value.is_some_and(|value| matches(&value)),
                        TypedArraySearch::LastIndexOf => unreachable!(),
                    }
                })
            }
        }
        TypedArraySearch::LastIndexOf => {
            if from == f64::NEG_INFINITY {
                None
            } else {
                let start = if from == f64::INFINITY {
                    length - 1
                } else if from >= 0.0 {
                    (from as usize).min(length - 1)
                } else {
                    let index = length as f64 + from;
                    if index < 0.0 {
                        return Ok(NativeResult::Value(Value::integer(-1)));
                    }
                    index as usize
                };
                (0..=start)
                    .rev()
                    .find(|&index| view.get(index).is_some_and(|value| matches(&value)))
            }
        }
    };
    Ok(NativeResult::Value(match kind {
        TypedArraySearch::Includes => Value::boolean(found.is_some()),
        TypedArraySearch::IndexOf | TypedArraySearch::LastIndexOf => {
            Value::number(found.map_or(-1.0, |index| index as f64))
        }
    }))
}

#[derive(Clone, Copy)]
enum TypedArrayCallback {
    Every,
    Some,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
    ForEach,
}

fn typed_array_callback(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: TypedArrayCallback,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let reverse = matches!(
        kind,
        TypedArrayCallback::FindLast | TypedArrayCallback::FindLastIndex
    );
    for offset in 0..length {
        let index = if reverse { length - 1 - offset } else { offset };
        let value = view.get(index).unwrap_or_else(Value::undefined);
        let selected = interp.call_value(
            module,
            callback.clone(),
            vec![value.clone(), Value::number(index as f64), this.clone()],
            this_arg.clone(),
        )?;
        let truthy = is_truthy(&selected);
        match kind {
            TypedArrayCallback::Every if !truthy => {
                return Ok(NativeResult::Value(Value::boolean(false)))
            }
            TypedArrayCallback::Some if truthy => {
                return Ok(NativeResult::Value(Value::boolean(true)))
            }
            TypedArrayCallback::Find | TypedArrayCallback::FindLast if truthy => {
                return Ok(NativeResult::Value(value))
            }
            TypedArrayCallback::FindIndex | TypedArrayCallback::FindLastIndex if truthy => {
                return Ok(NativeResult::Value(Value::number(index as f64)))
            }
            _ => {}
        }
    }
    Ok(NativeResult::Value(match kind {
        TypedArrayCallback::Every => Value::boolean(true),
        TypedArrayCallback::Some => Value::boolean(false),
        TypedArrayCallback::Find | TypedArrayCallback::FindLast | TypedArrayCallback::ForEach => {
            Value::undefined()
        }
        TypedArrayCallback::FindIndex | TypedArrayCallback::FindLastIndex => Value::integer(-1),
    }))
}

fn typed_array_reduce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    reverse: bool,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray reduce callback is not callable",
        )));
    }
    if length == 0 && args.len() < 2 {
        return Err(InterpError::Throw(type_error_value(
            "reduce of empty TypedArray with no initial value",
        )));
    }
    let mut offset = 0;
    let mut accumulator = if let Some(initial) = args.get(1) {
        initial.clone()
    } else {
        offset = 1;
        let index = if reverse { length - 1 } else { 0 };
        view.get(index).unwrap_or_else(Value::undefined)
    };
    while offset < length {
        let index = if reverse { length - 1 - offset } else { offset };
        let value = view.get(index).unwrap_or_else(Value::undefined);
        accumulator = interp.call_value(
            module,
            callback.clone(),
            vec![
                accumulator,
                value,
                Value::number(index as f64),
                this.clone(),
            ],
            Value::undefined(),
        )?;
        offset += 1;
    }
    Ok(NativeResult::Value(accumulator))
}

fn typed_array_fill(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot fill a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    // TypedArray fill coerces the value before start/end. The converted
    // numeric value is reused for every element.
    let value = coerce_typed_array_element(
        interp,
        module,
        view.kind,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let start = match args.get(1) {
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        None => 0,
    };
    let end = match args.get(2) {
        Some(value) if !value.is_undefined() => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        _ => length,
    };
    if view.current_length().is_none() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray became detached or out of bounds",
        )));
    }
    for index in start..end {
        // Integer-indexed [[Set]] silently ignores indices that became invalid
        // after argument coercion for a still-valid length-tracking view.
        let _ = write_typed_array_element(&view, index, &value);
    }
    Ok(NativeResult::Value(this.clone()))
}

fn typed_array_map(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray map callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let (target, target_view) =
        typed_array_species_create(interp, module, this, view.kind, length)?;
    for index in 0..length {
        let value = view.get(index).unwrap_or_else(Value::undefined);
        let mapped = interp.call_value(
            module,
            callback.clone(),
            vec![value, Value::number(index as f64), this.clone()],
            this_arg.clone(),
        )?;
        store_typed_array_element(interp, module, &target_view, index, mapped)?;
    }
    Ok(NativeResult::Value(target))
}

fn typed_array_filter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray filter callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut kept = Vec::new();
    for index in 0..length {
        let value = view.get(index).unwrap_or_else(Value::undefined);
        let selected = interp.call_value(
            module,
            callback.clone(),
            vec![value.clone(), Value::number(index as f64), this.clone()],
            this_arg.clone(),
        )?;
        if is_truthy(&selected) {
            kept.push(value);
        }
    }
    let (target, target_view) =
        typed_array_species_create(interp, module, this, view.kind, kept.len())?;
    for (index, value) in kept.into_iter().enumerate() {
        store_typed_array_element(interp, module, &target_view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

fn typed_array_copy_within(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot modify a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    let target = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?,
        length,
    );
    let start = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?,
        length,
    );
    let end = match args.get(2) {
        Some(value) if !value.is_undefined() => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        _ => length,
    };
    let mut count = end.saturating_sub(start).min(length.saturating_sub(target));
    if count == 0 {
        return Ok(NativeResult::Value(this.clone()));
    }

    let current_length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "TypedArray became detached or out of bounds during argument conversion",
        ))
    })?;
    count = count
        .min(current_length.saturating_sub(start))
        .min(current_length.saturating_sub(target));
    if count == 0 {
        return Ok(NativeResult::Value(this.clone()));
    }

    let element_size = view.kind.bytes_per_element();
    let source = view
        .byte_offset
        .checked_add(start.checked_mul(element_size).ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin source offset overflowed".into())
        })?)
        .ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin source offset overflowed".into())
        })?;
    let target = view
        .byte_offset
        .checked_add(target.checked_mul(element_size).ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin target offset overflowed".into())
        })?)
        .ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin target offset overflowed".into())
        })?;
    let byte_count = count.checked_mul(element_size).ok_or_else(|| {
        InterpError::Internal("TypedArray copyWithin byte count overflowed".into())
    })?;
    let source_end = source.checked_add(byte_count).ok_or_else(|| {
        InterpError::Internal("TypedArray copyWithin source range overflowed".into())
    })?;
    view.storage
        .borrow_mut()
        .bytes
        .copy_within(source..source_end, target);
    Ok(NativeResult::Value(this.clone()))
}

fn typed_array_reverse(this: &Value) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot reverse a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    let element_size = view.kind.bytes_per_element();
    let mut storage = view.storage.borrow_mut();
    for lower in 0..length / 2 {
        let upper = length - lower - 1;
        let lower = view.byte_offset + lower * element_size;
        let upper = view.byte_offset + upper * element_size;
        for offset in 0..element_size {
            storage.bytes.swap(lower + offset, upper + offset);
        }
    }
    Ok(NativeResult::Value(this.clone()))
}

fn typed_array_to_reversed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let target = typed_array_from_values(interp, module, view.kind, length, Vec::new())?;
    let (_, target_view) = validate_typed_array_create(target.clone(), length, true)?;
    for index in 0..length {
        let value = view
            .get(length - index - 1)
            .unwrap_or_else(Value::undefined);
        store_typed_array_element(interp, module, &target_view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

fn typed_array_sort(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    copying: bool,
) -> Result<NativeResult, InterpError> {
    let compare = args.first().filter(|value| !value.is_undefined()).cloned();
    if let Some(compare) = &compare {
        if !interp.is_callable_value(compare)? {
            return Err(InterpError::Throw(type_error_value(
                "TypedArray sort comparator is not callable",
            )));
        }
    }
    let (view, length) = validate_typed_array(this)?;
    if !copying && view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot sort a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    let mut values = (0..length)
        .map(|index| view.get(index).unwrap_or_else(Value::undefined))
        .collect::<Vec<_>>();
    values = if let Some(compare) = compare {
        stable_sort_with_compare(interp, module, values, &compare)?
    } else {
        stable_sort_typed_array_default(values)
    };

    if copying {
        let target = typed_array_from_values(interp, module, view.kind, length, Vec::new())?;
        let (_, target_view) = validate_typed_array_create(target.clone(), length, true)?;
        for (index, value) in values.into_iter().enumerate() {
            store_typed_array_element(interp, module, &target_view, index, value)?;
        }
        return Ok(NativeResult::Value(target));
    }
    // SortIndexedProperties snapshots values before invoking the comparator.
    // Writes that no longer denote a valid integer index after a resize are
    // ignored, matching integer-indexed [[Set]] semantics.
    for (index, value) in values.into_iter().enumerate() {
        let _ = write_typed_array_element(&view, index, &value);
    }
    Ok(NativeResult::Value(this.clone()))
}

fn stable_sort_typed_array_default(mut values: Vec<Value>) -> Vec<Value> {
    values.sort_by(typed_array_default_order);
    values
}

fn typed_array_default_order(left: &Value, right: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left.data(), right.data()) {
        (ValueData::BigInt(left), ValueData::BigInt(right)) => left.cmp_signed(right),
        _ => {
            let number = |value: &Value| match value.data() {
                ValueData::Integer(value) => *value as f64,
                ValueData::Number(value) => *value,
                _ => f64::NAN,
            };
            let (left, right) = (number(left), number(right));
            match (left.is_nan(), right.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) if left == 0.0 && right == 0.0 => {
                    right.is_sign_negative().cmp(&left.is_sign_negative())
                }
                _ => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
            }
        }
    }
}

fn typed_array_with(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let relative = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let actual = if relative >= 0.0 {
        relative
    } else {
        length as f64 + relative
    };
    // Value coercion precedes IsValidIntegerIndex and allocation.
    let replacement = coerce_typed_array_element(
        interp,
        module,
        view.kind,
        args.get(1).cloned().unwrap_or_else(Value::undefined),
    )?;
    if actual < 0.0
        || view
            .current_length()
            .is_none_or(|current| actual as usize >= current)
    {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray index is outside the valid range",
        )));
    }
    let target = typed_array_from_values(interp, module, view.kind, length, Vec::new())?;
    let (_, target_view) = validate_typed_array_create(target.clone(), length, true)?;
    for index in 0..length {
        let value = if index == actual as usize {
            replacement.clone()
        } else {
            view.get(index).unwrap_or_else(Value::undefined)
        };
        store_typed_array_element(interp, module, &target_view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

fn typed_array_to_locale_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    locale_string_from_values(
        interp,
        module,
        (0..length).map(|index| view.get(index).unwrap_or_else(Value::undefined)),
    )
}

fn array_to_locale_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.toLocaleString receiver is null or undefined",
        )));
    }
    let length = array_len(this);
    locale_string_from_values(
        interp,
        module,
        (0..length).map(|index| array_get(this, index)),
    )
}

fn locale_string_from_values(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    values: impl Iterator<Item = Value>,
) -> Result<NativeResult, InterpError> {
    let mut parts = Vec::new();
    for value in values {
        if value.is_nullish() {
            parts.push(String::new());
            continue;
        }
        let method =
            interp.get_property_value(module, &value, &Value::string("toLocaleString"), &value)?;
        if !interp.is_callable_value(&method)? {
            return Err(InterpError::Throw(type_error_value(
                "element toLocaleString is not callable",
            )));
        }
        let result = interp.call_value(module, method, Vec::new(), value)?;
        let primitive =
            interp.to_primitive(module, result, crate::interp::ToPrimitiveHint::String)?;
        parts.push(crate::interp::to_string_of_primitive(&primitive)?);
    }
    Ok(NativeResult::Value(Value::string(parts.join(","))))
}

fn typed_array_iterator(
    interp: &Interpreter,
    this: &Value,
    kind: CollectionIteratorKind,
) -> Result<NativeResult, InterpError> {
    validate_typed_array(this)?;
    Ok(NativeResult::Value(make_collection_iterator(
        IteratorSource::Indexed(this.clone()),
        kind,
        interp.array_iterator_prototype(),
        "Array Iterator",
    )))
}

fn typed_array_join(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let separator = match args.first() {
        None => ",".to_owned(),
        Some(value) if value.is_undefined() => ",".to_owned(),
        Some(value) => crate::interp::to_string_of_primitive(&interp.to_primitive(
            module,
            value.clone(),
            crate::interp::ToPrimitiveHint::String,
        )?)?,
    };
    let mut parts = Vec::with_capacity(length);
    for index in 0..length {
        let value = view.get(index).unwrap_or_else(Value::undefined);
        parts.push(if value.is_nullish() {
            String::new()
        } else {
            crate::interp::to_string_of_primitive(&value)?
        });
    }
    Ok(NativeResult::Value(Value::string(parts.join(&separator))))
}

fn typed_array_to_string_tag(this: &Value) -> Result<NativeResult, InterpError> {
    let Some(view) =
        crate::interp::obj_as_object(this).and_then(|object| object.borrow().typed_array.clone())
    else {
        return Ok(NativeResult::Value(Value::undefined()));
    };
    Ok(NativeResult::Value(Value::string(view.kind.class_name())))
}

fn temporal_error_value(error: temporal_rs::TemporalError) -> Value {
    use temporal_rs::error::ErrorKind;
    let message = error.to_string();
    match error.kind() {
        ErrorKind::Type => type_error_value(&message),
        ErrorKind::Syntax | ErrorKind::Range => range_error_value(&message),
        ErrorKind::Generic | ErrorKind::Assert => {
            error_ctor(&Value::undefined(), &[Value::string(message)], "Error")
        }
    }
}

fn temporal_plain_date_value(this: &Value) -> Result<temporal_rs::PlainDate, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::PlainDate(date)) => Some(date.clone()),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainDate method called on incompatible receiver",
            ))
        })
}

fn temporal_plain_date_object(
    interp: &Interpreter,
    date: temporal_rs::PlainDate,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_plain_date_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.PlainDate prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainDate";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::PlainDate(date));
    }
    Ok(Value::object(object))
}

fn temporal_plain_month_day_value(this: &Value) -> Result<temporal_rs::PlainMonthDay, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::PlainMonthDay(month_day)) => {
                Some(month_day.clone())
            }
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainMonthDay method called on incompatible receiver",
            ))
        })
}

fn temporal_plain_month_day_object(
    interp: &Interpreter,
    month_day: temporal_rs::PlainMonthDay,
) -> Result<Value, InterpError> {
    let prototype = interp.temporal_plain_month_day_prototype().ok_or_else(|| {
        InterpError::Internal("Temporal.PlainMonthDay prototype is missing".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainMonthDay";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::PlainMonthDay(month_day));
    }
    Ok(Value::object(object))
}

fn temporal_plain_year_month_value(
    this: &Value,
) -> Result<temporal_rs::PlainYearMonth, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::PlainYearMonth(year_month)) => {
                Some(year_month.clone())
            }
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainYearMonth method called on incompatible receiver",
            ))
        })
}

fn temporal_plain_year_month_object(
    interp: &Interpreter,
    year_month: temporal_rs::PlainYearMonth,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_plain_year_month_prototype()
        .ok_or_else(|| {
            InterpError::Internal("Temporal.PlainYearMonth prototype is missing".into())
        })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainYearMonth";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::PlainYearMonth(
            year_month,
        ));
    }
    Ok(Value::object(object))
}

fn temporal_plain_year_month_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let year_month = temporal_plain_year_month_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_YEAR_MONTH_YEAR => Value::integer(year_month.year()),
        TEMPORAL_PLAIN_YEAR_MONTH_MONTH => Value::integer(i32::from(year_month.month())),
        TEMPORAL_PLAIN_YEAR_MONTH_MONTH_CODE => Value::string(year_month.month_code().as_str()),
        TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_MONTH => {
            Value::integer(i32::from(year_month.days_in_month()))
        }
        TEMPORAL_PLAIN_YEAR_MONTH_DAYS_IN_YEAR => {
            Value::integer(i32::from(year_month.days_in_year()))
        }
        TEMPORAL_PLAIN_YEAR_MONTH_MONTHS_IN_YEAR => {
            Value::integer(i32::from(year_month.months_in_year()))
        }
        TEMPORAL_PLAIN_YEAR_MONTH_IN_LEAP_YEAR => Value::boolean(year_month.in_leap_year()),
        TEMPORAL_PLAIN_YEAR_MONTH_CALENDAR_ID => Value::string(year_month.calendar_id()),
        TEMPORAL_PLAIN_YEAR_MONTH_ERA => year_month
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_PLAIN_YEAR_MONTH_ERA_YEAR => year_month
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.PlainYearMonth getter"),
    })
}

fn temporal_plain_date_time_value(this: &Value) -> Result<temporal_rs::PlainDateTime, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::PlainDateTime(date_time)) => {
                Some(date_time.clone())
            }
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainDateTime method called on incompatible receiver",
            ))
        })
}

fn temporal_plain_date_time_object(
    interp: &Interpreter,
    date_time: temporal_rs::PlainDateTime,
) -> Result<Value, InterpError> {
    let prototype = interp.temporal_plain_date_time_prototype().ok_or_else(|| {
        InterpError::Internal("Temporal.PlainDateTime prototype is missing".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainDateTime";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::PlainDateTime(date_time));
    }
    Ok(Value::object(object))
}

fn temporal_plain_time_value(this: &Value) -> Result<temporal_rs::PlainTime, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::PlainTime(time)) => Some(*time),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.PlainTime method called on incompatible receiver",
            ))
        })
}

fn temporal_plain_time_object(
    interp: &Interpreter,
    time: temporal_rs::PlainTime,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_plain_time_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.PlainTime prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.PlainTime";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::PlainTime(time));
    }
    Ok(Value::object(object))
}

fn temporal_instant_value(this: &Value) -> Result<temporal_rs::Instant, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::Instant(instant)) => Some(*instant),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.Instant method called on incompatible receiver",
            ))
        })
}

fn to_temporal_instant(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::Instant, InterpError> {
    if let Ok(instant) = temporal_instant_value(&value) {
        return Ok(instant);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let ValueData::String(source) = primitive.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Instant input must be a string or Instant",
        )));
    };
    temporal_rs::Instant::from_utf8(source.as_bytes())
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_instant_object(
    interp: &Interpreter,
    instant: temporal_rs::Instant,
) -> Result<Value, InterpError> {
    let prototype = interp
        .temporal_instant_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.Instant prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.Instant";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::Instant(instant));
    }
    Ok(Value::object(object))
}

fn temporal_instant_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let instant = temporal_instant_value(this)?;
    Ok(match native {
        TEMPORAL_INSTANT_EPOCH_MILLISECONDS => {
            let milliseconds = instant.epoch_milliseconds();
            i32::try_from(milliseconds)
                .map(Value::integer)
                .unwrap_or_else(|_| Value::number(milliseconds as f64))
        }
        TEMPORAL_INSTANT_EPOCH_NANOSECONDS => {
            Value::bigint(js_runtime::value::JsBigInt(instant.as_i128().to_string()))
        }
        _ => unreachable!("unknown Temporal.Instant getter"),
    })
}

fn temporal_integer_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    name: &str,
) -> Result<Option<i32>, InterpError> {
    let value = interp.get_property_value(module, object, &Value::string(name), object)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let integer = to_integer_or_infinity(interp, module, value)?;
    if !integer.is_finite() || integer < i32::MIN as f64 || integer > i32::MAX as f64 {
        return Err(InterpError::Throw(range_error_value(
            "Temporal.PlainDate field is outside the supported range",
        )));
    }
    Ok(Some(integer as i32))
}

fn temporal_overflow_option(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: Value,
) -> Result<temporal_rs::options::Overflow, InterpError> {
    if options.is_undefined() {
        return Ok(temporal_rs::options::Overflow::Constrain);
    }
    if !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal options must be an object",
        )));
    }
    let value =
        interp.get_property_value(module, &options, &Value::string("overflow"), &options)?;
    if value.is_undefined() {
        return Ok(temporal_rs::options::Overflow::Constrain);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let value = crate::interp::to_string_of_primitive(&primitive)?;
    value.parse().map_err(|_| {
        InterpError::Throw(range_error_value(
            "Temporal overflow must be either 'constrain' or 'reject'",
        ))
    })
}

fn temporal_display_calendar_option(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::options::DisplayCalendar, InterpError> {
    let options = temporal_options_object(value, "toString")?;
    temporal_option_string(interp, module, &options, "calendarName")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
        .map(|value| value.unwrap_or_default())
}

fn temporal_calendar_slot_or_iso(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<temporal_rs::Calendar, InterpError> {
    let calendar = interp.get_property_value(module, value, &Value::string("calendar"), value)?;
    if calendar.is_undefined() {
        Ok(temporal_rs::Calendar::ISO)
    } else {
        to_temporal_calendar_identifier(interp, module, calendar)
    }
}

fn temporal_month_code_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
) -> Result<Option<temporal_rs::MonthCode>, InterpError> {
    let value = interp.get_property_value(module, object, &Value::string("monthCode"), object)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let ValueData::String(string) = primitive.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal monthCode must be a string",
        )));
    };
    string
        .parse::<temporal_rs::MonthCode>()
        .map(Some)
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_positive_u8_field(value: Option<i32>, name: &str) -> Result<Option<u8>, InterpError> {
    value
        .map(|value| {
            u8::try_from(value)
                .ok()
                .filter(|value| *value != 0)
                .ok_or_else(|| {
                    InterpError::Throw(range_error_value(&format!(
                        "Temporal {name} field is outside the supported range"
                    )))
                })
        })
        .transpose()
}

fn to_temporal_plain_month_day(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainMonthDay, InterpError> {
    if let Ok(month_day) = temporal_plain_month_day_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(month_day);
    }
    if let ValueData::String(source) = value.data() {
        let result = temporal_rs::PlainMonthDay::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(result);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainMonthDay input must be a string or object",
        )));
    }
    let calendar = temporal_calendar_slot_or_iso(interp, module, &value)?;
    let day = temporal_positive_u8_field(
        temporal_integer_field(interp, module, &value, "day")?,
        "day",
    )?;
    let month = temporal_positive_u8_field(
        temporal_integer_field(interp, module, &value, "month")?,
        "month",
    )?;
    let month_code = temporal_month_code_field(interp, module, &value)?;
    let year = temporal_integer_field(interp, module, &value, "year")?;
    let overflow = temporal_overflow_option(interp, module, options)?;
    if day.is_none() || (month.is_none() && month_code.is_none()) {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainMonthDay property bag is missing a required field",
        )));
    }
    let partial = temporal_rs::partial::PartialDate::new()
        .with_calendar(calendar)
        .with_year(year)
        .with_month(month)
        .with_month_code(month_code)
        .with_day(day);
    temporal_rs::PlainMonthDay::from_partial(partial, Some(overflow))
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn to_temporal_plain_year_month(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainYearMonth, InterpError> {
    if let Ok(year_month) = temporal_plain_year_month_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(year_month);
    }
    if let ValueData::String(source) = value.data() {
        let result = temporal_rs::PlainYearMonth::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(result);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainYearMonth input must be a string or object",
        )));
    }
    let calendar = temporal_calendar_slot_or_iso(interp, module, &value)?;
    let month = temporal_positive_u8_field(
        temporal_integer_field(interp, module, &value, "month")?,
        "month",
    )?;
    let month_code = temporal_month_code_field(interp, module, &value)?;
    let year = temporal_integer_field(interp, module, &value, "year")?;
    let overflow = temporal_overflow_option(interp, module, options)?;
    if year.is_none() || (month.is_none() && month_code.is_none()) {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainYearMonth property bag is missing a required field",
        )));
    }
    let partial = temporal_rs::partial::PartialYearMonth {
        calendar_fields: temporal_rs::fields::YearMonthCalendarFields::new()
            .with_optional_year(year)
            .with_optional_month(month)
            .with_optional_month_code(month_code),
        calendar,
    };
    temporal_rs::PlainYearMonth::from_partial(partial, Some(overflow))
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn to_temporal_plain_date(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainDate, InterpError> {
    if let Ok(date) = temporal_plain_date_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(date);
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(zoned.to_plain_date());
    }
    if value.is_object() {
        let calendar = temporal_calendar_slot_or_iso(interp, module, &value)?;
        let day = temporal_integer_field(interp, module, &value, "day")?;
        let month = temporal_integer_field(interp, module, &value, "month")?;
        let month_code_value =
            interp.get_property_value(module, &value, &Value::string("monthCode"), &value)?;
        let month_code = if month_code_value.is_undefined() {
            None
        } else {
            let primitive = interp.to_primitive(
                module,
                month_code_value,
                crate::interp::ToPrimitiveHint::String,
            )?;
            match primitive.data() {
                ValueData::String(value) => {
                    let value = value.to_string();
                    // Parse the grammar now, before later fields are coerced.
                    // Calendar-specific suitability is checked by
                    // `from_partial` after all required fields are present.
                    value
                        .parse::<temporal_rs::MonthCode>()
                        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
                    Some(value)
                }
                _ => {
                    return Err(InterpError::Throw(type_error_value(
                        "Temporal monthCode must be a string",
                    )))
                }
            }
        };
        let year = temporal_integer_field(interp, module, &value, "year")?;
        let overflow = temporal_overflow_option(interp, module, options)?;

        if year.is_none() || (month.is_none() && month_code.is_none()) || day.is_none() {
            return Err(InterpError::Throw(type_error_value(
                "Temporal.PlainDate property bag is missing a required field",
            )));
        }
        let month_code = month_code
            .map(|value| value.parse::<temporal_rs::MonthCode>())
            .transpose()
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        let regulate = |value: i32| -> Result<u8, InterpError> {
            // RegulateISODate only constrains positive fields. Zero and
            // negative month/day values are invalid under either overflow
            // policy; upper bounds remain the calendar's responsibility.
            if value <= 0 || value > u8::MAX as i32 {
                return Err(InterpError::Throw(range_error_value(
                    "Temporal.PlainDate field is outside the supported range",
                )));
            }
            Ok(value as u8)
        };
        let partial = temporal_rs::partial::PartialDate::new()
            .with_calendar(calendar)
            .with_year(year)
            .with_month(month.map(regulate).transpose()?)
            .with_month_code(month_code)
            .with_day(day.map(regulate).transpose()?);
        return temporal_rs::PlainDate::from_partial(partial, Some(overflow))
            .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    let ValueData::String(source) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainDate input must be a string or object",
        )));
    };
    let date = temporal_rs::PlainDate::from_utf8(source.as_bytes())
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    temporal_overflow_option(interp, module, options)?;
    Ok(date)
}

fn temporal_plain_date_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let date = temporal_plain_date_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_DATE_YEAR => Value::integer(date.year()),
        TEMPORAL_PLAIN_DATE_MONTH => Value::integer(i32::from(date.month())),
        TEMPORAL_PLAIN_DATE_MONTH_CODE => Value::string(date.month_code().as_str()),
        TEMPORAL_PLAIN_DATE_DAY => Value::integer(i32::from(date.day())),
        TEMPORAL_PLAIN_DATE_DAY_OF_WEEK => Value::integer(i32::from(date.day_of_week())),
        TEMPORAL_PLAIN_DATE_DAY_OF_YEAR => Value::integer(i32::from(date.day_of_year())),
        TEMPORAL_PLAIN_DATE_WEEK_OF_YEAR => date
            .week_of_year()
            .map_or_else(Value::undefined, |value| Value::integer(i32::from(value))),
        TEMPORAL_PLAIN_DATE_YEAR_OF_WEEK => date
            .year_of_week()
            .map_or_else(Value::undefined, Value::integer),
        TEMPORAL_PLAIN_DATE_DAYS_IN_WEEK => Value::integer(i32::from(date.days_in_week())),
        TEMPORAL_PLAIN_DATE_DAYS_IN_MONTH => Value::integer(i32::from(date.days_in_month())),
        TEMPORAL_PLAIN_DATE_DAYS_IN_YEAR => Value::integer(i32::from(date.days_in_year())),
        TEMPORAL_PLAIN_DATE_MONTHS_IN_YEAR => Value::integer(i32::from(date.months_in_year())),
        TEMPORAL_PLAIN_DATE_IN_LEAP_YEAR => Value::boolean(date.in_leap_year()),
        TEMPORAL_PLAIN_DATE_CALENDAR_ID => Value::string(date.calendar().identifier()),
        TEMPORAL_PLAIN_DATE_ERA => date
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_PLAIN_DATE_ERA_YEAR => date
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.PlainDate getter"),
    })
}

fn temporal_duration_value(this: &Value) -> Result<temporal_rs::Duration, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::Duration(duration)) => Some(*duration),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.Duration method called on incompatible receiver",
            ))
        })
}

fn temporal_duration_object(
    interp: &Interpreter,
    duration: temporal_rs::Duration,
) -> Result<Value, InterpError> {
    // Temporal.Duration slots contain ECMAScript Numbers. `temporal_rs`
    // stores integral components exactly, so canonicalize each component
    // through binary64 at the JS boundary. This ensures getters, formatting,
    // and later arithmetic all observe the same precision loss.
    let number_integer = |value: i128| (value as f64) as i128;
    let duration = temporal_rs::Duration::new(
        number_integer(i128::from(duration.years())) as i64,
        number_integer(i128::from(duration.months())) as i64,
        number_integer(i128::from(duration.weeks())) as i64,
        number_integer(i128::from(duration.days())) as i64,
        number_integer(i128::from(duration.hours())) as i64,
        number_integer(i128::from(duration.minutes())) as i64,
        number_integer(i128::from(duration.seconds())) as i64,
        number_integer(i128::from(duration.milliseconds())) as i64,
        number_integer(duration.microseconds()),
        number_integer(duration.nanoseconds()),
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let prototype = interp
        .temporal_duration_prototype()
        .ok_or_else(|| InterpError::Internal("Temporal.Duration prototype is missing".into()))?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.Duration";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::Duration(duration));
    }
    Ok(Value::object(object))
}

fn temporal_duration_integer(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<i128, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => f64::from(*value),
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > i128::MAX as f64 {
        return Err(InterpError::Throw(range_error_value(
            "Temporal.Duration fields must be finite integral Numbers",
        )));
    }
    Ok(number as i128)
}

fn to_temporal_duration(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::Duration, InterpError> {
    if let Ok(duration) = temporal_duration_value(&value) {
        return Ok(duration);
    }
    if let ValueData::String(source) = value.data() {
        return temporal_rs::Duration::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration input must be a string or object",
        )));
    }
    let fields = to_partial_temporal_duration(interp, module, &value)?;
    temporal_rs::Duration::from_partial_duration(fields)
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn to_partial_temporal_duration(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<temporal_rs::partial::PartialDuration, InterpError> {
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration fields must be an object",
        )));
    }
    let mut fields = temporal_rs::partial::PartialDuration::empty();
    for name in [
        "days",
        "hours",
        "microseconds",
        "milliseconds",
        "minutes",
        "months",
        "nanoseconds",
        "seconds",
        "weeks",
        "years",
    ] {
        let field = interp.get_property_value(module, value, &Value::string(name), value)?;
        if field.is_undefined() {
            continue;
        }
        let field = temporal_duration_integer(interp, module, field)?;
        let as_i64 = || {
            i64::try_from(field).map_err(|_| {
                InterpError::Throw(range_error_value(
                    "Temporal.Duration field is outside the supported range",
                ))
            })
        };
        match name {
            "days" => fields.days = Some(as_i64()?),
            "hours" => fields.hours = Some(as_i64()?),
            "microseconds" => fields.microseconds = Some(field),
            "milliseconds" => fields.milliseconds = Some(as_i64()?),
            "minutes" => fields.minutes = Some(as_i64()?),
            "months" => fields.months = Some(as_i64()?),
            "nanoseconds" => fields.nanoseconds = Some(field),
            "seconds" => fields.seconds = Some(as_i64()?),
            "weeks" => fields.weeks = Some(as_i64()?),
            "years" => fields.years = Some(as_i64()?),
            _ => unreachable!(),
        }
    }
    if fields.is_empty() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration property bag must contain a duration field",
        )));
    }
    Ok(fields)
}

fn temporal_duration_relative_to(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: Value,
) -> Result<Option<temporal_rs::options::RelativeTo>, InterpError> {
    if options.is_undefined() {
        return Ok(None);
    }
    if !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration compare options must be an object",
        )));
    }
    let value =
        interp.get_property_value(module, &options, &Value::string("relativeTo"), &options)?;
    if value.is_undefined() {
        return Ok(None);
    }
    if let Ok(date) = temporal_plain_date_value(&value) {
        return Ok(Some(date.into()));
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        return Ok(Some(zoned.into()));
    }
    if let ValueData::String(source) = value.data() {
        let relative = temporal_rs::options::RelativeTo::try_from_str_with_provider(
            source.as_str(),
            &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return Ok(Some(relative));
    }
    if value.is_object() {
        return temporal_duration_relative_to_property_bag(interp, module, &value).map(Some);
    }
    Err(InterpError::Throw(type_error_value(
        "Temporal relativeTo must be a date-like object or string",
    )))
}

fn temporal_duration_relative_to_property_bag(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<temporal_rs::options::RelativeTo, InterpError> {
    let calendar_value =
        interp.get_property_value(module, value, &Value::string("calendar"), value)?;
    let calendar = temporal_calendar_from_value(Some(&calendar_value))?;
    let day = temporal_small_integer_field::<u8>(interp, module, value, "day")?;
    let hour = temporal_small_integer_field::<u8>(interp, module, value, "hour")?;
    let microsecond = temporal_small_integer_field::<u16>(interp, module, value, "microsecond")?;
    let millisecond = temporal_small_integer_field::<u16>(interp, module, value, "millisecond")?;
    let minute = temporal_small_integer_field::<u8>(interp, module, value, "minute")?;
    let month = temporal_small_integer_field::<u8>(interp, module, value, "month")?;
    let month_code_value =
        interp.get_property_value(module, value, &Value::string("monthCode"), value)?;
    let month_code = if month_code_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, month_code_value, "monthCode")?;
        Some(
            string
                .parse::<temporal_rs::MonthCode>()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let nanosecond = temporal_small_integer_field::<u16>(interp, module, value, "nanosecond")?;
    let offset_value = interp.get_property_value(module, value, &Value::string("offset"), value)?;
    let offset = if offset_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, offset_value, "offset")?;
        Some(
            temporal_rs::UtcOffset::from_utf8(string.as_bytes())
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let second = temporal_small_integer_field::<u8>(interp, module, value, "second")?;
    let time_zone_value =
        interp.get_property_value(module, value, &Value::string("timeZone"), value)?;
    let year = temporal_integer_field(interp, module, value, "year")?;

    let fields = temporal_rs::fields::CalendarFields::new()
        .with_optional_year(year)
        .with_optional_month(month)
        .with_optional_month_code(month_code)
        .with_optional_day(day);
    if time_zone_value.is_undefined() {
        let partial = temporal_rs::partial::PartialDate {
            calendar_fields: fields,
            calendar,
        };
        let date = temporal_rs::PlainDate::from_partial(
            partial,
            Some(temporal_rs::options::Overflow::Constrain),
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        return Ok(date.into());
    }

    let time_zone = temporal_time_zone_from_value(&time_zone_value)?;
    let time = temporal_rs::partial::PartialTime::new()
        .with_hour(hour)
        .with_minute(minute)
        .with_second(second)
        .with_millisecond(millisecond)
        .with_microsecond(microsecond)
        .with_nanosecond(nanosecond);
    let mut partial = temporal_rs::partial::PartialZonedDateTime::new();
    partial.calendar = calendar;
    partial = partial
        .with_calendar_fields(fields)
        .with_time(time)
        .with_timezone(Some(time_zone));
    if let Some(offset) = offset {
        partial = partial.with_offset(offset);
    }
    let zoned = temporal_rs::ZonedDateTime::from_partial_with_provider(
        partial,
        Some(temporal_rs::options::Overflow::Constrain),
        Some(temporal_rs::options::Disambiguation::Compatible),
        Some(temporal_rs::options::OffsetDisambiguation::Reject),
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    Ok(zoned.into())
}

fn temporal_duration_relative_to_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Option<temporal_rs::options::RelativeTo>, InterpError> {
    if value.is_undefined() {
        return Ok(None);
    }
    let options = js_runtime::object::ObjectData::new_handle();
    options
        .borrow_mut()
        .insert_string_property("relativeTo".into(), PropertyDescriptor::data(value));
    temporal_duration_relative_to(interp, module, Value::object(options))
}

fn temporal_duration_round_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<
    (
        temporal_rs::options::RoundingOptions,
        Option<temporal_rs::options::RelativeTo>,
    ),
    InterpError,
> {
    if value.is_undefined() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration.prototype.round requires an argument",
        )));
    }
    if let ValueData::String(unit) = value.data() {
        let mut options = temporal_rs::options::RoundingOptions::default();
        options.smallest_unit =
            Some(unit.parse().map_err(|_| {
                InterpError::Throw(range_error_value("invalid Temporal smallestUnit"))
            })?);
        return Ok((options, None));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration round options must be a string or object",
        )));
    }

    let largest_unit = temporal_option_string(interp, module, &value, "largestUnit")?
        .map(|unit| unit.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal largestUnit")))?;
    let relative_to_value =
        interp.get_property_value(module, &value, &Value::string("relativeTo"), &value)?;
    let relative_to = temporal_duration_relative_to_value(interp, module, relative_to_value)?;

    let increment_value =
        interp.get_property_value(module, &value, &Value::string("roundingIncrement"), &value)?;
    let increment = if increment_value.is_undefined() {
        None
    } else {
        let primitive = interp.to_primitive(
            module,
            increment_value,
            crate::interp::ToPrimitiveHint::Number,
        )?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => f64::from(*value),
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        Some(
            temporal_rs::options::RoundingIncrement::try_from(number)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let rounding_mode = temporal_option_string(interp, module, &value, "roundingMode")?
        .map(|mode| mode.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let smallest_unit = temporal_option_string(interp, module, &value, "smallestUnit")?
        .map(|unit| unit.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal smallestUnit")))?;

    let mut options = temporal_rs::options::RoundingOptions::default();
    options.largest_unit = largest_unit;
    options.smallest_unit = smallest_unit;
    options.rounding_mode = rounding_mode;
    options.increment = increment;
    Ok((options, relative_to))
}

fn temporal_duration_total_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<
    (
        temporal_rs::options::Unit,
        Option<temporal_rs::options::RelativeTo>,
    ),
    InterpError,
> {
    if let ValueData::String(unit) = value.data() {
        let unit = unit
            .parse()
            .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal unit")))?;
        return Ok((unit, None));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.Duration total options must be a string or object",
        )));
    }
    let relative_to_value =
        interp.get_property_value(module, &value, &Value::string("relativeTo"), &value)?;
    let relative_to = temporal_duration_relative_to_value(interp, module, relative_to_value)?;
    let unit = temporal_option_string(interp, module, &value, "unit")?
        .ok_or_else(|| InterpError::Throw(range_error_value("Temporal total unit is required")))?
        .parse()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal unit")))?;
    Ok((unit, relative_to))
}

fn temporal_integer_value(value: i128) -> Value {
    i32::try_from(value)
        .map(Value::integer)
        .unwrap_or_else(|_| Value::number(value as f64))
}

fn temporal_duration_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let duration = temporal_duration_value(this)?;
    Ok(match native {
        TEMPORAL_DURATION_YEARS => temporal_integer_value(i128::from(duration.years())),
        TEMPORAL_DURATION_MONTHS => temporal_integer_value(i128::from(duration.months())),
        TEMPORAL_DURATION_WEEKS => temporal_integer_value(i128::from(duration.weeks())),
        TEMPORAL_DURATION_DAYS => temporal_integer_value(i128::from(duration.days())),
        TEMPORAL_DURATION_HOURS => temporal_integer_value(i128::from(duration.hours())),
        TEMPORAL_DURATION_MINUTES => temporal_integer_value(i128::from(duration.minutes())),
        TEMPORAL_DURATION_SECONDS => temporal_integer_value(i128::from(duration.seconds())),
        TEMPORAL_DURATION_MILLISECONDS => {
            temporal_integer_value(i128::from(duration.milliseconds()))
        }
        TEMPORAL_DURATION_MICROSECONDS => temporal_integer_value(duration.microseconds()),
        TEMPORAL_DURATION_NANOSECONDS => temporal_integer_value(duration.nanoseconds()),
        TEMPORAL_DURATION_SIGN => Value::integer(match duration.sign() {
            temporal_rs::Sign::Negative => -1,
            temporal_rs::Sign::Zero => 0,
            temporal_rs::Sign::Positive => 1,
        }),
        TEMPORAL_DURATION_BLANK => Value::boolean(duration.is_zero()),
        _ => unreachable!("unknown Temporal.Duration getter"),
    })
}

fn temporal_zoned_date_time_value(this: &Value) -> Result<temporal_rs::ZonedDateTime, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| match &object.borrow().temporal {
            Some(js_runtime::object::TemporalValue::ZonedDateTime(zoned)) => Some(zoned.clone()),
            _ => None,
        })
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Temporal.ZonedDateTime method called on incompatible receiver",
            ))
        })
}

fn temporal_zoned_date_time_object(
    interp: &Interpreter,
    zoned: temporal_rs::ZonedDateTime,
) -> Result<Value, InterpError> {
    let prototype = interp.temporal_zoned_date_time_prototype().ok_or_else(|| {
        InterpError::Internal("Temporal.ZonedDateTime prototype is missing".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Temporal.ZonedDateTime";
        data.proto = Some(prototype);
        data.temporal = Some(js_runtime::object::TemporalValue::ZonedDateTime(zoned));
    }
    Ok(Value::object(object))
}

fn temporal_to_bigint_i128(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<i128, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let bigint = match primitive.data() {
        ValueData::BigInt(value) => value.clone(),
        ValueData::Boolean(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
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
                "Temporal epochNanoseconds must be convertible to BigInt",
            )))
        }
    };
    bigint.0.parse::<i128>().map_err(|_| {
        InterpError::Throw(range_error_value(
            "Temporal epochNanoseconds is outside the supported range",
        ))
    })
}

fn temporal_time_zone_from_value(value: &Value) -> Result<temporal_rs::TimeZone, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(value) {
        return Ok(*zoned.time_zone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal timeZone must be a string",
        )));
    };
    temporal_rs::TimeZone::try_from_str_with_provider(
        identifier,
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_time_zone_identifier_from_value(
    value: &Value,
) -> Result<temporal_rs::TimeZone, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(value) {
        return Ok(*zoned.time_zone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal timeZone must be a string",
        )));
    };
    temporal_rs::TimeZone::try_from_identifier_str_with_provider(
        identifier,
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_now_instant() -> Result<temporal_rs::Instant, InterpError> {
    let nanoseconds = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => {
            i128::from(duration.as_secs()) * 1_000_000_000 + i128::from(duration.subsec_nanos())
        }
        Err(error) => {
            let duration = error.duration();
            -(i128::from(duration.as_secs()) * 1_000_000_000 + i128::from(duration.subsec_nanos()))
        }
    };
    temporal_rs::Instant::try_new(nanoseconds)
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_now_time_zone(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::TimeZone, InterpError> {
    if value.is_undefined() {
        return temporal_rs::TimeZone::try_from_identifier_str_with_provider(
            "UTC",
            &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
        )
        .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    to_temporal_time_zone_identifier(interp, module, value)
}

fn to_temporal_time_zone_identifier(
    _interp: &mut Interpreter,
    _module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::TimeZone, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        return Ok(*zoned.time_zone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal timeZone must be a string",
        )));
    };
    temporal_rs::TimeZone::try_from_str_with_provider(
        identifier,
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn to_temporal_calendar_identifier(
    _interp: &mut Interpreter,
    _module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::Calendar, InterpError> {
    if let Ok(date) = temporal_plain_date_value(&value) {
        return Ok(date.calendar().clone());
    }
    if let Ok(month_day) = temporal_plain_month_day_value(&value) {
        return Ok(month_day.calendar().clone());
    }
    if let Ok(year_month) = temporal_plain_year_month_value(&value) {
        return Ok(year_month.calendar().clone());
    }
    if let Ok(date_time) = temporal_plain_date_time_value(&value) {
        return Ok(date_time.calendar().clone());
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        return Ok(zoned.calendar().clone());
    }
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal calendar must be a string",
        )));
    };
    identifier
        .parse::<temporal_rs::Calendar>()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_calendar_from_value(
    value: Option<&Value>,
) -> Result<temporal_rs::Calendar, InterpError> {
    let Some(value) = value.filter(|value| !value.is_undefined()) else {
        return Ok(temporal_rs::Calendar::ISO);
    };
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal calendar must be a string",
        )));
    };
    identifier
        .parse::<temporal_rs::Calendar>()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_calendar_identifier_from_value(
    value: Option<&Value>,
) -> Result<temporal_rs::Calendar, InterpError> {
    let Some(value) = value.filter(|value| !value.is_undefined()) else {
        return Ok(temporal_rs::Calendar::ISO);
    };
    let ValueData::String(identifier) = value.data() else {
        return Err(InterpError::Throw(type_error_value(
            "Temporal calendar must be a string",
        )));
    };
    temporal_rs::Calendar::try_from_utf8(identifier.as_bytes())
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn to_temporal_zoned_date_time(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::ZonedDateTime, InterpError> {
    to_temporal_zoned_date_time_with_options(interp, module, value, Value::undefined())
}

fn temporal_string_option<T: std::str::FromStr>(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
    name: &str,
    default: T,
) -> Result<T, InterpError> {
    let value = interp.get_property_value(module, options, &Value::string(name), options)?;
    if value.is_undefined() {
        return Ok(default);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let string = crate::interp::to_string_of_primitive(&primitive)?;
    string.parse().map_err(|_| {
        InterpError::Throw(range_error_value(&format!(
            "invalid Temporal {name} option"
        )))
    })
}

fn temporal_option_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
    name: &str,
) -> Result<Option<String>, InterpError> {
    let value = interp.get_property_value(module, options, &Value::string(name), options)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    Ok(Some(crate::interp::to_string_of_primitive(&primitive)?))
}

fn temporal_options_object(value: Value, operation: &str) -> Result<Value, InterpError> {
    if value.is_undefined() {
        return Ok(Value::object(js_runtime::object::ObjectData::new_handle()));
    }
    if value.is_object() {
        return Ok(value);
    }
    Err(InterpError::Throw(type_error_value(&format!(
        "Temporal {operation} options must be an object"
    ))))
}

fn temporal_fractional_second_digits(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
) -> Result<temporal_rs::parsers::Precision, InterpError> {
    let value = interp.get_property_value(
        module,
        options,
        &Value::string("fractionalSecondDigits"),
        options,
    )?;
    if value.is_undefined() {
        return Ok(temporal_rs::parsers::Precision::Auto);
    }
    let primitive = match value.data() {
        ValueData::Integer(_) | ValueData::Number(_) => value,
        _ => interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?,
    };
    match primitive.data() {
        ValueData::Integer(value) if (0..=9).contains(value) => {
            Ok(temporal_rs::parsers::Precision::Digit(*value as u8))
        }
        ValueData::Number(value) if value.is_finite() && (0.0..10.0).contains(&value.floor()) => {
            Ok(temporal_rs::parsers::Precision::Digit(value.floor() as u8))
        }
        ValueData::String(value) if value.as_str() == "auto" => {
            Ok(temporal_rs::parsers::Precision::Auto)
        }
        ValueData::Symbol(_) => Err(InterpError::Throw(type_error_value(
            "fractionalSecondDigits cannot be a Symbol",
        ))),
        _ => Err(InterpError::Throw(range_error_value(
            "fractionalSecondDigits must be 'auto' or an integer from 0 through 9",
        ))),
    }
}

fn temporal_to_string_rounding_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: &Value,
) -> Result<temporal_rs::options::ToStringRoundingOptions, InterpError> {
    let precision = temporal_fractional_second_digits(interp, module, options)?;
    let rounding_mode = temporal_option_string(interp, module, options, "roundingMode")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let smallest_unit = temporal_option_string(interp, module, options, "smallestUnit")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal smallestUnit")))?;
    Ok(temporal_rs::options::ToStringRoundingOptions {
        precision,
        smallest_unit,
        rounding_mode,
    })
}

fn temporal_rounding_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::options::RoundingOptions, InterpError> {
    let mut options = temporal_rs::options::RoundingOptions::default();
    if let ValueData::String(unit) = value.data() {
        options.smallest_unit =
            Some(unit.parse().map_err(|_| {
                InterpError::Throw(range_error_value("invalid Temporal smallestUnit"))
            })?);
        return Ok(options);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal round options must be a string or object",
        )));
    }

    let increment_value =
        interp.get_property_value(module, &value, &Value::string("roundingIncrement"), &value)?;
    if !increment_value.is_undefined() {
        let primitive = interp.to_primitive(
            module,
            increment_value,
            crate::interp::ToPrimitiveHint::Number,
        )?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => f64::from(*value),
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        options.increment = Some(
            temporal_rs::options::RoundingIncrement::try_from(number)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        );
    }
    if let Some(mode) = temporal_option_string(interp, module, &value, "roundingMode")? {
        options.rounding_mode = Some(
            mode.parse()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        );
    }
    if let Some(unit) = temporal_option_string(interp, module, &value, "smallestUnit")? {
        options.smallest_unit =
            Some(unit.parse().map_err(|_| {
                InterpError::Throw(range_error_value("invalid Temporal smallestUnit"))
            })?);
    }
    Ok(options)
}

fn temporal_difference_settings(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<temporal_rs::options::DifferenceSettings, InterpError> {
    let options = temporal_options_object(value, "difference")?;
    let largest_unit = temporal_option_string(interp, module, &options, "largestUnit")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal largestUnit")))?;

    let increment_value = interp.get_property_value(
        module,
        &options,
        &Value::string("roundingIncrement"),
        &options,
    )?;
    let increment = if increment_value.is_undefined() {
        None
    } else {
        let primitive = interp.to_primitive(
            module,
            increment_value,
            crate::interp::ToPrimitiveHint::Number,
        )?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => f64::from(*value),
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        Some(
            temporal_rs::options::RoundingIncrement::try_from(number)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };

    let rounding_mode = temporal_option_string(interp, module, &options, "roundingMode")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
    let smallest_unit = temporal_option_string(interp, module, &options, "smallestUnit")?
        .map(|value| value.parse())
        .transpose()
        .map_err(|_| InterpError::Throw(range_error_value("invalid Temporal smallestUnit")))?;

    let mut settings = temporal_rs::options::DifferenceSettings::default();
    settings.largest_unit = largest_unit;
    settings.smallest_unit = smallest_unit;
    settings.rounding_mode = rounding_mode;
    settings.increment = increment;
    Ok(settings)
}

fn temporal_zoned_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    options: Value,
) -> Result<
    (
        temporal_rs::options::Disambiguation,
        temporal_rs::options::OffsetDisambiguation,
        temporal_rs::options::Overflow,
    ),
    InterpError,
> {
    if !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal options must be an object",
        )));
    }
    let disambiguation = temporal_string_option(
        interp,
        module,
        &options,
        "disambiguation",
        temporal_rs::options::Disambiguation::Compatible,
    )?;
    let offset = temporal_string_option(
        interp,
        module,
        &options,
        "offset",
        temporal_rs::options::OffsetDisambiguation::Reject,
    )?;
    let overflow = temporal_string_option(
        interp,
        module,
        &options,
        "overflow",
        temporal_rs::options::Overflow::Constrain,
    )?;
    Ok((disambiguation, offset, overflow))
}

fn temporal_small_integer_field<T>(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    name: &str,
) -> Result<Option<T>, InterpError>
where
    T: TryFrom<i32>,
{
    temporal_integer_field(interp, module, object, name)?
        .map(|value| {
            T::try_from(value).map_err(|_| {
                InterpError::Throw(range_error_value(&format!(
                    "Temporal {name} field is outside the supported range"
                )))
            })
        })
        .transpose()
}

fn temporal_reject_calendar_or_time_zone(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    fields: &Value,
) -> Result<(), InterpError> {
    if !fields.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal fields must be an object",
        )));
    }
    if crate::interp::obj_as_object(fields).is_some_and(|object| object.borrow().temporal.is_some())
    {
        return Err(InterpError::Throw(type_error_value(
            "Temporal fields must be a partial property bag",
        )));
    }
    let calendar = interp.get_property_value(module, fields, &Value::string("calendar"), fields)?;
    let time_zone =
        interp.get_property_value(module, fields, &Value::string("timeZone"), fields)?;
    if !calendar.is_undefined() || !time_zone.is_undefined() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal fields must not contain calendar or timeZone",
        )));
    }
    Ok(())
}

fn temporal_partial_time_fields(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    fields: &Value,
) -> Result<temporal_rs::partial::PartialTime, InterpError> {
    Ok(temporal_rs::partial::PartialTime::new()
        .with_hour(temporal_small_integer_field::<u8>(
            interp, module, fields, "hour",
        )?)
        .with_microsecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            fields,
            "microsecond",
        )?)
        .with_millisecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            fields,
            "millisecond",
        )?)
        .with_minute(temporal_small_integer_field::<u8>(
            interp, module, fields, "minute",
        )?)
        .with_nanosecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            fields,
            "nanosecond",
        )?)
        .with_second(temporal_small_integer_field::<u8>(
            interp, module, fields, "second",
        )?))
}

fn temporal_string_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    name: &str,
) -> Result<String, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    let ValueData::String(value) = primitive.data() else {
        return Err(InterpError::Throw(type_error_value(&format!(
            "Temporal {name} field must be a string"
        ))));
    };
    Ok(value.to_string())
}

fn to_temporal_plain_date_time(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainDateTime, InterpError> {
    if let Ok(date_time) = temporal_plain_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(date_time);
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(zoned.to_plain_date_time());
    }
    if let ValueData::String(source) = value.data() {
        let date_time = temporal_rs::PlainDateTime::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(date_time);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainDateTime input must be a string or object",
        )));
    }

    let calendar_value =
        interp.get_property_value(module, &value, &Value::string("calendar"), &value)?;
    let calendar = temporal_calendar_from_value(Some(&calendar_value))?;
    let day = temporal_small_integer_field::<u8>(interp, module, &value, "day")?;
    let hour = temporal_small_integer_field::<u8>(interp, module, &value, "hour")?;
    let microsecond = temporal_small_integer_field::<u16>(interp, module, &value, "microsecond")?;
    let millisecond = temporal_small_integer_field::<u16>(interp, module, &value, "millisecond")?;
    let minute = temporal_small_integer_field::<u8>(interp, module, &value, "minute")?;
    let month = temporal_small_integer_field::<u8>(interp, module, &value, "month")?;
    let month_code_value =
        interp.get_property_value(module, &value, &Value::string("monthCode"), &value)?;
    let month_code = if month_code_value.is_undefined() {
        None
    } else {
        Some(
            temporal_string_field(interp, module, month_code_value, "monthCode")?
                .parse::<temporal_rs::MonthCode>()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let nanosecond = temporal_small_integer_field::<u16>(interp, module, &value, "nanosecond")?;
    let second = temporal_small_integer_field::<u8>(interp, module, &value, "second")?;
    let year = temporal_integer_field(interp, module, &value, "year")?;
    let overflow = temporal_overflow_option(interp, module, options)?;

    if year.is_none() || (month.is_none() && month_code.is_none()) || day.is_none() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainDateTime property bag is missing a required field",
        )));
    }
    let fields = temporal_rs::fields::DateTimeFields::new()
        .with_partial_date(
            temporal_rs::fields::CalendarFields::new()
                .with_optional_year(year)
                .with_optional_month(month)
                .with_optional_month_code(month_code)
                .with_optional_day(day),
        )
        .with_partial_time(
            temporal_rs::partial::PartialTime::new()
                .with_hour(hour)
                .with_minute(minute)
                .with_second(second)
                .with_millisecond(millisecond)
                .with_microsecond(microsecond)
                .with_nanosecond(nanosecond),
        );
    temporal_rs::PlainDateTime::from_partial(
        temporal_rs::partial::PartialDateTime { fields, calendar },
        Some(overflow),
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_plain_date_time_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let date_time = temporal_plain_date_time_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_DATE_TIME_YEAR => Value::integer(date_time.year()),
        TEMPORAL_PLAIN_DATE_TIME_MONTH => Value::integer(i32::from(date_time.month())),
        TEMPORAL_PLAIN_DATE_TIME_MONTH_CODE => Value::string(date_time.month_code().as_str()),
        TEMPORAL_PLAIN_DATE_TIME_DAY => Value::integer(i32::from(date_time.day())),
        TEMPORAL_PLAIN_DATE_TIME_HOUR => Value::integer(i32::from(date_time.hour())),
        TEMPORAL_PLAIN_DATE_TIME_MINUTE => Value::integer(i32::from(date_time.minute())),
        TEMPORAL_PLAIN_DATE_TIME_SECOND => Value::integer(i32::from(date_time.second())),
        TEMPORAL_PLAIN_DATE_TIME_MILLISECOND => Value::integer(i32::from(date_time.millisecond())),
        TEMPORAL_PLAIN_DATE_TIME_MICROSECOND => Value::integer(i32::from(date_time.microsecond())),
        TEMPORAL_PLAIN_DATE_TIME_NANOSECOND => Value::integer(i32::from(date_time.nanosecond())),
        TEMPORAL_PLAIN_DATE_TIME_CALENDAR_ID => Value::string(date_time.calendar().identifier()),
        TEMPORAL_PLAIN_DATE_TIME_DAY_OF_WEEK => Value::integer(i32::from(date_time.day_of_week())),
        TEMPORAL_PLAIN_DATE_TIME_DAY_OF_YEAR => Value::integer(i32::from(date_time.day_of_year())),
        TEMPORAL_PLAIN_DATE_TIME_WEEK_OF_YEAR => date_time
            .week_of_year()
            .map_or_else(Value::undefined, |value| Value::integer(i32::from(value))),
        TEMPORAL_PLAIN_DATE_TIME_YEAR_OF_WEEK => date_time
            .year_of_week()
            .map_or_else(Value::undefined, Value::integer),
        TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_WEEK => {
            Value::integer(i32::from(date_time.days_in_week()))
        }
        TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_MONTH => {
            Value::integer(i32::from(date_time.days_in_month()))
        }
        TEMPORAL_PLAIN_DATE_TIME_DAYS_IN_YEAR => {
            Value::integer(i32::from(date_time.days_in_year()))
        }
        TEMPORAL_PLAIN_DATE_TIME_MONTHS_IN_YEAR => {
            Value::integer(i32::from(date_time.months_in_year()))
        }
        TEMPORAL_PLAIN_DATE_TIME_IN_LEAP_YEAR => Value::boolean(date_time.in_leap_year()),
        TEMPORAL_PLAIN_DATE_TIME_ERA => date_time
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_PLAIN_DATE_TIME_ERA_YEAR => date_time
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.PlainDateTime getter"),
    })
}

fn to_temporal_plain_time(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::PlainTime, InterpError> {
    if let Ok(time) = temporal_plain_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(time);
    }
    if let Ok(date_time) = temporal_plain_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(date_time.to_plain_time());
    }
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        temporal_overflow_option(interp, module, options)?;
        return Ok(zoned.to_plain_time());
    }
    if let ValueData::String(source) = value.data() {
        let time = temporal_rs::PlainTime::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        temporal_overflow_option(interp, module, options)?;
        return Ok(time);
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.PlainTime input must be a string or object",
        )));
    }
    let partial = temporal_rs::partial::PartialTime::new()
        .with_hour(temporal_small_integer_field::<u8>(
            interp, module, &value, "hour",
        )?)
        .with_microsecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            &value,
            "microsecond",
        )?)
        .with_millisecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            &value,
            "millisecond",
        )?)
        .with_minute(temporal_small_integer_field::<u8>(
            interp, module, &value, "minute",
        )?)
        .with_nanosecond(temporal_small_integer_field::<u16>(
            interp,
            module,
            &value,
            "nanosecond",
        )?)
        .with_second(temporal_small_integer_field::<u8>(
            interp, module, &value, "second",
        )?);
    let overflow = temporal_overflow_option(interp, module, options)?;
    temporal_rs::PlainTime::from_partial(partial, Some(overflow))
        .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_plain_time_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let time = temporal_plain_time_value(this)?;
    Ok(match native {
        TEMPORAL_PLAIN_TIME_HOUR => Value::integer(i32::from(time.hour())),
        TEMPORAL_PLAIN_TIME_MINUTE => Value::integer(i32::from(time.minute())),
        TEMPORAL_PLAIN_TIME_SECOND => Value::integer(i32::from(time.second())),
        TEMPORAL_PLAIN_TIME_MILLISECOND => Value::integer(i32::from(time.millisecond())),
        TEMPORAL_PLAIN_TIME_MICROSECOND => Value::integer(i32::from(time.microsecond())),
        TEMPORAL_PLAIN_TIME_NANOSECOND => Value::integer(i32::from(time.nanosecond())),
        _ => unreachable!("unknown Temporal.PlainTime getter"),
    })
}

fn to_temporal_zoned_date_time_with_options(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
    options: Value,
) -> Result<temporal_rs::ZonedDateTime, InterpError> {
    if let Ok(zoned) = temporal_zoned_date_time_value(&value) {
        let options = if options.is_undefined() {
            js_runtime::object::ObjectData::new_handle()
        } else {
            crate::interp::obj_as_object(&options)
                .cloned()
                .ok_or_else(|| {
                    InterpError::Throw(type_error_value("Temporal options must be an object"))
                })?
        };
        temporal_zoned_options(interp, module, Value::object(options))?;
        return Ok(zoned);
    }
    if let ValueData::String(source) = value.data() {
        // Parse before GetOptionsObject, but defer exact-time interpretation until
        // after the options are known. In particular, offset="use" and "ignore"
        // accept strings that the default "reject" interpretation does not.
        temporal_rs::parsed_intermediates::ParsedZonedDateTime::from_utf8(source.as_bytes())
            .map_err(|error| InterpError::Throw(temporal_error_value(error)))?;
        let options = if options.is_undefined() {
            js_runtime::object::ObjectData::new_handle()
        } else {
            crate::interp::obj_as_object(&options)
                .cloned()
                .ok_or_else(|| {
                    InterpError::Throw(type_error_value("Temporal options must be an object"))
                })?
        };
        let (disambiguation, offset, _) =
            temporal_zoned_options(interp, module, Value::object(options))?;
        return temporal_rs::ZonedDateTime::from_utf8(source.as_bytes(), disambiguation, offset)
            .map_err(|error| InterpError::Throw(temporal_error_value(error)));
    }
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Temporal.ZonedDateTime input must be a string or object",
        )));
    }

    let calendar_value =
        interp.get_property_value(module, &value, &Value::string("calendar"), &value)?;
    let calendar = temporal_calendar_from_value(Some(&calendar_value))?;
    let day = temporal_small_integer_field::<u8>(interp, module, &value, "day")?;
    let hour = temporal_small_integer_field::<u8>(interp, module, &value, "hour")?;
    let microsecond = temporal_small_integer_field::<u16>(interp, module, &value, "microsecond")?;
    let millisecond = temporal_small_integer_field::<u16>(interp, module, &value, "millisecond")?;
    let minute = temporal_small_integer_field::<u8>(interp, module, &value, "minute")?;
    let month = temporal_small_integer_field::<u8>(interp, module, &value, "month")?;
    let month_code_value =
        interp.get_property_value(module, &value, &Value::string("monthCode"), &value)?;
    let month_code = if month_code_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, month_code_value, "monthCode")?;
        Some(
            string
                .parse::<temporal_rs::MonthCode>()
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let nanosecond = temporal_small_integer_field::<u16>(interp, module, &value, "nanosecond")?;
    let offset_value =
        interp.get_property_value(module, &value, &Value::string("offset"), &value)?;
    let offset = if offset_value.is_undefined() {
        None
    } else {
        let string = temporal_string_field(interp, module, offset_value, "offset")?;
        Some(
            temporal_rs::UtcOffset::from_utf8(string.as_bytes())
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        )
    };
    let second = temporal_small_integer_field::<u8>(interp, module, &value, "second")?;
    let time_zone_value =
        interp.get_property_value(module, &value, &Value::string("timeZone"), &value)?;
    let time_zone = temporal_time_zone_from_value(&time_zone_value)?;
    let year = temporal_integer_field(interp, module, &value, "year")?;

    let options = if options.is_undefined() {
        Value::object(js_runtime::object::ObjectData::new_handle())
    } else {
        options
    };
    let (disambiguation, offset_option, overflow) =
        temporal_zoned_options(interp, module, options)?;
    let calendar_fields = temporal_rs::fields::CalendarFields::new()
        .with_optional_year(year)
        .with_optional_month(month)
        .with_optional_month_code(month_code)
        .with_optional_day(day);
    let time = temporal_rs::partial::PartialTime::new()
        .with_hour(hour)
        .with_minute(minute)
        .with_second(second)
        .with_millisecond(millisecond)
        .with_microsecond(microsecond)
        .with_nanosecond(nanosecond);
    let mut partial = temporal_rs::partial::PartialZonedDateTime::new();
    partial.calendar = calendar;
    partial = partial
        .with_calendar_fields(calendar_fields)
        .with_time(time)
        .with_timezone(Some(time_zone));
    if let Some(offset) = offset {
        partial = partial.with_offset(offset);
    }
    temporal_rs::ZonedDateTime::from_partial_with_provider(
        partial,
        Some(overflow),
        Some(disambiguation),
        Some(offset_option),
        &*temporal_rs::provider::COMPILED_TZ_PROVIDER,
    )
    .map_err(|error| InterpError::Throw(temporal_error_value(error)))
}

fn temporal_zoned_date_time_getter(this: &Value, native: u16) -> Result<Value, InterpError> {
    use id::*;
    let zoned = temporal_zoned_date_time_value(this)?;
    let int = |value: i64| {
        i32::try_from(value)
            .map(Value::integer)
            .unwrap_or_else(|_| Value::number(value as f64))
    };
    Ok(match native {
        TEMPORAL_ZONED_DATE_TIME_EPOCH_MILLISECONDS => int(zoned.epoch_milliseconds()),
        TEMPORAL_ZONED_DATE_TIME_EPOCH_NANOSECONDS => Value::bigint(js_runtime::value::JsBigInt(
            zoned.epoch_nanoseconds().as_i128().to_string(),
        )),
        TEMPORAL_ZONED_DATE_TIME_TIME_ZONE_ID => Value::string(
            zoned
                .time_zone()
                .identifier_with_provider(&*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        ),
        TEMPORAL_ZONED_DATE_TIME_CALENDAR_ID => Value::string(zoned.calendar().identifier()),
        TEMPORAL_ZONED_DATE_TIME_YEAR => Value::integer(zoned.year()),
        TEMPORAL_ZONED_DATE_TIME_MONTH => Value::integer(i32::from(zoned.month())),
        TEMPORAL_ZONED_DATE_TIME_MONTH_CODE => Value::string(zoned.month_code().as_str()),
        TEMPORAL_ZONED_DATE_TIME_DAY => Value::integer(i32::from(zoned.day())),
        TEMPORAL_ZONED_DATE_TIME_HOUR => Value::integer(i32::from(zoned.hour())),
        TEMPORAL_ZONED_DATE_TIME_MINUTE => Value::integer(i32::from(zoned.minute())),
        TEMPORAL_ZONED_DATE_TIME_SECOND => Value::integer(i32::from(zoned.second())),
        TEMPORAL_ZONED_DATE_TIME_MILLISECOND => Value::integer(i32::from(zoned.millisecond())),
        TEMPORAL_ZONED_DATE_TIME_MICROSECOND => Value::integer(i32::from(zoned.microsecond())),
        TEMPORAL_ZONED_DATE_TIME_NANOSECOND => Value::integer(i32::from(zoned.nanosecond())),
        TEMPORAL_ZONED_DATE_TIME_OFFSET => Value::string(zoned.offset()),
        TEMPORAL_ZONED_DATE_TIME_OFFSET_NANOSECONDS => int(zoned.offset_nanoseconds()),
        TEMPORAL_ZONED_DATE_TIME_DAY_OF_WEEK => Value::integer(i32::from(zoned.day_of_week())),
        TEMPORAL_ZONED_DATE_TIME_DAY_OF_YEAR => Value::integer(i32::from(zoned.day_of_year())),
        TEMPORAL_ZONED_DATE_TIME_WEEK_OF_YEAR => zoned
            .week_of_year()
            .map_or_else(Value::undefined, |value| Value::integer(i32::from(value))),
        TEMPORAL_ZONED_DATE_TIME_YEAR_OF_WEEK => zoned
            .year_of_week()
            .map_or_else(Value::undefined, Value::integer),
        TEMPORAL_ZONED_DATE_TIME_DAYS_IN_WEEK => Value::integer(i32::from(zoned.days_in_week())),
        TEMPORAL_ZONED_DATE_TIME_DAYS_IN_MONTH => Value::integer(i32::from(zoned.days_in_month())),
        TEMPORAL_ZONED_DATE_TIME_DAYS_IN_YEAR => Value::integer(i32::from(zoned.days_in_year())),
        TEMPORAL_ZONED_DATE_TIME_MONTHS_IN_YEAR => {
            Value::integer(i32::from(zoned.months_in_year()))
        }
        TEMPORAL_ZONED_DATE_TIME_IN_LEAP_YEAR => Value::boolean(zoned.in_leap_year()),
        TEMPORAL_ZONED_DATE_TIME_HOURS_IN_DAY => Value::number(
            zoned
                .hours_in_day_with_provider(&*temporal_rs::provider::COMPILED_TZ_PROVIDER)
                .map_err(|error| InterpError::Throw(temporal_error_value(error)))?,
        ),
        TEMPORAL_ZONED_DATE_TIME_ERA => zoned
            .era()
            .map_or_else(Value::undefined, |value| Value::string(value.to_string())),
        TEMPORAL_ZONED_DATE_TIME_ERA_YEAR => zoned
            .era_year()
            .map_or_else(Value::undefined, Value::integer),
        _ => unreachable!("unknown Temporal.ZonedDateTime getter"),
    })
}

fn typed_array_subarray(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray.prototype.subarray called on incompatible receiver",
            ))
        })?;
    if view.storage.borrow().detached {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray buffer is detached",
        )));
    }
    let length = view.current_length().unwrap_or(0);
    let begin = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?,
        length,
    );
    let end = match args.get(1) {
        Some(value) if !value.is_undefined() => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        _ => length,
    };
    let new_length = end.saturating_sub(begin);
    let byte_offset = view
        .byte_offset
        .checked_add(begin.saturating_mul(view.kind.bytes_per_element()))
        .ok_or_else(|| InterpError::Throw(range_error_value("TypedArray offset overflow")))?;
    let buffer = Value::object(view.viewed_buffer.clone());
    let mut constructor_args = vec![buffer.clone(), Value::number(byte_offset as f64)];
    if view.fixed_length.is_some() || args.get(1).is_some_and(|value| !value.is_undefined()) {
        constructor_args.push(array_length_value(new_length));
    }
    let target = if let Some(constructor) = typed_array_species_constructor(interp, module, this)? {
        interp.construct_value(module, constructor.clone(), constructor_args, constructor)?
    } else {
        typed_array_from_buffer(
            interp,
            module,
            view.kind,
            &constructor_args,
            buffer,
            view.viewed_buffer.clone(),
        )?
    };
    let (target, result_view) = validate_typed_array_create(target, 0, false)?;
    if result_view.kind.is_bigint() != view.kind.is_bigint() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray species has a different content type",
        )));
    }
    Ok(NativeResult::Value(target))
}

fn typed_array_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray.prototype.slice called on incompatible receiver",
            ))
        })?;
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    let start = match args.first() {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    let first = relative_index(start, length);
    let end = match args.get(1) {
        None => length,
        Some(value) if value.is_undefined() => length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
    };
    let count = end.saturating_sub(first);
    let (target, target_view) = typed_array_species_create(interp, module, this, view.kind, count)?;
    if count == 0 {
        return Ok(NativeResult::Value(target));
    }
    let current_length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "source TypedArray became detached or out of bounds",
        ))
    })?;
    let copy_count = end.min(current_length).saturating_sub(first);
    if view.kind == target_view.kind {
        let element_size = view.kind.bytes_per_element();
        let source_start = view
            .byte_offset
            .checked_add(first.saturating_mul(element_size))
            .ok_or_else(|| InterpError::Internal("TypedArray slice source overflowed".into()))?;
        let target_start = target_view.byte_offset;
        let byte_count = copy_count.checked_mul(element_size).ok_or_else(|| {
            InterpError::Internal("TypedArray slice byte count overflowed".into())
        })?;
        // Copy in ascending byte order. When species returns a view over the
        // source buffer, each write is therefore observable by the next read,
        // as required by the byte-copy branch of %TypedArray%.prototype.slice.
        for offset in 0..byte_count {
            let byte = view.storage.borrow().bytes[source_start + offset];
            target_view.storage.borrow_mut().bytes[target_start + offset] = byte;
        }
    } else {
        for offset in 0..copy_count {
            let value = view.get(first + offset).unwrap_or_else(Value::undefined);
            store_typed_array_element(interp, module, &target_view, offset, value)?;
        }
    }
    Ok(NativeResult::Value(target))
}

fn typed_array_species_create(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &Value,
    default_kind: TypedArrayKind,
    length: usize,
) -> Result<(Value, TypedArrayData), InterpError> {
    let default_create = |interp: &mut Interpreter| {
        typed_array_from_values(interp, module, default_kind, length, Vec::new())
            .and_then(|target| validate_typed_array_create(target, length, true))
    };
    let Some(constructor) = typed_array_species_constructor(interp, module, source)? else {
        return default_create(interp);
    };
    let target = interp.construct_value(
        module,
        constructor.clone(),
        vec![array_length_value(length)],
        constructor,
    )?;
    let (target, view) = validate_typed_array_create(target, length, true)?;
    if view.kind.is_bigint() != default_kind.is_bigint() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray species has a different content type",
        )));
    }
    Ok((target, view))
}

fn typed_array_species_constructor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &Value,
) -> Result<Option<Value>, InterpError> {
    let mut constructor =
        interp.get_property_value(module, source, &Value::string("constructor"), source)?;
    if constructor.is_undefined() {
        return Ok(None);
    }
    if !constructor.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray constructor property is not an object",
        )));
    }
    constructor = interp.get_property_value(
        module,
        &constructor,
        &Value::symbol(js_runtime::value::JsSymbol::species()),
        &constructor,
    )?;
    if constructor.is_null() || constructor.is_undefined() {
        return Ok(None);
    }
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray species is not a constructor",
        )));
    }
    Ok(Some(constructor))
}

fn typed_array_set(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray.prototype.set called on incompatible receiver",
            ))
        })?;
    if target.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let initial_target_length = target
        .current_length()
        .ok_or_else(|| InterpError::Throw(type_error_value("TypedArray is out of bounds")))?;
    let offset_number = to_integer_or_infinity(
        interp,
        module,
        args.get(1).cloned().unwrap_or_else(Value::undefined),
    )?;
    if offset_number < 0.0 || !offset_number.is_finite() || offset_number > usize::MAX as f64 {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray set offset is outside the valid range",
        )));
    }
    let offset = offset_number as usize;
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    if source.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray set source cannot be null or undefined",
        )));
    }

    let typed_source = crate::interp::obj_as_object(&source)
        .and_then(|object| object.borrow().typed_array.clone());
    if let Some(source_view) = typed_source {
        let source_length = source_view.current_length().ok_or_else(|| {
            InterpError::Throw(type_error_value("source TypedArray is out of bounds"))
        })?;
        if source_view.kind.is_bigint() != target.kind.is_bigint() {
            return Err(InterpError::Throw(type_error_value(
                "TypedArray source and target have different numeric domains",
            )));
        }
        if offset
            .checked_add(source_length)
            .is_none_or(|end| end > initial_target_length)
        {
            return Err(InterpError::Throw(range_error_value(
                "TypedArray source does not fit in target",
            )));
        }
        // Snapshot first: overlapping views, including differently-sized views
        // over the same store, must not observe writes from earlier iterations.
        let values = (0..source_length)
            .map(|index| {
                source_view.get(index).ok_or_else(|| {
                    InterpError::Throw(type_error_value("source TypedArray became out of bounds"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (index, value) in values.into_iter().enumerate() {
            let numeric = coerce_typed_array_element(interp, module, target.kind, value)?;
            let _ = write_typed_array_element(&target, offset + index, &numeric);
        }
        return Ok(NativeResult::Value(Value::undefined()));
    }

    let length_value =
        interp.get_property_value(module, &source, &Value::string("length"), &source)?;
    let source_length = interp.to_length_value(module, length_value)?;
    if offset
        .checked_add(source_length)
        .is_none_or(|end| end > initial_target_length)
    {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray source does not fit in target",
        )));
    }
    for index in 0..source_length {
        let value = interp.get_property_value(
            module,
            &source,
            &Value::string(index.to_string()),
            &source,
        )?;
        let numeric = coerce_typed_array_element(interp, module, target.kind, value)?;
        let _ = write_typed_array_element(&target, offset + index, &numeric);
    }
    Ok(NativeResult::Value(Value::undefined()))
}

fn validate_typed_array_create(
    target: Value,
    length: usize,
    writable: bool,
) -> Result<(Value, TypedArrayData), InterpError> {
    let view = crate::interp::obj_as_object(&target)
        .and_then(|object| object.borrow().typed_array.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray constructor did not return a TypedArray",
            ))
        })?;
    if writable && view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray constructor returned an immutable destination",
        )));
    }
    let actual_length = view
        .current_length()
        .ok_or_else(|| InterpError::Throw(type_error_value("TypedArray is out of bounds")))?;
    if actual_length < length {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray constructor returned an instance that is too small",
        )));
    }
    Ok((target, view))
}

fn typed_array_from(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    constructor: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.from receiver is not a constructor",
        )));
    }
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    if source.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.from source cannot be null or undefined",
        )));
    }
    let map = args.get(1).filter(|value| !value.is_undefined()).cloned();
    if map.as_ref().is_some_and(|value| !value.is_function()) {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.from mapfn is not callable",
        )));
    }
    let this_arg = args.get(2).cloned().unwrap_or_else(Value::undefined);

    if let Some(values) = interp.iterable_to_list_if_present(module, source.clone())? {
        let target = interp.construct_value(
            module,
            constructor.clone(),
            vec![Value::number(values.len() as f64)],
            constructor.clone(),
        )?;
        let (target, view) = validate_typed_array_create(target, values.len(), true)?;
        for (index, value) in values.into_iter().enumerate() {
            let value = if let Some(map) = &map {
                interp.call_value(
                    module,
                    map.clone(),
                    vec![value, Value::number(index as f64)],
                    this_arg.clone(),
                )?
            } else {
                value
            };
            set_typed_array_element(interp, module, &view, index, value)?;
        }
        return Ok(NativeResult::Value(target));
    }

    let length_value =
        interp.get_property_value(module, &source, &Value::string("length"), &source)?;
    let length = interp.to_length_value(module, length_value)?;
    let target = interp.construct_value(
        module,
        constructor.clone(),
        vec![Value::number(length as f64)],
        constructor.clone(),
    )?;
    let (target, view) = validate_typed_array_create(target, length, true)?;
    for index in 0..length {
        let value = interp.get_property_value(
            module,
            &source,
            &Value::string(index.to_string()),
            &source,
        )?;
        let value = if let Some(map) = &map {
            interp.call_value(
                module,
                map.clone(),
                vec![value, Value::number(index as f64)],
                this_arg.clone(),
            )?
        } else {
            value
        };
        set_typed_array_element(interp, module, &view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

fn typed_array_of(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    constructor: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.of receiver is not a constructor",
        )));
    }
    let target = interp.construct_value(
        module,
        constructor.clone(),
        vec![Value::number(args.len() as f64)],
        constructor.clone(),
    )?;
    typed_array_of_finish(interp, module, target, args)
}

fn typed_array_of_finish(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (target, view) = validate_typed_array_create(target, args.len(), true)?;
    for (index, value) in args.iter().cloned().enumerate() {
        set_typed_array_element(interp, module, &view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

fn array_from(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    if source.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "Array.from requires an array-like or iterable value",
        )));
    }
    let map = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mapping = if map.is_undefined() {
        None
    } else {
        if !interp.is_callable_value(&map)? {
            return Err(InterpError::Throw(type_error_value(
                "Array.from map function is not callable",
            )));
        }
        Some((
            map.clone(),
            args.get(2).cloned().unwrap_or_else(Value::undefined),
        ))
    };
    let iterable_values =
        interp.iterable_to_mapped_list_if_present(module, source.clone(), mapping.clone())?;
    let mapped_during_iteration = iterable_values.is_some();
    let mut values = match iterable_values {
        Some(values) => values,
        None => interp.create_list_from_array_like(module, source)?,
    };
    if let Some((map, this_arg)) = mapping {
        // The iterable path maps while advancing. Array-like sources map here.
        if !mapped_during_iteration {
            for (index, value) in values.iter_mut().enumerate() {
                *value = interp.call_value(
                    module,
                    map.clone(),
                    vec![value.clone(), Value::number(index as f64)],
                    this_arg.clone(),
                )?;
            }
        }
    }
    Ok(NativeResult::Value(make_array(
        values,
        interp.array_prototype(),
    )))
}

fn array_buffer_storage(this: &Value) -> Result<js_runtime::object::ArrayBufferStore, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().array_buffer.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "ArrayBuffer accessor receiver has no ArrayBuffer internal slots",
            ))
        })
}

fn array_buffer_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    let storage = storage.borrow();
    if storage.shared {
        return Err(InterpError::Throw(type_error_value(
            "ArrayBuffer accessor receiver is a SharedArrayBuffer",
        )));
    }
    let value = match slot {
        "byteLength" => Value::number(if storage.detached {
            0.0
        } else {
            storage.bytes.len() as f64
        }),
        "maxByteLength" => Value::number(if storage.detached {
            0.0
        } else {
            storage.max_byte_length.unwrap_or(storage.bytes.len()) as f64
        }),
        "resizable" => Value::boolean(storage.max_byte_length.is_some()),
        "immutable" => Value::boolean(storage.immutable),
        "detached" => Value::boolean(storage.detached),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

fn array_buffer_resize(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    {
        let data = storage.borrow();
        if data.shared || data.immutable || data.max_byte_length.is_none() {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer is not resizable",
            )));
        }
    }
    let new_length = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let data = storage.borrow();
    if data.detached {
        return Err(InterpError::Throw(type_error_value(
            "cannot resize a detached ArrayBuffer",
        )));
    }
    let max_byte_length = data.max_byte_length.unwrap();
    drop(data);
    if new_length > max_byte_length {
        return Err(InterpError::Throw(range_error_value(
            "new ArrayBuffer length exceeds maxByteLength",
        )));
    }
    let mut data = storage.borrow_mut();
    if new_length > data.bytes.len() {
        let additional = new_length - data.bytes.len();
        data.bytes
            .try_reserve_exact(additional)
            .map_err(|_| InterpError::Throw(range_error_value("ArrayBuffer resize failed")))?;
    }
    data.bytes.resize(new_length, 0);
    Ok(NativeResult::Value(Value::undefined()))
}

fn shared_array_buffer_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    let storage = storage.borrow();
    if !storage.shared {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer accessor receiver is not shared",
        )));
    }
    let value = match slot {
        "byteLength" => Value::number(storage.bytes.len() as f64),
        "maxByteLength" => {
            Value::number(storage.max_byte_length.unwrap_or(storage.bytes.len()) as f64)
        }
        "growable" => Value::boolean(storage.max_byte_length.is_some()),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

fn shared_array_buffer_grow(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    {
        let data = storage.borrow();
        if !data.shared || data.max_byte_length.is_none() {
            return Err(InterpError::Throw(type_error_value(
                "SharedArrayBuffer is not growable",
            )));
        }
    }
    let new_length = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let data = storage.borrow();
    let current_length = data.bytes.len();
    let max_byte_length = data.max_byte_length.unwrap();
    drop(data);
    if new_length < current_length || new_length > max_byte_length {
        return Err(InterpError::Throw(range_error_value(
            "new SharedArrayBuffer length is outside the growable range",
        )));
    }
    let mut data = storage.borrow_mut();
    if new_length > data.bytes.len() {
        let additional = new_length - data.bytes.len();
        data.bytes
            .try_reserve_exact(additional)
            .map_err(|_| InterpError::Throw(range_error_value("SharedArrayBuffer grow failed")))?;
        data.bytes.resize(new_length, 0);
    }
    Ok(NativeResult::Value(Value::undefined()))
}

fn to_integer_or_infinity(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    Ok(if number.is_nan() || number == 0.0 {
        0.0
    } else {
        number.trunc()
    })
}

fn relative_index(index: f64, length: usize) -> usize {
    if index == f64::NEG_INFINITY {
        return 0;
    }
    if index < 0.0 {
        return (length as f64 + index).max(0.0) as usize;
    }
    if index == f64::INFINITY {
        length
    } else {
        index.min(length as f64) as usize
    }
}

fn array_index_value(index: usize) -> Value {
    Value::string(index.to_string())
}

fn array_length_value(length: usize) -> Value {
    if length <= i32::MAX as usize {
        Value::integer(length as i32)
    } else {
        Value::number(length as f64)
    }
}

fn set_property_or_throw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    key: &Value,
    value: Value,
) -> Result<(), InterpError> {
    if interp.set_property_value(module, object, key, value, object)? {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "Array.prototype.splice could not set a property",
        )))
    }
}

fn create_index_data_property_or_throw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    index: usize,
    value: Value,
) -> Result<(), InterpError> {
    interp.create_data_property(
        module,
        object,
        &PropertyKey::String(index.to_string()),
        value,
    )
}

fn delete_property_or_throw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    key: &Value,
) -> Result<(), InterpError> {
    if interp.delete_property_value(module, object, key)? {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "Array.prototype.splice could not delete a property",
        )))
    }
}

fn array_create_with_length(interp: &Interpreter, length: usize) -> Result<Value, InterpError> {
    if length > u32::MAX as usize {
        return Err(InterpError::Throw(range_error_value(
            "Array length exceeds 2^32 - 1",
        )));
    }
    let array = make_array(Vec::new(), interp.array_prototype());
    let _ = crate::interp::set_property_checked(
        &array,
        &Value::string("length"),
        array_length_value(length),
    );
    Ok(array)
}

fn array_species_create(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    original: &Value,
    length: usize,
) -> Result<Value, InterpError> {
    let is_array = interp.is_array_value(original)?;
    if !is_array {
        return array_create_with_length(interp, length);
    }

    let mut constructor =
        interp.get_property_value(module, original, &Value::string("constructor"), original)?;
    if interp.is_foreign_intrinsic_array_constructor(&constructor)? {
        constructor = Value::undefined();
    }
    if constructor.is_object() {
        constructor = interp.get_property_value(
            module,
            &constructor,
            &Value::symbol(js_runtime::value::JsSymbol::species()),
            &constructor,
        )?;
        if constructor.is_null() {
            constructor = Value::undefined();
        }
    }
    if constructor.is_undefined() {
        return array_create_with_length(interp, length);
    }
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "Array species is not a constructor",
        )));
    }
    interp.construct_value(
        module,
        constructor.clone(),
        vec![array_length_value(length)],
        constructor,
    )
}

fn array_proto_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.slice called on null or undefined",
        )));
    }
    let length_value = interp.get_property_value(module, this, &Value::string("length"), this)?;
    let length = interp.to_length_value(module, length_value)?;
    let start = match args.first() {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    let first = relative_index(start, length);
    let end = match args.get(1) {
        None => length,
        Some(value) if value.is_undefined() => length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
    };
    let count = end.saturating_sub(first);
    let result = array_species_create(interp, module, this, count)?;
    for offset in 0..count {
        let from = array_index_value(first + offset);
        if interp.has_property_value(module, this, &from)? {
            let value = interp.get_property_value(module, this, &from, this)?;
            create_index_data_property_or_throw(interp, module, &result, offset, value)?;
        }
    }
    set_property_or_throw(
        interp,
        module,
        &result,
        &Value::string("length"),
        array_length_value(count),
    )?;
    Ok(NativeResult::Value(result))
}

/// ECMA-262 Array.prototype.splice. The movement phase deliberately goes
/// through observable HasProperty/Get/Set/Delete operations: sparse arrays and
/// generic array-like receivers retain holes, and inherited accessors keep the
/// specified left-to-right/right-to-left order.
fn array_proto_splice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.splice called on null or undefined",
        )));
    }
    let length_value = interp.get_property_value(module, this, &Value::string("length"), this)?;
    let length = interp.to_length_value(module, length_value)?;

    let start = match args.first() {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    let actual_start = relative_index(start, length);
    let insert_count = args.len().saturating_sub(2);
    let actual_delete_count = match args.len() {
        0 => 0,
        1 => length - actual_start,
        _ => {
            let requested = to_integer_or_infinity(interp, module, args[1].clone())?;
            if requested <= 0.0 || requested.is_nan() {
                0
            } else if requested == f64::INFINITY {
                length - actual_start
            } else {
                (requested as usize).min(length - actual_start)
            }
        }
    };
    let new_length = length
        .checked_sub(actual_delete_count)
        .and_then(|value| value.checked_add(insert_count))
        .filter(|value| *value <= 9_007_199_254_740_991usize.min(usize::MAX))
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Array.prototype.splice result exceeds the maximum safe length",
            ))
        })?;
    let removed = array_species_create(interp, module, this, actual_delete_count)?;
    for index in 0..actual_delete_count {
        let from = array_index_value(actual_start + index);
        if interp.has_property_value(module, this, &from)? {
            let value = interp.get_property_value(module, this, &from, this)?;
            create_index_data_property_or_throw(interp, module, &removed, index, value)?;
        }
    }
    set_property_or_throw(
        interp,
        module,
        &removed,
        &Value::string("length"),
        array_length_value(actual_delete_count),
    )?;

    if insert_count < actual_delete_count {
        for index in actual_start..(length - actual_delete_count) {
            let from = array_index_value(index + actual_delete_count);
            let to = array_index_value(index + insert_count);
            if interp.has_property_value(module, this, &from)? {
                let value = interp.get_property_value(module, this, &from, this)?;
                set_property_or_throw(interp, module, this, &to, value)?;
            } else {
                delete_property_or_throw(interp, module, this, &to)?;
            }
        }
        for index in (new_length..length).rev() {
            delete_property_or_throw(interp, module, this, &array_index_value(index))?;
        }
    } else if insert_count > actual_delete_count {
        for index in (actual_start..(length - actual_delete_count)).rev() {
            let from = array_index_value(index + actual_delete_count);
            let to = array_index_value(index + insert_count);
            if interp.has_property_value(module, this, &from)? {
                let value = interp.get_property_value(module, this, &from, this)?;
                set_property_or_throw(interp, module, this, &to, value)?;
            } else {
                delete_property_or_throw(interp, module, this, &to)?;
            }
        }
    }

    for (offset, item) in args.iter().skip(2).enumerate() {
        set_property_or_throw(
            interp,
            module,
            this,
            &array_index_value(actual_start + offset),
            item.clone(),
        )?;
    }
    set_property_or_throw(
        interp,
        module,
        this,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(removed))
}

fn nonshared_array_buffer_storage(
    this: &Value,
) -> Result<js_runtime::object::ArrayBufferStore, InterpError> {
    let storage = array_buffer_storage(this)?;
    {
        let data = storage.borrow();
        if data.shared {
            return Err(InterpError::Throw(type_error_value(
                "operation requires an ArrayBuffer, not a SharedArrayBuffer",
            )));
        }
    }
    Ok(storage)
}

fn validate_transfer_source(
    storage: &js_runtime::object::ArrayBufferStore,
) -> Result<(), InterpError> {
    let data = storage.borrow();
    if data.detached {
        return Err(InterpError::Throw(type_error_value(
            "operation requires a non-detached ArrayBuffer",
        )));
    }
    if data.immutable {
        return Err(InterpError::Throw(type_error_value(
            "operation requires a mutable ArrayBuffer",
        )));
    }
    Ok(())
}

fn array_buffer_transfer_length(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &js_runtime::object::ArrayBufferStore,
    args: &[Value],
) -> Result<usize, InterpError> {
    match args.first() {
        None => Ok(source.borrow().bytes.len()),
        Some(value) if value.is_undefined() => Ok(source.borrow().bytes.len()),
        Some(value) => interp.to_index_value(module, value.clone()),
    }
}

fn array_buffer_transfer_to_immutable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = nonshared_array_buffer_storage(this)?;
    let new_length = array_buffer_transfer_length(interp, module, &source, args)?;
    validate_transfer_source(&source)?;
    let (target, target_storage) = array_buffer_object(
        new_length,
        None,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    {
        let source_data = source.borrow();
        let count = source_data.bytes.len().min(new_length);
        target_storage.borrow_mut().bytes[..count].copy_from_slice(&source_data.bytes[..count]);
    }
    target_storage.borrow_mut().immutable = true;
    {
        let mut source = source.borrow_mut();
        source.bytes.clear();
        source.detached = true;
        source.max_byte_length = None;
    }
    Ok(NativeResult::Value(target))
}

fn array_buffer_transfer(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    preserve_resizability: bool,
) -> Result<NativeResult, InterpError> {
    let source = nonshared_array_buffer_storage(this)?;
    let new_length = array_buffer_transfer_length(interp, module, &source, args)?;
    validate_transfer_source(&source)?;
    let target_max_byte_length = if preserve_resizability {
        source.borrow().max_byte_length
    } else {
        None
    };
    if target_max_byte_length.is_some_and(|max| new_length > max) {
        return Err(InterpError::Throw(range_error_value(
            "new ArrayBuffer length exceeds maxByteLength",
        )));
    }
    let (target, target_storage) = array_buffer_object(
        new_length,
        target_max_byte_length,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    {
        let source_data = source.borrow();
        let count = source_data.bytes.len().min(new_length);
        target_storage.borrow_mut().bytes[..count].copy_from_slice(&source_data.bytes[..count]);
    }
    {
        let mut source_data = source.borrow_mut();
        source_data.bytes.clear();
        source_data.detached = true;
        source_data.max_byte_length = None;
    }
    Ok(NativeResult::Value(target))
}

fn array_buffer_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = nonshared_array_buffer_storage(this)?;
    let source_length = {
        let data = source.borrow();
        if data.detached {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer.prototype.slice receiver is detached",
            )));
        }
        data.bytes.len()
    };
    let first = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?,
        source_length,
    );
    let final_index = match args.get(1) {
        None => source_length,
        Some(value) if value.is_undefined() => source_length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            source_length,
        ),
    };
    let new_length = final_index.saturating_sub(first);

    let constructor =
        interp.get_property_value(module, this, &Value::string("constructor"), this)?;
    let species = if constructor.is_undefined() {
        Value::undefined()
    } else {
        if !constructor.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer constructor property is not an object",
            )));
        }
        interp.get_property_value(
            module,
            &constructor,
            &Value::symbol(js_runtime::value::JsSymbol::species()),
            &constructor,
        )?
    };
    let target = if species.is_undefined() || species.is_null() {
        array_buffer_object(
            new_length,
            None,
            interp.array_buffer_prototype(),
            false,
            false,
        )?
        .0
    } else {
        interp.construct_value(
            module,
            species.clone(),
            vec![Value::number(new_length as f64)],
            species,
        )?
    };
    let target_storage = array_buffer_storage(&target)?;
    {
        let target_data = target_storage.borrow();
        if target_data.shared
            || target_data.detached
            || target_data.immutable
            || target_data.bytes.len() < new_length
        {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer species returned an invalid buffer",
            )));
        }
    }
    if Rc::ptr_eq(&source, &target_storage) {
        return Err(InterpError::Throw(type_error_value(
            "ArrayBuffer species returned the source buffer",
        )));
    }
    let bytes = {
        let source_data = source.borrow();
        if source_data.detached {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer was detached during species construction",
            )));
        }
        if source_data.bytes.len() < final_index {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer shrank during species construction",
            )));
        }
        source_data.bytes[first..first + new_length].to_vec()
    };
    target_storage.borrow_mut().bytes[..new_length].copy_from_slice(&bytes);
    Ok(NativeResult::Value(target))
}

fn array_buffer_slice_to_immutable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = array_buffer_storage(this)?;
    let source_length = {
        let data = source.borrow();
        if data.shared {
            return Err(InterpError::Throw(type_error_value(
                "sliceToImmutable receiver is a SharedArrayBuffer",
            )));
        }
        if data.detached {
            return Err(InterpError::Throw(type_error_value(
                "sliceToImmutable receiver is detached",
            )));
        }
        data.bytes.len()
    };
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let first = relative_index(start, source_length);
    let final_index = match args.get(1) {
        None => source_length,
        Some(value) if value.is_undefined() => source_length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            source_length,
        ),
    };
    let new_length = final_index.saturating_sub(first);
    let bytes = {
        let data = source.borrow();
        if data.detached {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer was detached while resolving slice bounds",
            )));
        }
        if data.bytes.len() < final_index {
            return Err(InterpError::Throw(range_error_value(
                "ArrayBuffer shrank below the resolved slice bound",
            )));
        }
        data.bytes[first..first + new_length].to_vec()
    };
    let (target, target_storage) = array_buffer_object(
        new_length,
        None,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    target_storage.borrow_mut().bytes.copy_from_slice(&bytes);
    target_storage.borrow_mut().immutable = true;
    Ok(NativeResult::Value(target))
}

fn shared_array_buffer_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = array_buffer_storage(this)?;
    if !source.borrow().shared {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer.prototype.slice receiver is not shared",
        )));
    }
    let source_length = source.borrow().bytes.len();
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let first = relative_index(start, source_length);
    let end = match args.get(1) {
        None => source_length,
        Some(value) if value.is_undefined() => source_length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            source_length,
        ),
    };
    let new_length = end.saturating_sub(first);

    let constructor =
        interp.get_property_value(module, this, &Value::string("constructor"), this)?;
    let species = if constructor.is_undefined() {
        Value::undefined()
    } else {
        if !constructor.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "SharedArrayBuffer constructor property is not an object",
            )));
        }
        interp.get_property_value(
            module,
            &constructor,
            &Value::symbol(js_runtime::value::JsSymbol::species()),
            &constructor,
        )?
    };
    let target = if species.is_undefined() || species.is_null() {
        array_buffer_object(
            new_length,
            None,
            interp.shared_array_buffer_prototype(),
            true,
            false,
        )?
        .0
    } else {
        interp.construct_value(
            module,
            species.clone(),
            vec![Value::number(new_length as f64)],
            species,
        )?
    };
    let target_storage = array_buffer_storage(&target)?;
    if !target_storage.borrow().shared {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer species did not create a shared buffer",
        )));
    }
    let same_buffer = match (
        crate::interp::obj_as_object(this),
        crate::interp::obj_as_object(&target),
    ) {
        (Some(source), Some(target)) => Rc::ptr_eq(source, target),
        _ => false,
    };
    if same_buffer || target_storage.borrow().bytes.len() < new_length {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer species returned an invalid buffer",
        )));
    }
    let bytes = source.borrow().bytes[first..first + new_length].to_vec();
    target_storage.borrow_mut().bytes[..new_length].copy_from_slice(&bytes);
    Ok(NativeResult::Value(target))
}

const MAX_ARRAY_BUFFER_BYTES: usize = 1 << 28;

fn array_buffer_object(
    byte_length: usize,
    max_byte_length: Option<usize>,
    prototype: Option<Value>,
    shared: bool,
    defer_host_limit: bool,
) -> Result<(Value, js_runtime::object::ArrayBufferStore), InterpError> {
    let exceeds_host_limit = byte_length > MAX_ARRAY_BUFFER_BYTES
        || max_byte_length.is_some_and(|max| max > MAX_ARRAY_BUFFER_BYTES);
    if exceeds_host_limit && !defer_host_limit {
        return Err(InterpError::Throw(range_error_value(
            "ArrayBuffer allocation exceeds the host limit",
        )));
    }
    let mut bytes = Vec::new();
    if !exceeds_host_limit {
        bytes
            .try_reserve_exact(byte_length)
            .map_err(|_| InterpError::Throw(range_error_value("ArrayBuffer allocation failed")))?;
        bytes.resize(byte_length, 0);
    }
    let storage = Rc::new(RefCell::new(ArrayBufferData {
        bytes,
        detached: false,
        immutable: false,
        shared,
        pending_allocation_error: exceeds_host_limit,
        max_byte_length,
    }));
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = if shared {
            "SharedArrayBuffer"
        } else {
            "ArrayBuffer"
        };
        data.proto = prototype;
        data.array_buffer = Some(storage.clone());
    }
    Ok((Value::object(object), storage))
}

fn data_view_data(this: &Value) -> Result<js_runtime::object::DataViewData, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().data_view.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "DataView receiver has no DataView internal slots",
            ))
        })
}

fn data_view_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let view = data_view_data(this)?;
    let value = match slot {
        "buffer" => Value::object(view.viewed_buffer),
        "byteLength" => Value::number(view.current_byte_length().ok_or_else(|| {
            InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
        })? as f64),
        "byteOffset" => {
            view.current_byte_length().ok_or_else(|| {
                InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
            })?;
            Value::number(view.byte_offset as f64)
        }
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

#[derive(Clone, Copy, Debug)]
enum DataViewElement {
    Int8,
    Uint8,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl DataViewElement {
    fn byte_length(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    fn is_bigint(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }
}

fn data_view_element_from_native(native: u16) -> Option<(DataViewElement, bool)> {
    use id::*;
    Some(match native {
        DATA_VIEW_PROTO_GET_INT8 => (DataViewElement::Int8, false),
        DATA_VIEW_PROTO_GET_UINT8 => (DataViewElement::Uint8, false),
        DATA_VIEW_PROTO_GET_INT16 => (DataViewElement::Int16, false),
        DATA_VIEW_PROTO_GET_UINT16 => (DataViewElement::Uint16, false),
        DATA_VIEW_PROTO_GET_INT32 => (DataViewElement::Int32, false),
        DATA_VIEW_PROTO_GET_UINT32 => (DataViewElement::Uint32, false),
        DATA_VIEW_PROTO_GET_FLOAT16 => (DataViewElement::Float16, false),
        DATA_VIEW_PROTO_GET_FLOAT32 => (DataViewElement::Float32, false),
        DATA_VIEW_PROTO_GET_FLOAT64 => (DataViewElement::Float64, false),
        DATA_VIEW_PROTO_GET_BIGINT64 => (DataViewElement::BigInt64, false),
        DATA_VIEW_PROTO_GET_BIGUINT64 => (DataViewElement::BigUint64, false),
        DATA_VIEW_PROTO_SET_INT8 => (DataViewElement::Int8, true),
        DATA_VIEW_PROTO_SET_UINT8 => (DataViewElement::Uint8, true),
        DATA_VIEW_PROTO_SET_INT16 => (DataViewElement::Int16, true),
        DATA_VIEW_PROTO_SET_UINT16 => (DataViewElement::Uint16, true),
        DATA_VIEW_PROTO_SET_INT32 => (DataViewElement::Int32, true),
        DATA_VIEW_PROTO_SET_UINT32 => (DataViewElement::Uint32, true),
        DATA_VIEW_PROTO_SET_FLOAT16 => (DataViewElement::Float16, true),
        DATA_VIEW_PROTO_SET_FLOAT32 => (DataViewElement::Float32, true),
        DATA_VIEW_PROTO_SET_FLOAT64 => (DataViewElement::Float64, true),
        DATA_VIEW_PROTO_SET_BIGINT64 => (DataViewElement::BigInt64, true),
        DATA_VIEW_PROTO_SET_BIGUINT64 => (DataViewElement::BigUint64, true),
        _ => return None,
    })
}

fn data_view_get(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: DataViewElement,
) -> Result<NativeResult, InterpError> {
    let view = data_view_data(this)?;
    let index = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let length = view.current_byte_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
    })?;
    let size = kind.byte_length();
    if index.checked_add(size).is_none_or(|end| end > length) {
        return Err(InterpError::Throw(range_error_value(
            "DataView byte offset is outside the view",
        )));
    }
    let start = view.byte_offset + index;
    let mut bytes = view.storage.borrow().bytes[start..start + size].to_vec();
    let little_endian = args.get(1).is_some_and(is_truthy);
    if !little_endian && size > 1 {
        bytes.reverse();
    }
    Ok(NativeResult::Value(decode_data_view_value(kind, &bytes)))
}

fn data_view_set(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: DataViewElement,
) -> Result<NativeResult, InterpError> {
    let view = data_view_data(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let index = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut bytes = encode_data_view_value(interp, module, kind, value)?;

    // Value conversion is observable and may resize the backing buffer. The
    // view validity and range checks therefore happen only after conversion.
    let length = view.current_byte_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
    })?;
    let size = kind.byte_length();
    if index.checked_add(size).is_none_or(|end| end > length) {
        return Err(InterpError::Throw(range_error_value(
            "DataView byte offset is outside the view",
        )));
    }
    let little_endian = args.get(2).is_some_and(is_truthy);
    if !little_endian && size > 1 {
        bytes.reverse();
    }
    let start = view.byte_offset + index;
    view.storage.borrow_mut().bytes[start..start + size].copy_from_slice(&bytes);
    Ok(NativeResult::Value(Value::undefined()))
}

fn decode_data_view_value(kind: DataViewElement, bytes: &[u8]) -> Value {
    match kind {
        DataViewElement::Int8 => Value::integer(i8::from_le_bytes([bytes[0]]) as i32),
        DataViewElement::Uint8 => Value::integer(bytes[0] as i32),
        DataViewElement::Int16 => Value::integer(i16::from_le_bytes([bytes[0], bytes[1]]) as i32),
        DataViewElement::Uint16 => Value::integer(u16::from_le_bytes([bytes[0], bytes[1]]) as i32),
        DataViewElement::Int32 => {
            Value::integer(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        DataViewElement::Uint32 => {
            Value::number(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64)
        }
        DataViewElement::Float16 => {
            Value::number(decode_float16(u16::from_le_bytes([bytes[0], bytes[1]])))
        }
        DataViewElement::Float32 => {
            Value::number(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64)
        }
        DataViewElement::Float64 => Value::number(f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        DataViewElement::BigInt64 => Value::bigint(js_runtime::value::JsBigInt(
            i64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ])
            .to_string(),
        )),
        DataViewElement::BigUint64 => Value::bigint(js_runtime::value::JsBigInt(
            u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ])
            .to_string(),
        )),
    }
}

fn encode_data_view_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: DataViewElement,
    value: Value,
) -> Result<Vec<u8>, InterpError> {
    if kind.is_bigint() {
        let numeric = coerce_typed_array_element(interp, module, TypedArrayKind::BigInt64, value)?;
        let ValueData::BigInt(bigint) = numeric.data() else {
            unreachable!("BigInt element conversion yielded a non-BigInt")
        };
        return Ok(bigint.low_u64().to_le_bytes().to_vec());
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber yielded a non-Number"),
    };
    Ok(match kind {
        DataViewElement::Int8 | DataViewElement::Uint8 => vec![to_uint_n(number, 8) as u8],
        DataViewElement::Int16 | DataViewElement::Uint16 => {
            (to_uint_n(number, 16) as u16).to_le_bytes().to_vec()
        }
        DataViewElement::Int32 | DataViewElement::Uint32 => {
            (to_uint_n(number, 32) as u32).to_le_bytes().to_vec()
        }
        DataViewElement::Float16 => encode_float16(number).to_le_bytes().to_vec(),
        DataViewElement::Float32 => (number as f32).to_le_bytes().to_vec(),
        DataViewElement::Float64 => number.to_le_bytes().to_vec(),
        DataViewElement::BigInt64 | DataViewElement::BigUint64 => unreachable!(),
    })
}

fn to_uint_n(number: f64, bits: u32) -> u64 {
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let modulo = (1u64 << bits) as f64;
    number.trunc().rem_euclid(modulo) as u64
}

fn decode_float16(bits: u16) -> f64 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = (bits >> 10) & 0x1f;
    let fraction = bits & 0x03ff;
    match exponent {
        0 if fraction == 0 => sign * 0.0,
        0 => sign * (fraction as f64) * 2f64.powi(-24),
        0x1f if fraction == 0 => sign * f64::INFINITY,
        0x1f => f64::NAN,
        _ => sign * (1.0 + fraction as f64 / 1024.0) * 2f64.powi(exponent as i32 - 15),
    }
}

fn encode_float16(number: f64) -> u16 {
    let sign = if number.is_sign_negative() { 0x8000 } else { 0 };
    let value = number.abs();
    if value.is_nan() {
        return sign | 0x7e00;
    }
    if value.is_infinite() {
        return sign | 0x7c00;
    }
    if value == 0.0 {
        return sign;
    }
    if value < 2f64.powi(-14) {
        let fraction = (value * 2f64.powi(24)).round_ties_even() as u16;
        return sign | fraction.min(0x0400);
    }
    let mut exponent = value.log2().floor() as i32;
    if exponent > 15 {
        return sign | 0x7c00;
    }
    let mut fraction = ((value / 2f64.powi(exponent) - 1.0) * 1024.0).round_ties_even() as u16;
    if fraction == 0x0400 {
        fraction = 0;
        exponent += 1;
        if exponent > 15 {
            return sign | 0x7c00;
        }
    }
    sign | (((exponent + 15) as u16) << 10) | fraction
}

pub(crate) fn coerce_typed_array_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    value: Value,
) -> Result<Value, InterpError> {
    if kind.is_bigint() {
        let primitive =
            interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
        let bigint = match primitive.data() {
            ValueData::BigInt(value) => value.clone(),
            ValueData::Boolean(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
            ValueData::String(value) => js_runtime::value::JsBigInt::parse(value.as_str())
                .ok_or_else(|| {
                    InterpError::Throw(error_ctor(
                        &Value::undefined(),
                        &[Value::string("invalid BigInt string")],
                        "SyntaxError",
                    ))
                })?,
            _ => {
                return Err(InterpError::Throw(type_error_value(
                    "value cannot be converted to BigInt",
                )))
            }
        };
        return Ok(Value::bigint(bigint));
    }
    let numeric = interp.to_numeric(module, value)?;
    match numeric.data() {
        ValueData::Integer(_) | ValueData::Number(_) => Ok(numeric),
        ValueData::BigInt(_) => Err(InterpError::Throw(type_error_value(
            "cannot store BigInt in a numeric TypedArray",
        ))),
        _ => unreachable!("ToNumeric returns Number or BigInt"),
    }
}

pub(crate) fn write_typed_array_element(
    view: &TypedArrayData,
    index: usize,
    numeric: &Value,
) -> bool {
    if view.storage.borrow().immutable {
        return false;
    }
    match numeric.data() {
        ValueData::BigInt(bigint) => view.set_bigint(index, bigint),
        ValueData::Integer(number) => view.set_number(index, *number as f64),
        ValueData::Number(number) => view.set_number(index, *number),
        _ => false,
    }
}

pub(crate) fn store_typed_array_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    view: &TypedArrayData,
    index: usize,
    value: Value,
) -> Result<(), InterpError> {
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let numeric = coerce_typed_array_element(interp, module, view.kind, value)?;
    let stored = write_typed_array_element(view, index, &numeric);
    if stored {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "TypedArray is detached or out of bounds",
        )))
    }
}

/// Integer-indexed exotic `Set` used by `%TypedArray%.from/of`. Conversion is
/// still observable, but an index invalidated by a resize is a successful
/// no-op rather than an abrupt completion.
fn set_typed_array_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    view: &TypedArrayData,
    index: usize,
    value: Value,
) -> Result<(), InterpError> {
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let numeric = coerce_typed_array_element(interp, module, view.kind, value)?;
    let _ = write_typed_array_element(view, index, &numeric);
    Ok(())
}

fn typed_array_object(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    args: &[Value],
) -> Result<Value, InterpError> {
    let first = args.first().cloned().unwrap_or_else(Value::undefined);
    if let Some(buffer_object) = crate::interp::obj_as_object(&first)
        .filter(|object| object.borrow().array_buffer.is_some())
        .cloned()
    {
        return typed_array_from_buffer(interp, module, kind, args, first, buffer_object);
    }
    if first.is_object() {
        return typed_array_from_object(interp, module, kind, first);
    }
    typed_array_from_length(interp, module, kind, first)
}

fn typed_array_from_buffer(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    args: &[Value],
    buffer: Value,
    buffer_object: JsObject,
) -> Result<Value, InterpError> {
    let bpe = kind.bytes_per_element();
    let storage = buffer_object
        .borrow()
        .array_buffer
        .as_ref()
        .unwrap()
        .clone();
    let byte_offset = interp.to_index_value(
        module,
        args.get(1).cloned().unwrap_or_else(Value::undefined),
    )?;
    if byte_offset % bpe != 0 {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray byteOffset is not aligned",
        )));
    }
    if storage.borrow().detached {
        return Err(InterpError::Throw(type_error_value(
            "cannot create a TypedArray over a detached ArrayBuffer",
        )));
    }
    let explicit_length = args.get(2).filter(|value| !value.is_undefined()).cloned();
    let fixed_length = if let Some(length) = explicit_length {
        let length = interp.to_index_value(module, length)?;
        let required = length
            .checked_mul(bpe)
            .and_then(|bytes| byte_offset.checked_add(bytes))
            .ok_or_else(|| InterpError::Throw(range_error_value("TypedArray view is too large")))?;
        if required > storage.borrow().bytes.len() {
            return Err(InterpError::Throw(range_error_value(
                "TypedArray view is outside the ArrayBuffer",
            )));
        }
        Some(length)
    } else {
        let data = storage.borrow();
        if byte_offset > data.bytes.len() {
            return Err(InterpError::Throw(range_error_value(
                "TypedArray byteOffset is outside the ArrayBuffer",
            )));
        }
        if data.max_byte_length.is_some() {
            None
        } else {
            if (data.bytes.len() - byte_offset) % bpe != 0 {
                return Err(InterpError::Throw(range_error_value(
                    "ArrayBuffer byte length is not aligned for this TypedArray",
                )));
            }
            Some((data.bytes.len() - byte_offset) / bpe)
        }
    };
    finish_typed_array_object(
        interp,
        module,
        kind,
        buffer,
        storage,
        byte_offset,
        fixed_length,
        Vec::new(),
    )
}

fn typed_array_from_object(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    source: Value,
) -> Result<Value, InterpError> {
    let bpe = kind.bytes_per_element();
    let values = match interp.iterable_to_list_if_present(module, source.clone())? {
        Some(values) => values,
        None => {
            let length_value =
                interp.get_property_value(module, &source, &Value::string("length"), &source)?;
            let length = interp.to_length_value(module, length_value)?;
            if length
                .checked_mul(bpe)
                .is_none_or(|bytes| bytes > MAX_ARRAY_BUFFER_BYTES)
            {
                return Err(InterpError::Throw(range_error_value(
                    "TypedArray allocation exceeds the host limit",
                )));
            }
            let mut values = Vec::with_capacity(length);
            for index in 0..length {
                values.push(interp.get_property_value(
                    module,
                    &source,
                    &Value::string(index.to_string()),
                    &source,
                )?);
            }
            values
        }
    };
    let length = values.len();
    typed_array_from_values(interp, module, kind, length, values)
}

fn typed_array_from_length(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    value: Value,
) -> Result<Value, InterpError> {
    let length = if value.is_undefined() {
        0
    } else {
        interp.to_index_value(module, value)?
    };
    typed_array_from_values(interp, module, kind, length, Vec::new())
}

fn typed_array_from_values(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    length: usize,
    values: Vec<Value>,
) -> Result<Value, InterpError> {
    let byte_length = length
        .checked_mul(kind.bytes_per_element())
        .ok_or_else(|| InterpError::Throw(range_error_value("TypedArray length is too large")))?;
    let (buffer, storage) = array_buffer_object(
        byte_length,
        None,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    finish_typed_array_object(
        interp,
        module,
        kind,
        buffer,
        storage,
        0,
        Some(length),
        values,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_typed_array_object(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    buffer: Value,
    storage: js_runtime::object::ArrayBufferStore,
    byte_offset: usize,
    fixed_length: Option<usize>,
    initial_values: Vec<Value>,
) -> Result<Value, InterpError> {
    let object = js_runtime::object::ObjectData::new_handle();
    let view = TypedArrayData {
        viewed_buffer: crate::interp::obj_as_object(&buffer)
            .expect("fresh ArrayBuffer is an object")
            .clone(),
        storage,
        byte_offset,
        fixed_length,
        kind,
    };
    {
        let mut data = object.borrow_mut();
        data.class = kind.class_name();
        data.proto = interp.typed_array_instance_prototype(kind);
        data.typed_array = Some(view.clone());
    }
    if !initial_values.is_empty() {
        for (index, value) in initial_values.into_iter().enumerate() {
            store_typed_array_element(interp, module, &view, index, value)?;
        }
    }
    Ok(Value::object(object))
}

fn collection_receiver(this: &Value, map: bool) -> Result<JsObject, InterpError> {
    let object = crate::interp::obj_as_object(this)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error_value("incompatible collection receiver")))?;
    let valid = matches!(
        (&object.borrow().collection, map),
        (Some(CollectionData::Map(_)), true) | (Some(CollectionData::Set(_)), false)
    );
    if valid {
        Ok(object)
    } else {
        Err(InterpError::Throw(type_error_value(
            "incompatible collection receiver",
        )))
    }
}

fn same_value_zero(left: &Value, right: &Value) -> bool {
    let number = |value: &Value| match value.data() {
        ValueData::Integer(value) => Some(*value as f64),
        ValueData::Number(value) => Some(*value),
        _ => None,
    };
    match (number(left), number(right)) {
        (Some(left), Some(right)) => left == right || (left.is_nan() && right.is_nan()),
        (None, None) => crate::interp::eq_strict(left.clone(), right.clone()),
        _ => false,
    }
}

fn canonical_collection_key(value: Value) -> Value {
    match value.data() {
        ValueData::Number(number) if *number == 0.0 => Value::integer(0),
        _ => value,
    }
}

fn is_weak_key(interp: &Interpreter, value: &Value) -> bool {
    value.is_object()
        || matches!(value.data(), ValueData::Symbol(symbol) if !interp.is_registered_symbol(symbol.id))
}

fn weak_collection_receiver(this: &Value, map: bool) -> Result<JsObject, InterpError> {
    let object = crate::interp::obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value("incompatible weak collection receiver"))
    })?;
    let valid = matches!(
        (&object.borrow().collection, map),
        (Some(CollectionData::WeakMap(_)), true) | (Some(CollectionData::WeakSet(_)), false)
    );
    if valid {
        Ok(object)
    } else {
        Err(InterpError::Throw(type_error_value(
            "incompatible weak collection receiver",
        )))
    }
}

fn weak_map_set(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap key must be an object or symbol",
        )));
    }
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        *existing = value;
    } else {
        entries.push(Some((key, value)));
    }
    Ok(NativeResult::Value(this.clone()))
}

fn weak_map_get(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let data = object.borrow();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(
        entries
            .iter()
            .filter_map(Option::as_ref)
            .find(|(existing, _)| same_value_zero(existing, &key))
            .map(|(_, value)| value.clone())
            .unwrap_or_else(Value::undefined),
    ))
}

fn weak_map_has(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let data = object.borrow();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(entries.iter().any(
        |entry| {
            entry
                .as_ref()
                .is_some_and(|(existing, _)| same_value_zero(existing, &key))
        },
    ))))
}

fn weak_map_delete(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|(existing, _)| same_value_zero(existing, &key))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

fn weak_map_get_or_insert(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap key cannot be held weakly",
        )));
    }
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter()
        .filter_map(Option::as_ref)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        return Ok(NativeResult::Value(existing.clone()));
    }
    entries.push(Some((key, value.clone())));
    Ok(NativeResult::Value(value))
}

fn weak_map_get_or_insert_computed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &key) {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap key cannot be held weakly",
        )));
    }
    let callback = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if !callback.is_function() {
        return Err(InterpError::Throw(type_error_value(
            "WeakMap getOrInsertComputed callback must be callable",
        )));
    }

    {
        let data = object.borrow();
        let Some(CollectionData::WeakMap(entries)) = data.collection.as_ref() else {
            unreachable!()
        };
        if let Some((_, existing)) = entries
            .iter()
            .filter_map(Option::as_ref)
            .find(|(existing, _)| same_value_zero(existing, &key))
        {
            return Ok(NativeResult::Value(existing.clone()));
        }
    }

    // No collection borrow may cross this user-code call. If the callback
    // mutates the same key, the returned value replaces that mutation below.
    let value = interp.call_value(module, callback, vec![key.clone()], Value::undefined())?;
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakMap(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        *existing = value.clone();
    } else {
        entries.push(Some((key, value.clone())));
    }
    Ok(NativeResult::Value(value))
}

fn weak_set_add(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &value) {
        return Err(InterpError::Throw(type_error_value(
            "WeakSet value must be an object or symbol",
        )));
    }
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakSet(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if !entries
        .iter()
        .filter_map(Option::as_ref)
        .any(|existing| same_value_zero(existing, &value))
    {
        entries.push(Some(value));
    }
    Ok(NativeResult::Value(this.clone()))
}

fn weak_set_has(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &value) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let data = object.borrow();
    let Some(CollectionData::WeakSet(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(
        entries
            .iter()
            .filter_map(Option::as_ref)
            .any(|existing| same_value_zero(existing, &value)),
    )))
}

fn weak_set_delete(
    interp: &Interpreter,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let object = weak_collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    if !is_weak_key(interp, &value) {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let mut data = object.borrow_mut();
    let Some(CollectionData::WeakSet(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|existing| same_value_zero(existing, &value))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

fn map_set(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = canonical_collection_key(args.first().cloned().unwrap_or_else(Value::undefined));
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some((_, existing)) = entries
        .iter_mut()
        .filter_map(Option::as_mut)
        .find(|(existing, _)| same_value_zero(existing, &key))
    {
        *existing = value;
    } else {
        entries.push(Some((key, value)));
    }
    Ok(NativeResult::Value(this.clone()))
}

fn map_get(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let data = object.borrow();
    let Some(CollectionData::Map(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    let value = entries
        .iter()
        .filter_map(Option::as_ref)
        .find(|(existing, _)| same_value_zero(existing, &key))
        .map(|(_, value)| value.clone())
        .unwrap_or_else(Value::undefined);
    Ok(NativeResult::Value(value))
}

fn map_has(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let data = object.borrow();
    let Some(CollectionData::Map(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(entries.iter().any(
        |entry| {
            entry
                .as_ref()
                .is_some_and(|(existing, _)| same_value_zero(existing, &key))
        },
    ))))
}

fn map_delete(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|(existing, _)| same_value_zero(existing, &key))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

fn map_clear(this: &Value) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, true)?;
    let mut data = object.borrow_mut();
    let Some(CollectionData::Map(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    entries.iter_mut().for_each(|entry| *entry = None);
    Ok(NativeResult::Value(Value::undefined()))
}

fn set_add(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let value = canonical_collection_key(args.first().cloned().unwrap_or_else(Value::undefined));
    let mut data = object.borrow_mut();
    let Some(CollectionData::Set(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if !entries
        .iter()
        .filter_map(Option::as_ref)
        .any(|existing| same_value_zero(existing, &value))
    {
        entries.push(Some(value));
    }
    Ok(NativeResult::Value(this.clone()))
}

fn set_has(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let data = object.borrow();
    let Some(CollectionData::Set(entries)) = data.collection.as_ref() else {
        unreachable!()
    };
    Ok(NativeResult::Value(Value::boolean(
        entries
            .iter()
            .filter_map(Option::as_ref)
            .any(|existing| same_value_zero(existing, &value)),
    )))
}

fn set_delete(this: &Value, args: Vec<Value>) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let mut data = object.borrow_mut();
    let Some(CollectionData::Set(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry
            .as_ref()
            .is_some_and(|existing| same_value_zero(existing, &value))
    }) {
        *entry = None;
        Ok(NativeResult::Value(Value::boolean(true)))
    } else {
        Ok(NativeResult::Value(Value::boolean(false)))
    }
}

fn set_clear(this: &Value) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, false)?;
    let mut data = object.borrow_mut();
    let Some(CollectionData::Set(entries)) = data.collection.as_mut() else {
        unreachable!()
    };
    entries.iter_mut().for_each(|entry| *entry = None);
    Ok(NativeResult::Value(Value::undefined()))
}

fn collection_size(this: &Value, map: bool) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, map)?;
    let data = object.borrow();
    let size = match data.collection.as_ref() {
        Some(CollectionData::Map(entries)) => entries.iter().flatten().count(),
        Some(CollectionData::Set(entries)) => entries.iter().flatten().count(),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(Value::number(size as f64)))
}

fn collection_iterator(
    interp: &Interpreter,
    this: &Value,
    map: bool,
    kind: CollectionIteratorKind,
) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, map)?;
    let source = if map {
        IteratorSource::Map(object)
    } else {
        IteratorSource::Set(object)
    };
    let proto = interp.collection_iterator_prototype(map);
    Ok(NativeResult::Value(make_collection_iterator(
        source,
        kind,
        proto,
        if map { "Map Iterator" } else { "Set Iterator" },
    )))
}

fn collection_for_each(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    map: bool,
) -> Result<NativeResult, InterpError> {
    let object = collection_receiver(this, map)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !callback.is_function() {
        return Err(InterpError::Throw(type_error_value(
            "collection forEach callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let receiver = this.clone();
    let mut index = 0;
    loop {
        let entry = {
            let data = object.borrow();
            match data.collection.as_ref() {
                Some(CollectionData::Map(entries)) if map => {
                    if index >= entries.len() {
                        None
                    } else {
                        let value = entries[index].clone().map(|(key, value)| (value, key));
                        index += 1;
                        Some(value)
                    }
                }
                Some(CollectionData::Set(entries)) if !map => {
                    if index >= entries.len() {
                        None
                    } else {
                        let value = entries[index].clone().map(|value| (value.clone(), value));
                        index += 1;
                        Some(value)
                    }
                }
                _ => unreachable!(),
            }
        };
        let Some(entry) = entry else { break };
        let Some((value, key)) = entry else { continue };
        interp.call_value(
            module,
            callback.clone(),
            vec![value, key, receiver.clone()],
            this_arg.clone(),
        )?;
    }
    Ok(NativeResult::Value(Value::undefined()))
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
        ValueData::Object(_) | ValueData::Function(_) | ValueData::Generator(_, _)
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

fn object_to_string_tag_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<String, InterpError> {
    Ok(match this.data() {
        ValueData::Undefined => "Undefined".to_string(),
        ValueData::Null => "Null".to_string(),
        ValueData::Integer(_) | ValueData::Number(_) => "Number".to_string(),
        ValueData::String(_) => "String".to_string(),
        ValueData::Boolean(_) => "Boolean".to_string(),
        ValueData::Symbol(_) => "Symbol".to_string(),
        ValueData::BigInt(_) => "BigInt".to_string(),
        ValueData::Function(_) => "Function".to_string(),
        ValueData::Generator(generator, _) => {
            if generator.borrow().is_async {
                "AsyncGenerator".to_string()
            } else {
                "Generator".to_string()
            }
        }
        ValueData::Object(o) => {
            let tag = interp.get_property_value(
                module,
                this,
                &Value::symbol(js_runtime::value::JsSymbol::to_string_tag()),
                this,
            )?;
            if let ValueData::String(s) = tag.data() {
                s.as_str().to_string()
            } else {
                let class = o.borrow().class;
                if class.is_empty() {
                    "Object".to_string()
                } else {
                    class.to_string()
                }
            }
        }
    })
}

/// `Array.prototype.toString` (ECMA-262 §23.1.3.30): ToObject(this), then
/// `Get("join")`; if it is callable, Call it with no arguments (so a USER
/// override of `join` wins, and the builtin `join` defaults its separator to
/// `","`); otherwise fall back to `%ObjectPrototype%.toString` (which honours
/// `@@toStringTag`).
fn array_to_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<Value, InterpError> {
    let obj = interp.to_object(this)?;
    let join = interp.get_property_value(module, &obj, &Value::string("join"), &obj)?;
    if join.as_function().is_some() {
        interp.call_value(module, join, vec![], obj)
    } else {
        let tag = object_to_string_tag_value(interp, module, &obj)?;
        Ok(Value::string(format!("[object {}]", tag)))
    }
}

/// `String(value)` coercion (ECMA-262 §21.1.1.1): a directly-passed Symbol
/// returns its descriptive string WITHOUT throwing (unlike ToString, which
/// throws on a bare Symbol). Any other value goes through the shared
/// ToPrimitive(string) + ToString-of-primitive trunk — a Symbol produced by the
/// conversion still throws. Shared by the `String()` call form and `new String()`.
fn string_coerce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Value, InterpError> {
    if let ValueData::Symbol(sym) = value.data() {
        return Ok(Value::string(format!(
            "Symbol({})",
            sym.description.as_deref().unwrap_or_default()
        )));
    }
    let prim = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    Ok(Value::string(crate::interp::to_string_of_primitive(&prim)?))
}

/// Map a wrapper `[[Class]]` name to its primitive family brand.
fn brand_for_class(class: &str) -> Option<js_runtime::object::PrimitiveBrand> {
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
fn this_wrapper_value(
    this: &Value,
    brand: js_runtime::object::PrimitiveBrand,
) -> Result<Value, InterpError> {
    use js_runtime::object::PrimitiveBrand;
    match this.data() {
        ValueData::Object(o) => {
            let b = o.borrow();
            match &b.primitive_slot {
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
fn number_coerce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Value, InterpError> {
    let numeric = interp.to_numeric(module, value)?;
    match numeric.data() {
        ValueData::BigInt(b) => Ok(Value::number(b.to_f64())),
        _ => Ok(numeric),
    }
}

/// `%BigInt%(value)` (§21.2.1.1). This is a callable coercion function but not
/// a constructor. It shares the engine's exact decimal `JsBigInt` domain and
/// performs observable ToPrimitive(number) before applying the constructor's
/// special allowance for integral Number values.
fn bigint_coerce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<Value>,
) -> Result<NativeResult, InterpError> {
    let value = value.unwrap_or_else(Value::undefined);
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let bigint = match primitive.data() {
        ValueData::BigInt(value) => value.clone(),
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
    Ok(NativeResult::Value(Value::bigint(bigint)))
}

/// ToPropertyKey the property-key argument (at `index`) of a builtin that
/// receives `[..., key, ...]` (e.g. `Object.defineProperty(O, P, Desc)`), so the
/// builtin runs user `toString`/`valueOf` exactly once via the shared trunk and
/// every downstream `prop_name` site sees an already-converted String/Symbol key.
/// Returns the args vec with the converted key in place.
fn to_property_key_arg(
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

fn array_constructor(args: &[Value], array_proto: Option<Value>) -> Result<Value, InterpError> {
    if let [length] = args {
        let numeric_length = match length.data() {
            ValueData::Integer(value) => Some(*value as f64),
            ValueData::Number(value) => Some(*value),
            _ => None,
        };
        if let Some(number) = numeric_length {
            if !number.is_finite()
                || number < 0.0
                || number.fract() != 0.0
                || number > u32::MAX as f64
            {
                return Err(InterpError::Throw(range_error_value(
                    "invalid array length",
                )));
            }
            return Ok(crate::interp::make_array_with_length(
                number as u32,
                array_proto,
            ));
        }
    }
    Ok(crate::interp::make_array(args.to_vec(), array_proto))
}

fn validate_namespace_bindings(value: &Value) -> Result<(), InterpError> {
    let ValueData::Object(object) = value.data() else {
        return Ok(());
    };
    let object = object.borrow();
    let Some(namespace) = &object.module_namespace else {
        return Ok(());
    };
    if namespace.values().any(|binding| !binding.is_initialized()) {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("cannot access binding before initialization")],
            "ReferenceError",
        )));
    }
    Ok(())
}

enum OwnKeyKind {
    Strings,
    Symbols,
    All,
}

fn own_descriptor(target: &Value, key: &Value) -> Result<Option<PropertyDescriptor>, InterpError> {
    let Some(object) = crate::interp::obj_as_object(target) else {
        return Ok(None);
    };
    let data = object.borrow();
    match key.data() {
        ValueData::Symbol(symbol) => Ok(data.symbol_properties.get(&symbol.id).cloned()),
        _ => {
            let name = crate::interp::prop_name(key);
            if let Some(namespace) = &data.module_namespace {
                let Some(binding) = namespace.get(&name) else {
                    return Ok(None);
                };
                let value = binding.get().map_err(|_| {
                    InterpError::Throw(error_ctor(
                        &Value::undefined(),
                        &[Value::string("cannot access binding before initialization")],
                        "ReferenceError",
                    ))
                })?;
                return Ok(Some(PropertyDescriptor::Data {
                    value,
                    attr: Attribute {
                        writable: true,
                        enumerable: true,
                        configurable: false,
                    },
                }));
            }
            if let Some(view) = &data.typed_array {
                return match crate::interp::typed_array_index(view, &name) {
                    crate::interp::TypedArrayIndex::Valid(index) => {
                        Ok(view.get(index).map(|value| PropertyDescriptor::Data {
                            value,
                            attr: Attribute {
                                writable: true,
                                enumerable: true,
                                configurable: true,
                            },
                        }))
                    }
                    crate::interp::TypedArrayIndex::Invalid => Ok(None),
                    crate::interp::TypedArrayIndex::Ordinary => {
                        Ok(data.properties.get(&name).cloned())
                    }
                };
            }
            // Arguments Exotic [[GetOwnProperty]]: a live mapped index's value
            // reflects the shared parameter cell (two-way binding with the
            // formal), while the own snapshot (for enumeration) holds the value
            // captured at call entry. The snapshot is installed with
            // `{writable, enumerable, configurable} = true`; attribute changes
            // from `defineProperty` land in `properties` and must be returned
            // as-is.
            if let Some(descriptor) = data.properties.get(&name).cloned() {
                if let Some(args) = &data.arguments {
                    if let Some(i) = crate::interp::array_index(&name) {
                        if args.mapped
                            && i < args.parameter_cells.len()
                            && args.parameter_cells[i].is_some()
                            && !args.deleted.get(i).copied().unwrap_or(true)
                        {
                            if let PropertyDescriptor::Data {
                                value: snapshot,
                                attr,
                            } = &descriptor
                            {
                                let live = args.parameter_cells[i]
                                    .as_ref()
                                    .and_then(|c| c.get().ok())
                                    .unwrap_or_else(|| snapshot.clone());
                                return Ok(Some(PropertyDescriptor::Data {
                                    value: live,
                                    attr: *attr,
                                }));
                            }
                        }
                    }
                }
                return Ok(Some(descriptor));
            }
            Ok(None)
        }
    }
}

fn descriptor_value(descriptor: PropertyDescriptor) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    let value = Value::object(object);
    match descriptor {
        PropertyDescriptor::Data { value: data, attr } => {
            crate::interp::set_property(&value, &Value::string("value"), data);
            crate::interp::set_property(
                &value,
                &Value::string("writable"),
                Value::boolean(attr.writable),
            );
            crate::interp::set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            crate::interp::set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
        PropertyDescriptor::Accessor { get, set, attr } => {
            crate::interp::set_property(
                &value,
                &Value::string("get"),
                get.unwrap_or_else(Value::undefined),
            );
            crate::interp::set_property(
                &value,
                &Value::string("set"),
                set.unwrap_or_else(Value::undefined),
            );
            crate::interp::set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            crate::interp::set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
    }
    value
}

fn object_prototype_query(
    this: &Value,
    args: &[Value],
    enumerable: bool,
) -> Result<NativeResult, InterpError> {
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let descriptor = own_descriptor(this, &key)?;
    let result = if enumerable {
        descriptor.is_some_and(|descriptor| match descriptor {
            PropertyDescriptor::Data { attr, .. } | PropertyDescriptor::Accessor { attr, .. } => {
                attr.enumerable
            }
        })
    } else {
        descriptor.is_some()
    };
    Ok(NativeResult::Value(Value::boolean(result)))
}

fn object_proto_is_prototype_of(
    interp: &mut Interpreter,
    this: &Value,
    value: Option<&Value>,
) -> Result<bool, InterpError> {
    let receiver = interp.to_object(this)?;
    let prototype = crate::interp::obj_as_object(&receiver)
        .expect("ToObject must return an object")
        .clone();
    let Some(mut current) = value.and_then(crate::interp::obj_as_object).cloned() else {
        return Ok(false);
    };
    let mut seen = HashSet::new();
    loop {
        let Some(parent) = current
            .borrow()
            .proto
            .as_ref()
            .and_then(crate::interp::obj_as_object)
            .cloned()
        else {
            return Ok(false);
        };
        if Rc::ptr_eq(&parent, &prototype) {
            return Ok(true);
        }
        let address = Rc::as_ptr(&parent) as usize;
        if !seen.insert(address) {
            return Ok(false);
        }
        current = parent;
    }
}

fn object_lookup_getter(this: &Value, args: &[Value]) -> Value {
    object_lookup_accessor(this, args, true)
}

fn object_lookup_accessor(this: &Value, args: &[Value], getter: bool) -> Value {
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let name = crate::interp::prop_name(&key);
    let mut current = crate::interp::obj_as_object(this).cloned();
    while let Some(object) = current {
        let data = object.borrow();
        if let Some(descriptor) = data.properties.get(&name) {
            return match descriptor {
                PropertyDescriptor::Accessor { get, set, .. } => get
                    .clone()
                    .filter(|_| getter)
                    .or_else(|| (!getter).then(|| set.clone()).flatten())
                    .unwrap_or_else(Value::undefined),
                PropertyDescriptor::Data { .. } => Value::undefined(),
            };
        }
        current = data
            .proto
            .as_ref()
            .and_then(crate::interp::obj_as_object)
            .cloned();
    }
    Value::undefined()
}

fn object_get_prototype(args: &[Value]) -> Value {
    args.first()
        .and_then(crate::interp::obj_as_object)
        .and_then(|object| object.borrow().proto.clone())
        .unwrap_or_else(Value::null)
}

fn object_create(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let prototype = args.first().cloned().unwrap_or_else(Value::undefined);
    if !matches!(prototype.data(), ValueData::Null) && !prototype.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Object prototype may only be an object or null",
        )));
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        if matches!(prototype.data(), ValueData::Null) {
            data.explicit_null_prototype = true;
        } else {
            data.proto = Some(prototype);
        }
    }
    let result = Value::object(object);
    if let Some(properties) = args.get(1).filter(|value| !value.is_undefined()) {
        object_define_properties(interp, module, &[result.clone(), properties.clone()])?;
    }
    Ok(NativeResult::Value(result))
}

fn object_set_prototype(args: &[Value], reflect: bool) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let prototype = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let Some(object) = crate::interp::obj_as_object(&target) else {
        return Err(InterpError::Throw(type_error_value(
            "target is not an object",
        )));
    };
    let same = match (&object.borrow().proto, prototype.data()) {
        (None, ValueData::Null) => true,
        (Some(current), _) => value_eq_strict(current, &prototype),
        _ => false,
    };
    if same {
        return Ok(NativeResult::Value(if reflect {
            Value::boolean(true)
        } else {
            target
        }));
    }
    if object.borrow().module_namespace.is_some() || object.borrow().non_extensible {
        return if reflect {
            Ok(NativeResult::Value(Value::boolean(false)))
        } else {
            Err(InterpError::Throw(type_error_value(
                "object prototype cannot be changed",
            )))
        };
    }
    if !prototype.is_null() && !prototype.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "prototype must be an object or null",
        )));
    }
    object.borrow_mut().proto = (!prototype.is_null()).then_some(prototype);
    Ok(NativeResult::Value(if reflect {
        Value::boolean(true)
    } else {
        target
    }))
}

fn object_is_extensible(args: &[Value]) -> bool {
    args.first()
        .and_then(crate::interp::obj_as_object)
        .is_some_and(|object| !object.borrow().non_extensible)
}

fn object_prevent_extensions(args: &[Value], reflect: bool) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let Some(object) = crate::interp::obj_as_object(&target) else {
        return if reflect {
            Ok(NativeResult::Value(Value::boolean(false)))
        } else {
            // Object.preventExtensions(nonObject) returns its argument;
            // Reflect.preventExtensions(nonObject) returns false.
            Ok(NativeResult::Value(target))
        };
    };
    object.borrow_mut().non_extensible = true;
    Ok(NativeResult::Value(if reflect {
        Value::boolean(true)
    } else {
        target
    }))
}

fn object_get_own_descriptor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let property_key = match key.data() {
        ValueData::Symbol(symbol) => PropertyKey::Symbol(symbol.clone()),
        _ => PropertyKey::String(crate::interp::prop_name(&key)),
    };
    let value = match interp.get_own_property(module, &target, &property_key)? {
        Some(descriptor) => {
            let value = descriptor_value(descriptor);
            if let Some(object) = crate::interp::obj_as_object(&value) {
                object.borrow_mut().proto = interp.object_prototype();
            }
            value
        }
        None => Value::undefined(),
    };
    Ok(NativeResult::Value(value))
}

fn object_get_own_descriptors(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = interp.to_object(args.first().unwrap_or(&Value::undefined()))?;
    let keys = interp.own_property_keys(module, &target)?;

    let result = js_runtime::object::ObjectData::new_handle();
    result.borrow_mut().proto = interp.object_prototype();
    let result = Value::object(result);
    for key in keys {
        let key_value = match &key {
            PropertyKey::String(name) => Value::string(name.clone()),
            PropertyKey::Symbol(symbol) => Value::symbol(symbol.clone()),
        };
        if let Some(descriptor) = interp.get_own_property(module, &target, &key)? {
            let descriptor = descriptor_value(descriptor);
            if let Some(object) = crate::interp::obj_as_object(&descriptor) {
                object.borrow_mut().proto = interp.object_prototype();
            }
            crate::interp::set_property(&result, &key_value, descriptor);
        }
    }
    Ok(NativeResult::Value(result))
}

/// Which fields a property-descriptor object actually carries. ECMA-262
/// ValidateAndApplyPropertyDescriptor treats an absent field as "inherit from
/// the current property" (step 9-12), which requires knowing presence — the
/// materialized `PropertyDescriptor` alone cannot distinguish
/// `defineProperty(o, "x", {configurable:false})` (inherit value/writable)
/// from `defineProperty(o, "x", {writable:false, configurable:false})`.
#[derive(Default, Clone, Copy, Debug)]
pub struct Presence {
    pub value: bool,
    pub writable: bool,
    pub get: bool,
    pub set: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

/// The engine representation of a specification Property Descriptor record.
/// `PropertyDescriptor` carries materialized values while `presence` preserves
/// which optional fields actually existed on the source object.
#[derive(Clone, Debug)]
pub(crate) struct DescriptorRecord {
    pub(crate) descriptor: PropertyDescriptor,
    pub(crate) presence: Presence,
}

fn descriptor_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    desc: &Value,
    name: &str,
) -> Result<Option<Value>, InterpError> {
    let key = Value::string(name);
    if !interp.has_property_observable(module, desc, &key)? {
        return Ok(None);
    }
    interp
        .get_property_value(module, desc, &key, desc)
        .map(Some)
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

fn object_define_property_record(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: Value,
    key_value: Value,
    record: DescriptorRecord,
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let Some(obj) = crate::interp::obj_as_object(&target) else {
        return Err(InterpError::Throw(type_error_value(
            "Object.defineProperty called on non-object",
        )));
    };
    let obj = obj.clone();
    let key = match key_value.data() {
        ValueData::Symbol(symbol) => PropertyKey::Symbol(symbol.clone()),
        _ => PropertyKey::String(crate::interp::prop_name(&key_value)),
    };

    if let Some(proxy) = interp.active_proxy(&target)? {
        let trap = interp.get_property_value(
            module,
            &proxy.handler,
            &Value::string("defineProperty"),
            &proxy.handler,
        )?;
        if trap.is_undefined() {
            return object_define_property_record(
                interp,
                module,
                proxy.target,
                key.to_value(),
                record,
                reflect,
            );
        }
        if !interp.is_callable_value(&trap)? {
            return Err(InterpError::Throw(type_error_value(
                "Proxy defineProperty trap is not callable",
            )));
        }
        let descriptor_object = descriptor_record_value(&record);
        let accepted = interp
            .call_value(
                module,
                trap,
                vec![proxy.target, key.to_value(), descriptor_object],
                proxy.handler,
            )?
            .to_boolean();
        if accepted {
            return Ok(NativeResult::Value(if reflect {
                Value::boolean(true)
            } else {
                target
            }));
        }
        if reflect {
            return Ok(NativeResult::Value(Value::boolean(false)));
        }
        return Err(InterpError::Throw(type_error_value(
            "Proxy defineProperty trap returned false",
        )));
    }

    if obj.borrow().module_namespace.is_some() {
        return define_property_namespace(&obj, target, &key, &record, reflect);
    }

    if let (Some(view), PropertyKey::String(name)) = (obj.borrow().typed_array.clone(), &key) {
        let index = crate::interp::typed_array_index(&view, name);
        if !matches!(index, crate::interp::TypedArrayIndex::Ordinary) {
            return define_typed_array_property(
                interp, module, target, view, name, index, record, reflect,
            );
        }
    }

    let accepted = if obj.borrow().is_exotic_array {
        array_define_own_property(interp, module, &obj, key, record)?
    } else {
        ordinary_define_own_property(&obj, key, record)?
    };
    if accepted {
        Ok(NativeResult::Value(if reflect {
            Value::boolean(true)
        } else {
            target
        }))
    } else if reflect {
        Ok(NativeResult::Value(Value::boolean(false)))
    } else {
        Err(InterpError::Throw(type_error_value(
            "Cannot define property",
        )))
    }
}

fn ordinary_define_own_property(
    object: &JsObject,
    key: PropertyKey,
    record: DescriptorRecord,
) -> Result<bool, InterpError> {
    let extensible = !object.borrow().non_extensible;
    match validate_and_apply_property_descriptor(
        object,
        key,
        record.descriptor,
        record.presence,
        extensible,
    ) {
        Ok(()) => Ok(true),
        Err(InterpError::Throw(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

fn array_length_descriptor(object: &JsObject) -> Result<(u32, Attribute), InterpError> {
    let borrowed = object.borrow();
    let Some(PropertyDescriptor::Data { value, attr }) = borrowed.properties.get("length") else {
        return Err(InterpError::Internal(
            "Array exotic object lost its length data property".into(),
        ));
    };
    let length = match value.data() {
        ValueData::Integer(value) if *value >= 0 => *value as u32,
        ValueData::Number(value)
            if value.is_finite()
                && *value >= 0.0
                && value.fract() == 0.0
                && *value <= u32::MAX as f64 =>
        {
            *value as u32
        }
        _ => {
            return Err(InterpError::Internal(
                "Array exotic length is not a uint32".into(),
            ));
        }
    };
    Ok((length, *attr))
}

fn array_length_number(value: &Value) -> Result<f64, InterpError> {
    match value.data() {
        ValueData::Integer(value) => Ok(f64::from(*value)),
        ValueData::Number(value) => Ok(*value),
        _ => Err(InterpError::Internal(
            "ToNumber returned a non-number for array length".into(),
        )),
    }
}

fn array_define_own_property(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &JsObject,
    key: PropertyKey,
    mut record: DescriptorRecord,
) -> Result<bool, InterpError> {
    let PropertyKey::String(name) = &key else {
        return ordinary_define_own_property(object, key, record);
    };

    if name == "length" {
        if !record.presence.value {
            return ordinary_define_own_property(object, key, record);
        }

        let raw_value = match &record.descriptor {
            PropertyDescriptor::Data { value, .. } => value.clone(),
            PropertyDescriptor::Accessor { .. } => {
                return ordinary_define_own_property(object, key, record);
            }
        };
        let primitive =
            interp.to_primitive(module, raw_value, crate::interp::ToPrimitiveHint::Number)?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = array_length_number(&number)?;
        if !number.is_finite() || number < 0.0 || number.fract() != 0.0 || number > u32::MAX as f64
        {
            return Err(InterpError::Throw(range_error_value(
                "invalid array length",
            )));
        }
        let new_length = number as u32;
        if let PropertyDescriptor::Data { value, .. } = &mut record.descriptor {
            *value = Value::number(f64::from(new_length));
        }

        let (old_length, old_attr) = array_length_descriptor(object)?;
        if new_length >= old_length {
            return ordinary_define_own_property(object, key, record);
        }
        if !old_attr.writable {
            return Ok(false);
        }

        let new_writable = !record.presence.writable || record.descriptor.writable();
        if !new_writable {
            if let PropertyDescriptor::Data { attr, .. } = &mut record.descriptor {
                attr.writable = true;
            }
        }
        if !ordinary_define_own_property(object, key.clone(), record.clone())? {
            return Ok(false);
        }

        let mut index = old_length;
        while index > new_length {
            index -= 1;
            let property = index.to_string();
            let configurable = object
                .borrow()
                .properties
                .get(&property)
                .is_none_or(PropertyDescriptor::configurable);
            if !configurable {
                let restore = DescriptorRecord {
                    descriptor: PropertyDescriptor::Data {
                        value: Value::number(f64::from(index + 1)),
                        attr: Attribute {
                            writable: new_writable,
                            enumerable: false,
                            configurable: false,
                        },
                    },
                    presence: Presence {
                        value: true,
                        writable: true,
                        ..Presence::default()
                    },
                };
                let _ = ordinary_define_own_property(object, key, restore)?;
                return Ok(false);
            }
            object.borrow_mut().remove_string_property(&property);
        }

        if !new_writable {
            let freeze = DescriptorRecord {
                descriptor: PropertyDescriptor::Data {
                    value: Value::number(f64::from(new_length)),
                    attr: Attribute::read_only(),
                },
                presence: Presence {
                    writable: true,
                    ..Presence::default()
                },
            };
            let _ = ordinary_define_own_property(object, key, freeze)?;
        }
        return Ok(true);
    }

    let Some(index) = crate::interp::array_index(name) else {
        return ordinary_define_own_property(object, key, record);
    };
    let (old_length, old_attr) = array_length_descriptor(object)?;
    if index as u32 >= old_length && !old_attr.writable {
        return Ok(false);
    }
    if !ordinary_define_own_property(object, key, record)? {
        return Ok(false);
    }
    if index as u32 >= old_length {
        let mut borrowed = object.borrow_mut();
        let Some(PropertyDescriptor::Data { value, .. }) = borrowed.properties.get_mut("length")
        else {
            return Err(InterpError::Internal(
                "Array exotic object lost its length data property".into(),
            ));
        };
        *value = Value::number(index as f64 + 1.0);
    }
    Ok(true)
}

fn descriptor_record_value(record: &DescriptorRecord) -> Value {
    let object = Value::object(js_runtime::object::ObjectData::new_handle());
    let descriptor = &record.descriptor;
    if record.presence.value {
        let value = match descriptor {
            PropertyDescriptor::Data { value, .. } => value.clone(),
            PropertyDescriptor::Accessor { .. } => Value::undefined(),
        };
        crate::interp::set_property(&object, &Value::string("value"), value);
    }
    if record.presence.writable {
        crate::interp::set_property(
            &object,
            &Value::string("writable"),
            Value::boolean(descriptor.writable()),
        );
    }
    if record.presence.get {
        let get = match descriptor {
            PropertyDescriptor::Accessor { get, .. } => {
                get.clone().unwrap_or_else(Value::undefined)
            }
            PropertyDescriptor::Data { .. } => Value::undefined(),
        };
        crate::interp::set_property(&object, &Value::string("get"), get);
    }
    if record.presence.set {
        let set = match descriptor {
            PropertyDescriptor::Accessor { set, .. } => {
                set.clone().unwrap_or_else(Value::undefined)
            }
            PropertyDescriptor::Data { .. } => Value::undefined(),
        };
        crate::interp::set_property(&object, &Value::string("set"), set);
    }
    if record.presence.enumerable {
        crate::interp::set_property(
            &object,
            &Value::string("enumerable"),
            Value::boolean(descriptor.enumerable()),
        );
    }
    if record.presence.configurable {
        crate::interp::set_property(
            &object,
            &Value::string("configurable"),
            Value::boolean(descriptor.configurable()),
        );
    }
    object
}

fn object_define_property_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let requested = args.get(2).cloned().unwrap_or_else(Value::undefined);
    if !target.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Object.defineProperty called on non-object",
        )));
    }
    let key = interp.to_property_key_value(module, key)?;
    interp.ensure_deferred_namespace_for_key(module, &target, &key)?;
    let record = to_property_descriptor_record(interp, module, &requested)?;
    object_define_property_record(interp, module, target, key, record, reflect)
}

#[allow(clippy::too_many_arguments)]
fn define_typed_array_property(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: Value,
    view: TypedArrayData,
    name: &str,
    index: crate::interp::TypedArrayIndex,
    record: DescriptorRecord,
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let reject = |message: &str| {
        if reflect {
            Ok(NativeResult::Value(Value::boolean(false)))
        } else {
            Err(InterpError::Throw(type_error_value(message)))
        }
    };
    let crate::interp::TypedArrayIndex::Valid(index) = index else {
        return reject("Cannot define an invalid TypedArray index");
    };
    if view.storage.borrow().immutable {
        return reject("Cannot define an element on an immutable TypedArray");
    }
    if record.presence.get
        || record.presence.set
        || (record.presence.configurable && !record.descriptor.configurable())
        || (record.presence.enumerable && !record.descriptor.enumerable())
        || (record.presence.writable && !record.descriptor.writable())
    {
        return reject("Invalid TypedArray element descriptor");
    }
    if record.presence.value {
        let value = match record.descriptor {
            PropertyDescriptor::Data { value, .. } => value,
            PropertyDescriptor::Accessor { .. } => unreachable!("accessors rejected above"),
        };
        let numeric = coerce_typed_array_element(interp, module, view.kind, value)?;
        // Value conversion may resize or detach the buffer. IntegerIndexedElementSet
        // silently performs no store if the index is no longer valid.
        if matches!(
            crate::interp::typed_array_index(&view, name),
            crate::interp::TypedArrayIndex::Valid(current) if current == index
        ) {
            let _ = write_typed_array_element(&view, index, &numeric);
        }
    }
    Ok(NativeResult::Value(if reflect {
        Value::boolean(true)
    } else {
        target
    }))
}

fn object_define_properties(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if crate::interp::obj_as_object(&target).is_none() {
        return Err(InterpError::Throw(type_error_value(
            "Object.defineProperties called on non-object",
        )));
    }
    let descriptors = interp.to_object(args.get(1).unwrap_or(&Value::undefined()))?;
    let keys = interp.own_property_keys(module, &descriptors)?;
    // Collect and convert every enumerable descriptor before mutating the
    // target, as required by Object.defineProperties.
    let mut definitions = Vec::new();
    for key in keys {
        let Some(own) = interp.get_own_property(module, &descriptors, &key)? else {
            continue;
        };
        if !own.enumerable() {
            continue;
        }
        let key_value = key.to_value();
        let descriptor_obj =
            interp.get_property_value(module, &descriptors, &key_value, &descriptors)?;
        let record = to_property_descriptor_record(interp, module, &descriptor_obj)?;
        definitions.push((key_value, record));
    }
    for (key, record) in definitions {
        object_define_property_record(interp, module, target.clone(), key, record, false)?;
    }
    Ok(NativeResult::Value(target))
}

/// ECMA-262 Module Namespace Exotic `[[DefineOwnProperty]]`
/// (sec-module-namespace-exotic-objects-defineownproperty-p-desc). Namespace
/// exports and own symbols are non-configurable and immutable, so a define is
/// accepted only when it requests no incompatible change. Compatibility is
/// judged from the requested descriptor's *actual* fields (an absent field
/// imposes no constraint), not from a materialized descriptor — a materialized
/// descriptor turns absent fields into `false`, which would reject a no-change
/// `defineProperty(ns, 'exported', {})` against the export's
/// {writable:true, enumerable:true, configurable:false} descriptor.
fn define_property_namespace(
    obj: &JsObject,
    target: Value,
    key: &PropertyKey,
    record: &DescriptorRecord,
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let reject = |reflect: bool| -> Result<NativeResult, InterpError> {
        if reflect {
            Ok(NativeResult::Value(Value::boolean(false)))
        } else {
            Err(InterpError::Throw(type_error_value(
                "cannot define a new property on a module namespace exotic object",
            )))
        }
    };
    // A namespace is non-extensible: it admits no new own properties.
    let Some(current) = read_own_descriptor(obj, key) else {
        return reject(reflect);
    };
    let PropertyDescriptor::Data { value, attr } = &current else {
        // This engine never installs an accessor on a namespace; reject.
        return reject(reflect);
    };
    let compatible = !record.presence.get
        && !record.presence.set
        && (!record.presence.value
            || matches!(&record.descriptor, PropertyDescriptor::Data { value: new, .. } if same_value(new, value)))
        && (!record.presence.writable || record.descriptor.writable() == attr.writable)
        && (!record.presence.enumerable || record.descriptor.enumerable() == attr.enumerable)
        && (!record.presence.configurable || record.descriptor.configurable() == attr.configurable);
    if compatible {
        Ok(NativeResult::Value(if reflect {
            Value::boolean(true)
        } else {
            target
        }))
    } else {
        reject(reflect)
    }
}

fn object_own_keys(args: &[Value], kind: OwnKeyKind, array_proto: Option<Value>) -> Value {
    let Some(object) = args.first().and_then(crate::interp::obj_as_object) else {
        return crate::interp::make_array(Vec::new(), array_proto);
    };
    let mut object = object.borrow_mut();
    let mut keys = Vec::new();
    if matches!(kind, OwnKeyKind::Strings | OwnKeyKind::All) {
        if let Some(namespace) = &object.module_namespace {
            keys.extend(namespace.keys().cloned().map(Value::string));
        } else {
            keys.extend(object.own_property_keys_ordered().into_iter().filter_map(
                |key| match key {
                    PropertyKey::String(name) => Some(Value::string(name)),
                    PropertyKey::Symbol(_) => None,
                },
            ));
        }
    }
    if matches!(kind, OwnKeyKind::Symbols | OwnKeyKind::All) {
        let mut symbols: Vec<_> = object.symbol_properties.keys().copied().collect();
        symbols.sort_unstable();
        keys.extend(symbols.into_iter().map(|id| {
            let symbol = if id == js_runtime::value::JsSymbol::to_string_tag().id {
                js_runtime::value::JsSymbol::to_string_tag()
            } else if id == js_runtime::value::JsSymbol::iterator().id {
                js_runtime::value::JsSymbol::iterator()
            } else if id == js_runtime::value::JsSymbol::async_iterator().id {
                js_runtime::value::JsSymbol::async_iterator()
            } else if id == js_runtime::value::JsSymbol::to_primitive().id {
                js_runtime::value::JsSymbol::to_primitive()
            } else if id == js_runtime::value::JsSymbol::dispose().id {
                js_runtime::value::JsSymbol::dispose()
            } else if id == js_runtime::value::JsSymbol::async_dispose().id {
                js_runtime::value::JsSymbol::async_dispose()
            } else {
                js_runtime::value::JsSymbol {
                    id,
                    description: None,
                }
            };
            Value::symbol(symbol)
        }));
    }
    crate::interp::make_array(keys, array_proto)
}

fn object_freeze(args: &[Value]) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if crate::interp::obj_as_object(&target).is_some_and(|object| {
        object
            .borrow()
            .module_namespace
            .as_ref()
            .is_some_and(|namespace| !namespace.is_empty())
    }) {
        return Err(InterpError::Throw(type_error_value(
            "module namespace exports cannot be made non-writable",
        )));
    }
    if let Some(object) = crate::interp::obj_as_object(&target) {
        let mut object = object.borrow_mut();
        object.non_extensible = true;
        for descriptor in object.properties.values_mut() {
            match descriptor {
                PropertyDescriptor::Data { attr, .. } => {
                    attr.writable = false;
                    attr.configurable = false;
                }
                PropertyDescriptor::Accessor { attr, .. } => attr.configurable = false,
            }
        }
        for descriptor in object.symbol_properties.values_mut() {
            match descriptor {
                PropertyDescriptor::Data { attr, .. } => {
                    attr.writable = false;
                    attr.configurable = false;
                }
                PropertyDescriptor::Accessor { attr, .. } => attr.configurable = false,
            }
        }
    }
    Ok(NativeResult::Value(target))
}

fn object_is_frozen(args: &[Value]) -> bool {
    let Some(target) = args.first() else {
        return true;
    };
    let Some(object) = crate::interp::obj_as_object(target) else {
        return true;
    };
    let object = object.borrow();
    object.non_extensible
        && object
            .module_namespace
            .as_ref()
            .is_none_or(|namespace| namespace.is_empty())
        && object
            .properties
            .values()
            .chain(object.symbol_properties.values())
            .all(|descriptor| match descriptor {
                PropertyDescriptor::Data { attr, .. } => !attr.configurable && !attr.writable,
                PropertyDescriptor::Accessor { attr, .. } => !attr.configurable,
            })
}

fn object_seal(args: &[Value]) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if let Some(object) = crate::interp::obj_as_object(&target) {
        let mut object = object.borrow_mut();
        object.non_extensible = true;
        for descriptor in object.properties.values_mut() {
            match descriptor {
                PropertyDescriptor::Data { attr, .. }
                | PropertyDescriptor::Accessor { attr, .. } => attr.configurable = false,
            }
        }
        for descriptor in object.symbol_properties.values_mut() {
            match descriptor {
                PropertyDescriptor::Data { attr, .. }
                | PropertyDescriptor::Accessor { attr, .. } => attr.configurable = false,
            }
        }
    }
    Ok(NativeResult::Value(target))
}

fn object_is_sealed(args: &[Value]) -> bool {
    let Some(target) = args.first() else {
        return true;
    };
    let Some(object) = crate::interp::obj_as_object(target) else {
        return true;
    };
    let object = object.borrow();
    object.non_extensible
        && object
            .properties
            .values()
            .chain(object.symbol_properties.values())
            .all(|descriptor| match descriptor {
                PropertyDescriptor::Data { attr, .. }
                | PropertyDescriptor::Accessor { attr, .. } => !attr.configurable,
            })
}

/// The Reflect operations (§27.1) throw TypeError if `target` is not an
/// Object — and they do so BEFORE `ToPropertyKey(key)`, so a throwing key
/// conversion is never observed for a bad target.
fn reflect_require_object(target: &Value) -> Result<(), InterpError> {
    if crate::interp::obj_as_object(target).is_none() {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("Reflect: first argument must be an object")],
            "TypeError",
        )));
    }
    Ok(())
}

// ---- helpers --------------------------------------------------------------

fn arg_int(args: &[Value], i: usize) -> Option<i32> {
    args.get(i).and_then(|v| match v.data() {
        ValueData::Integer(n) => Some(*n),
        ValueData::Number(n) => Some(*n as i32),
        _ => None,
    })
}

fn arg_f64(args: &[Value], i: usize) -> Option<f64> {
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
fn value_eq_strict(a: &Value, b: &Value) -> bool {
    match (a.data(), b.data()) {
        (ValueData::Integer(x), ValueData::Integer(y)) => x == y,
        (ValueData::Number(x), ValueData::Number(y)) => x == y,
        (ValueData::Integer(x), ValueData::Number(y)) => (*x as f64) == *y,
        (ValueData::Number(x), ValueData::Integer(y)) => *x == (*y as f64),
        (ValueData::String(x), ValueData::String(y)) => x == y,
        (ValueData::Boolean(x), ValueData::Boolean(y)) => x == y,
        (ValueData::BigInt(x), ValueData::BigInt(y)) => x == y,
        (ValueData::Symbol(x), ValueData::Symbol(y)) => x.id == y.id,
        (ValueData::Object(x), ValueData::Object(y)) => std::rc::Rc::ptr_eq(x, y),
        (ValueData::Function(x), ValueData::Function(y)) => {
            std::rc::Rc::ptr_eq(&x.object, &y.object)
        }
        (ValueData::Generator(_, x), ValueData::Generator(_, y)) => std::rc::Rc::ptr_eq(x, y),
        (ValueData::Undefined, ValueData::Undefined) | (ValueData::Null, ValueData::Null) => true,
        _ => false,
    }
}

fn arr_find(this: &Value, args: &[Value]) -> Option<usize> {
    let target = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let len = array_len(this);
    (0..len).find(|&i| value_eq_strict(&array_get(this, i), &target))
}

fn arr_index_of_spec(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    from_right: bool,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    if len == 0 {
        return Ok(NativeResult::Value(Value::integer(-1)));
    }
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let n = match args.get(1) {
        None if from_right => len as f64 - 1.0,
        None => 0.0,
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
    };
    let len_i = len as i128;
    let mut index = if from_right {
        if n == f64::NEG_INFINITY {
            return Ok(NativeResult::Value(Value::integer(-1)));
        } else if n == f64::INFINITY {
            len_i - 1
        } else if n >= 0.0 {
            (n as i128).min(len_i - 1)
        } else {
            len_i + n as i128
        }
    } else if n == f64::INFINITY {
        return Ok(NativeResult::Value(Value::integer(-1)));
    } else if n == f64::NEG_INFINITY {
        0
    } else if n >= 0.0 {
        n as i128
    } else {
        (len_i + n as i128).max(0)
    };
    let step = if from_right { -1 } else { 1 };
    while index >= 0 && index < len_i {
        if let Some(element) = array_like_element(interp, module, &object, index as usize)? {
            if value_eq_strict(&element, &target) {
                return Ok(NativeResult::Value(array_length_value(index as usize)));
            }
        }
        index += step;
    }
    Ok(NativeResult::Value(Value::integer(-1)))
}

// ---- Array methods --------------------------------------------------------

fn arr_push(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    const MAX_SAFE_INTEGER: usize = 9_007_199_254_740_991;

    let (object, length) = array_like_object_and_length(interp, module, this)?;
    if args.len() > MAX_SAFE_INTEGER - length {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.push exceeds the maximum safe length",
        )));
    }
    let new_length = length + args.len();
    for (offset, value) in args.into_iter().enumerate() {
        set_property_or_throw(
            interp,
            module,
            &object,
            &array_index_value(length + offset),
            value,
        )?;
    }
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(array_length_value(new_length)))
}

fn arr_pop(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (object, length) = array_like_object_and_length(interp, module, this)?;
    if length == 0 {
        set_property_or_throw(
            interp,
            module,
            &object,
            &Value::string("length"),
            Value::integer(0),
        )?;
        return Ok(NativeResult::Value(Value::undefined()));
    }

    let new_length = length - 1;
    let key = array_index_value(new_length);
    let value = interp.get_property_value(module, &object, &key, &object)?;
    delete_property_or_throw(interp, module, &object, &key)?;
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(value))
}

fn arr_shift(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (object, length) = array_like_object_and_length(interp, module, this)?;
    if length == 0 {
        set_property_or_throw(
            interp,
            module,
            &object,
            &Value::string("length"),
            Value::integer(0),
        )?;
        return Ok(NativeResult::Value(Value::undefined()));
    }

    let first = interp.get_property_value(module, &object, &Value::string("0"), &object)?;
    for index in 1..length {
        let from = array_index_value(index);
        let to = array_index_value(index - 1);
        if interp.has_property_value(module, &object, &from)? {
            let value = interp.get_property_value(module, &object, &from, &object)?;
            set_property_or_throw(interp, module, &object, &to, value)?;
        } else {
            delete_property_or_throw(interp, module, &object, &to)?;
        }
    }
    delete_property_or_throw(interp, module, &object, &array_index_value(length - 1))?;
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(length - 1),
    )?;
    Ok(NativeResult::Value(first))
}

fn arr_unshift(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    const MAX_SAFE_INTEGER: usize = 9_007_199_254_740_991;

    let (object, length) = array_like_object_and_length(interp, module, this)?;
    let count = args.len();
    if count > MAX_SAFE_INTEGER - length {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.unshift exceeds the maximum safe length",
        )));
    }

    if count != 0 {
        for index in (0..length).rev() {
            let from = array_index_value(index);
            let to = array_index_value(index + count);
            if interp.has_property_value(module, &object, &from)? {
                let value = interp.get_property_value(module, &object, &from, &object)?;
                set_property_or_throw(interp, module, &object, &to, value)?;
            } else {
                delete_property_or_throw(interp, module, &object, &to)?;
            }
        }
        for (index, value) in args.into_iter().enumerate() {
            set_property_or_throw(interp, module, &object, &array_index_value(index), value)?;
        }
    }

    let new_length = length + count;
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(array_length_value(new_length)))
}

fn arr_join(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let sep = if args.is_empty() || args[0].is_undefined() {
        ",".to_string()
    } else {
        crate::interp::to_string_of_primitive(&interp.to_primitive(
            module,
            args[0].clone(),
            crate::interp::ToPrimitiveHint::String,
        )?)?
    };
    let len = array_len(this);
    let parts: Vec<String> = (0..len)
        .map(|i| {
            let v = array_get(this, i);
            if v.is_null() || v.is_undefined() {
                String::new()
            } else {
                to_string(&v)
            }
        })
        .collect();
    Ok(NativeResult::Value(Value::string(parts.join(&sep))))
}

fn is_concat_spreadable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<bool, InterpError> {
    if obj_as_object(value).is_none() {
        return Ok(false);
    }
    let spreadable = interp.get_property_value(
        module,
        value,
        &Value::symbol(js_runtime::value::JsSymbol::is_concat_spreadable()),
        value,
    )?;
    if !spreadable.is_undefined() {
        return Ok(spreadable.to_boolean());
    }
    interp.is_array_value(value)
}

fn array_proto_concat(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    const MAX_SAFE_INTEGER: usize = 9_007_199_254_740_991;

    let object = interp.to_object_value(this)?;
    let result = array_species_create(interp, module, &object, 0)?;
    let mut next_index = 0usize;
    for item in std::iter::once(object).chain(args) {
        if is_concat_spreadable(interp, module, &item)? {
            let length =
                interp.get_property_value(module, &item, &Value::string("length"), &item)?;
            let length = interp.to_length_value(module, length)?;
            if length > MAX_SAFE_INTEGER - next_index {
                return Err(InterpError::Throw(type_error_value(
                    "Array.prototype.concat result exceeds the maximum safe length",
                )));
            }
            for source_index in 0..length {
                let key = array_index_value(source_index);
                if interp.has_property_value(module, &item, &key)? {
                    let value = interp.get_property_value(module, &item, &key, &item)?;
                    create_index_data_property_or_throw(
                        interp, module, &result, next_index, value,
                    )?;
                }
                next_index += 1;
            }
        } else {
            if next_index >= MAX_SAFE_INTEGER {
                return Err(InterpError::Throw(type_error_value(
                    "Array.prototype.concat result exceeds the maximum safe length",
                )));
            }
            create_index_data_property_or_throw(interp, module, &result, next_index, item)?;
            next_index += 1;
        }
    }
    set_property_or_throw(
        interp,
        module,
        &result,
        &Value::string("length"),
        array_length_value(next_index),
    )?;
    Ok(NativeResult::Value(result))
}

fn arr_reverse(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (object, length) = array_like_object_and_length(interp, module, this)?;
    let middle = length / 2;
    for lower in 0..middle {
        let upper = length - lower - 1;
        let lower_key = array_index_value(lower);
        let upper_key = array_index_value(upper);
        let lower_exists = interp.has_property_value(module, &object, &lower_key)?;
        let lower_value = if lower_exists {
            Some(interp.get_property_value(module, &object, &lower_key, &object)?)
        } else {
            None
        };
        let upper_exists = interp.has_property_value(module, &object, &upper_key)?;
        let upper_value = if upper_exists {
            Some(interp.get_property_value(module, &object, &upper_key, &object)?)
        } else {
            None
        };
        match (lower_value, upper_value) {
            (Some(lower_value), Some(upper_value)) => {
                set_property_or_throw(interp, module, &object, &lower_key, upper_value)?;
                set_property_or_throw(interp, module, &object, &upper_key, lower_value)?;
            }
            (None, Some(upper_value)) => {
                set_property_or_throw(interp, module, &object, &lower_key, upper_value)?;
                delete_property_or_throw(interp, module, &object, &upper_key)?;
            }
            (Some(lower_value), None) => {
                delete_property_or_throw(interp, module, &object, &lower_key)?;
                set_property_or_throw(interp, module, &object, &upper_key, lower_value)?;
            }
            (None, None) => {}
        }
    }
    Ok(NativeResult::Value(object))
}

// ---- String methods -------------------------------------------------------

fn string_this_value(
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

fn string_value(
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

fn is_well_formed_utf16(units: &[u16]) -> bool {
    let mut index = 0;
    while index < units.len() {
        match units[index] {
            0xd800..=0xdbff
                if units
                    .get(index + 1)
                    .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit)) =>
            {
                index += 2;
            }
            0xd800..=0xdfff => return false,
            _ => index += 1,
        }
    }
    true
}

fn str_is_well_formed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "isWellFormed")?;
    Ok(NativeResult::Value(Value::boolean(is_well_formed_utf16(
        string.code_units(),
    ))))
}

fn str_to_well_formed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "toWellFormed")?;
    let units = string.code_units();
    let mut result = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        match units[index] {
            high @ 0xd800..=0xdbff
                if units
                    .get(index + 1)
                    .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit)) =>
            {
                result.push(high);
                result.push(units[index + 1]);
                index += 2;
            }
            0xd800..=0xdfff => {
                result.push(0xfffd);
                index += 1;
            }
            unit => {
                result.push(unit);
                index += 1;
            }
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(result),
    )))
}

fn str_normalize(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    use unicode_normalization::UnicodeNormalization;

    let string = string_this_value(interp, module, this, "normalize")?;
    let form = match args.first() {
        None => "NFC".to_string(),
        Some(value) if value.is_undefined() => "NFC".to_string(),
        Some(value) => string_value(interp, module, value.clone())?.to_string(),
    };
    if !matches!(form.as_str(), "NFC" | "NFD" | "NFKC" | "NFKD") {
        return Err(InterpError::Throw(range_error_value(
            "invalid Unicode normalization form",
        )));
    }

    let mut result = Vec::with_capacity(string.len());
    let mut scalar_run = String::new();
    let flush_run = |run: &mut String, output: &mut Vec<u16>| {
        let normalized: String = match form.as_str() {
            "NFC" => run.nfc().collect(),
            "NFD" => run.nfd().collect(),
            "NFKC" => run.nfkc().collect(),
            "NFKD" => run.nfkd().collect(),
            _ => unreachable!(),
        };
        output.extend(normalized.encode_utf16());
        run.clear();
    };
    for decoded in std::char::decode_utf16(string.code_units().iter().copied()) {
        match decoded {
            Ok(character) => scalar_run.push(character),
            Err(error) => {
                flush_run(&mut scalar_run, &mut result);
                result.push(error.unpaired_surrogate());
            }
        }
    }
    flush_run(&mut scalar_run, &mut result);
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(result),
    )))
}

fn str_change_case(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    upper: bool,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(
        interp,
        module,
        this,
        if upper { "toUpperCase" } else { "toLowerCase" },
    )?;
    let characters: Vec<Result<char, u16>> =
        std::char::decode_utf16(string.code_units().iter().copied())
            .map(|decoded| decoded.map_err(|error| error.unpaired_surrogate()))
            .collect();
    let mut units = Vec::new();
    for (index, decoded) in characters.iter().enumerate() {
        match decoded {
            Ok('\u{03a3}') if !upper && final_sigma_context(&characters, index) => {
                units.push(0x03c2);
            }
            Ok(character) => {
                let mapped: String = if upper {
                    character.to_uppercase().collect()
                } else {
                    character.to_lowercase().collect()
                };
                units.extend(mapped.encode_utf16());
            }
            Err(surrogate) => units.push(*surrogate),
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

fn final_sigma_context(characters: &[Result<char, u16>], index: usize) -> bool {
    let preceded_by_cased = characters[..index]
        .iter()
        .rev()
        .filter_map(|character| character.as_ref().ok().copied())
        .find(|character| !is_case_ignorable(*character))
        .is_some_and(is_cased);
    let followed_by_cased = characters[index + 1..]
        .iter()
        .filter_map(|character| character.as_ref().ok().copied())
        .find(|character| !is_case_ignorable(*character))
        .is_some_and(is_cased);
    preceded_by_cased && !followed_by_cased
}

fn is_cased(character: char) -> bool {
    character.is_lowercase() || character.is_uppercase()
}

fn is_case_ignorable(character: char) -> bool {
    use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
    matches!(
        character.general_category(),
        GeneralCategory::NonspacingMark
            | GeneralCategory::EnclosingMark
            | GeneralCategory::Format
            | GeneralCategory::ModifierLetter
            | GeneralCategory::ModifierSymbol
    ) || matches!(
        character,
        '\u{0027}'
            | '\u{002e}'
            | '\u{003a}'
            | '\u{00b7}'
            | '\u{02bc}'
            | '\u{05f4}'
            | '\u{2019}'
            | '\u{2027}'
    )
}

fn str_trim(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    trim_start: bool,
    trim_end: bool,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "trim")?;
    let is_space = |unit: u16| {
        char::from_u32(u32::from(unit)).is_some_and(js_runtime::value::is_str_white_space)
    };
    let mut start = 0;
    let mut end = string.len();
    if trim_start {
        while start < end && is_space(string.code_units()[start]) {
            start += 1;
        }
    }
    if trim_end {
        while end > start && is_space(string.code_units()[end - 1]) {
            end -= 1;
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(string.code_units()[start..end].to_vec()),
    )))
}

fn str_char_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "charAt")?;
    let index = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let value = if index < 0.0 || index >= string.len() as f64 {
        Value::string("")
    } else {
        Value::string(JsString::from_code_units(vec![
            string.code_units()[index as usize],
        ]))
    };
    Ok(NativeResult::Value(value))
}

fn str_char_code_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "charCodeAt")?;
    let index = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let value = if index < 0.0 || index >= string.len() as f64 {
        Value::number(f64::NAN)
    } else {
        Value::integer(string.code_units()[index as usize] as i32)
    };
    Ok(NativeResult::Value(value))
}

fn string_slice_index(index: f64, length: usize) -> usize {
    if index == f64::NEG_INFINITY {
        0
    } else if index < 0.0 {
        (length as f64 + index).max(0.0) as usize
    } else if index == f64::INFINITY {
        length
    } else {
        index.min(length as f64) as usize
    }
}

fn str_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "slice")?;
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let end = match args.get(1) {
        Some(value) if !value.is_undefined() => {
            to_integer_or_infinity(interp, module, value.clone())?
        }
        _ => string.len() as f64,
    };
    let from = string_slice_index(start, string.len());
    let to = string_slice_index(end, string.len());
    let units = if from < to {
        string.code_units()[from..to].to_vec()
    } else {
        Vec::new()
    };
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

fn str_substring(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "substring")?;
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let end = match args.get(1) {
        Some(value) if !value.is_undefined() => {
            to_integer_or_infinity(interp, module, value.clone())?
        }
        _ => string.len() as f64,
    };
    let clamp = |index: f64| {
        if index <= 0.0 {
            0
        } else if index >= string.len() as f64 {
            string.len()
        } else {
            index as usize
        }
    };
    let (mut from, mut to) = (clamp(start), clamp(end));
    if from > to {
        std::mem::swap(&mut from, &mut to);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(string.code_units()[from..to].to_vec()),
    )))
}

fn string_search_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Vec<u16>, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    Ok(crate::interp::to_string_of_primitive(&primitive)?
        .encode_utf16()
        .collect())
}

fn string_position(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<&Value>,
    default: usize,
    nan_default: usize,
    length: usize,
) -> Result<usize, InterpError> {
    let Some(value) = value else {
        return Ok(default);
    };
    let primitive = interp.to_primitive(
        module,
        value.clone(),
        crate::interp::ToPrimitiveHint::Number,
    )?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if number.is_nan() {
        return Ok(nan_default);
    }
    let position = if number == 0.0 { 0.0 } else { number.trunc() };
    Ok(if position <= 0.0 {
        0
    } else if position >= length as f64 {
        length
    } else {
        position as usize
    })
}

fn str_index_of(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    from_end: bool,
    reject_regexp: bool,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String search receiver is null or undefined",
        )));
    }
    let haystack = string_search_value(interp, module, this.clone())?;
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if reject_regexp && is_regexp(interp, module, &search)? {
        return Err(InterpError::Throw(type_error_value(
            "first argument must not be a regular expression",
        )));
    }
    let needle = string_search_value(interp, module, search)?;
    let start = string_position(
        interp,
        module,
        args.get(1),
        if from_end { haystack.len() } else { 0 },
        if from_end { haystack.len() } else { 0 },
        haystack.len(),
    )?;
    let result = if needle.len() > haystack.len() {
        None
    } else if from_end {
        let latest = start.min(haystack.len() - needle.len());
        (0..=latest)
            .rev()
            .find(|&index| haystack[index..].starts_with(&needle))
    } else {
        (start..=haystack.len() - needle.len())
            .find(|&index| haystack[index..].starts_with(&needle))
    };
    Ok(NativeResult::Value(Value::integer(
        result.map_or(-1, |index| index as i32),
    )))
}

const MAX_STRING_CODE_UNITS: usize = 1 << 24;

fn str_repeat(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "repeat")?;
    let count = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if count < 0.0 || count == f64::INFINITY {
        return Err(InterpError::Throw(range_error_value(
            "String repeat count must be finite and non-negative",
        )));
    }
    let count = count as usize;
    let length = string
        .len()
        .checked_mul(count)
        .filter(|length| *length <= MAX_STRING_CODE_UNITS)
        .ok_or_else(|| InterpError::Throw(range_error_value("repeated string is too large")))?;
    let mut units = Vec::new();
    units
        .try_reserve_exact(length)
        .map_err(|_| InterpError::Throw(range_error_value("repeated string is too large")))?;
    for _ in 0..count {
        units.extend_from_slice(string.code_units());
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

fn str_split(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    array_proto: Option<Value>,
    dispatch_symbol: bool,
) -> Result<Value, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.split called on null or undefined",
        )));
    }
    let separator = args.first().cloned().unwrap_or_else(Value::undefined);
    if dispatch_symbol && !separator.is_nullish() && separator.is_object() {
        if let Some(splitter) = get_method(
            interp,
            module,
            &separator,
            js_runtime::value::JsSymbol::split(),
        )? {
            return interp.call_value(
                module,
                splitter,
                vec![
                    this.clone(),
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                ],
                separator,
            );
        }
    }
    let input = to_string(&string_coerce(interp, module, this.clone())?);
    let limit = match args.get(1) {
        Some(value) if !value.is_undefined() => {
            let numeric = interp.to_numeric(module, value.clone())?;
            match numeric.data() {
                ValueData::BigInt(_) => {
                    return Err(InterpError::Throw(type_error_value(
                        "cannot convert BigInt to a number",
                    )))
                }
                ValueData::Integer(value) => {
                    (*value as f64).trunc().rem_euclid(4_294_967_296.0) as usize
                }
                ValueData::Number(value) if !value.is_finite() || *value == 0.0 => 0,
                ValueData::Number(value) => value.trunc().rem_euclid(4_294_967_296.0) as usize,
                _ => unreachable!("ToNumeric returned a non-numeric value"),
            }
        }
        _ => u32::MAX as usize,
    };
    let separator_text = if separator.is_undefined() {
        None
    } else {
        Some(to_string(&string_coerce(
            interp,
            module,
            separator.clone(),
        )?))
    };
    if limit == 0 {
        return Ok(make_array(Vec::new(), array_proto));
    }
    if separator.is_undefined() {
        return Ok(make_array(vec![Value::string(input)], array_proto));
    }
    let sep = separator_text.expect("non-RegExp separator was converted before limit");
    if sep.is_empty() {
        // Split into characters.
        let mut parts: Vec<_> = input
            .encode_utf16()
            .map(|unit| Value::string(JsString::from_code_units(vec![unit])))
            .collect();
        parts.truncate(limit);
        return Ok(make_array(parts, array_proto));
    }
    let mut parts: Vec<Value> = input.split(&sep).map(Value::string).collect();
    parts.truncate(limit);
    Ok(make_array(parts, array_proto))
}

fn str_concat(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "concat")?;
    let mut units = string.code_units().to_vec();
    for argument in args {
        let converted = string_value(interp, module, argument.clone())?;
        units.extend_from_slice(converted.code_units());
        if units.len() > MAX_STRING_CODE_UNITS {
            return Err(InterpError::Throw(range_error_value(
                "concatenated string is too large",
            )));
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

// ---- sort / flat / fill / at (Array) --------------------------------------

fn arr_sort(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let has_cmp = !args.is_empty() && !args[0].is_undefined();
    let cmp = args.get(0).cloned();
    let len = array_len(this);
    let mut vals: Vec<Value> = (0..len).map(|i| array_get(this, i)).collect();
    if let Some(cmp) = cmp {
        if has_cmp {
            vals = stable_sort_with_compare(interp, module, vals, &cmp)?;
        }
    } else {
        // Default: lexicographic by string coercion.
        vals.sort_by(|a, b| to_string(a).cmp(&to_string(b)));
    }
    // Write sorted values back into the array, in place.
    if let ValueData::Object(o) = this.data() {
        let mut b = o.borrow_mut();
        for (i, v) in vals.into_iter().enumerate() {
            b.properties.insert(
                i.to_string(),
                js_runtime::object::PropertyDescriptor::data(v),
            );
        }
    }
    Ok(NativeResult::Value(this.clone()))
}

fn stable_sort_with_compare(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    values: Vec<Value>,
    compare: &Value,
) -> Result<Vec<Value>, InterpError> {
    if values.len() < 2 {
        return Ok(values);
    }
    let middle = values.len() / 2;
    let left = stable_sort_with_compare(interp, module, values[..middle].to_vec(), compare)?;
    let right = stable_sort_with_compare(interp, module, values[middle..].to_vec(), compare)?;
    let mut merged = Vec::with_capacity(values.len());
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left.len() && right_index < right.len() {
        let result = interp.call_value(
            module,
            compare.clone(),
            vec![right[right_index].clone(), left[left_index].clone()],
            Value::undefined(),
        )?;
        let primitive =
            interp.to_primitive(module, result, crate::interp::ToPrimitiveHint::Number)?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let right_precedes = match number.data() {
            ValueData::Integer(value) => *value < 0,
            ValueData::Number(value) => *value < 0.0,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        if right_precedes {
            merged.push(right[right_index].clone());
            right_index += 1;
        } else {
            merged.push(left[left_index].clone());
            left_index += 1;
        }
    }
    merged.extend_from_slice(&left[left_index..]);
    merged.extend_from_slice(&right[right_index..]);
    Ok(merged)
}

fn arr_flat(this: &Value, args: Vec<Value>, array_proto: Option<Value>) -> Value {
    let depth = arg_int(&args, 0).unwrap_or(1).max(0) as usize;
    fn flatten(vals: &[Value], depth: usize, out: &mut Vec<Value>) {
        for v in vals {
            if depth > 0 && matches!(v.data(), ValueData::Object(o) if o.borrow().is_exotic_array) {
                let len = array_len(v);
                let sub: Vec<Value> = (0..len).map(|i| array_get(v, i)).collect();
                flatten(&sub, depth - 1, out);
            } else {
                out.push(v.clone());
            }
        }
    }
    let len = array_len(this);
    let vals: Vec<Value> = (0..len).map(|i| array_get(this, i)).collect();
    let mut out = Vec::new();
    flatten(&vals, depth, &mut out);
    make_array(out, array_proto)
}

fn arr_fill(this: &Value, args: Vec<Value>) -> Value {
    let value = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let len = array_len(this);
    let start = arg_int(&args, 1).unwrap_or(0).max(0) as usize;
    let end = arg_int(&args, 2)
        .map(|e| (e.max(0) as usize).min(len))
        .unwrap_or(len);
    if let ValueData::Object(o) = this.data() {
        let mut b = o.borrow_mut();
        for i in start..end {
            b.properties.insert(
                i.to_string(),
                js_runtime::object::PropertyDescriptor::data(value.clone()),
            );
        }
    }
    this.clone()
}

fn arr_at(this: &Value, args: Vec<Value>) -> Value {
    let len = array_len(this) as isize;
    let i = arg_int(&args, 0).unwrap_or(0) as isize;
    let idx = if i < 0 { len + i } else { i };
    if idx >= 0 && idx < len {
        array_get(this, idx as usize)
    } else {
        Value::undefined()
    }
}

// ---- pad / starts / ends / replace / at (String) -------------------------

fn str_pad(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    is_start: bool,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(
        interp,
        module,
        this,
        if is_start { "padStart" } else { "padEnd" },
    )?;
    let target = interp.to_length_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if target <= string.len() {
        return Ok(NativeResult::Value(Value::string(string)));
    }
    if target > MAX_STRING_CODE_UNITS {
        return Err(InterpError::Throw(range_error_value(
            "padded string is too large",
        )));
    }
    let fill = match args.get(1) {
        None => JsString::from(" "),
        Some(value) if value.is_undefined() => JsString::from(" "),
        Some(value) => string_value(interp, module, value.clone())?,
    };
    if fill.is_empty() {
        return Ok(NativeResult::Value(Value::string(string)));
    }
    let needed = target - string.len();
    let mut filler = Vec::with_capacity(needed);
    while filler.len() < needed {
        let remaining = needed - filler.len();
        let take = remaining.min(fill.len());
        filler.extend_from_slice(&fill.code_units()[..take]);
    }
    let mut units = Vec::with_capacity(target);
    if is_start {
        units.extend(filler);
        units.extend_from_slice(string.code_units());
    } else {
        units.extend_from_slice(string.code_units());
        units.extend(filler);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

fn str_starts_ends(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    is_starts: bool,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String search receiver is null or undefined",
        )));
    }
    let haystack = string_search_value(interp, module, this.clone())?;
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if is_regexp(interp, module, &search)? {
        return Err(InterpError::Throw(type_error_value(
            "first argument must not be a regular expression",
        )));
    }
    let needle = string_search_value(interp, module, search)?;
    let position = string_position(
        interp,
        module,
        args.get(1),
        if is_starts { 0 } else { haystack.len() },
        0,
        haystack.len(),
    )?;
    let matches = if is_starts {
        haystack
            .get(position..position.saturating_add(needle.len()))
            .is_some_and(|candidate| candidate == needle)
    } else {
        let start = position.saturating_sub(needle.len());
        position >= needle.len() && haystack.get(start..position) == Some(needle.as_slice())
    };
    Ok(NativeResult::Value(Value::boolean(matches)))
}

/// `String.prototype.replace(search, replacement)` — supports:
/// - string pattern (first occurrence) and RegExp pattern (global if `/g`),
/// - string replacement with `$& $1..$9 $<name> $$` substitution, and
/// - function replacement `fn(match, p1, p2, …, offset, string)`.
fn str_replace(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.replace called on null or undefined",
        )));
    }
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if !search.is_nullish() && search.is_object() {
        if let Some(replacer) = get_method(
            interp,
            module,
            &search,
            js_runtime::value::JsSymbol::replace(),
        )? {
            return interp
                .call_value(
                    module,
                    replacer,
                    vec![
                        this.clone(),
                        args.get(1).cloned().unwrap_or_else(Value::undefined),
                    ],
                    search,
                )
                .map(NativeResult::Value);
        }
    }
    str_replace_impl(interp, module, this, args)
}

fn str_replace_impl(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let this_primitive =
        interp.to_primitive(module, this.clone(), crate::interp::ToPrimitiveHint::String)?;
    let s = crate::interp::to_string_of_primitive(&this_primitive)?;
    let search = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let repl = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let is_fn = interp.is_callable_value(&repl)?;

    // ---- String pattern: replace the first occurrence. ----
    let search_primitive =
        interp.to_primitive(module, search, crate::interp::ToPrimitiveHint::String)?;
    let needle = crate::interp::to_string_of_primitive(&search_primitive)?;
    let replacement_text = if is_fn {
        None
    } else {
        Some(string_value(interp, module, repl.clone())?.to_string())
    };
    if let Some(idx) = s.find(&needle) {
        let end = idx + needle.len();
        let replacement = if is_fn {
            let r = interp.call_value(
                module,
                repl,
                vec![
                    Value::string(needle.clone()),
                    Value::integer(idx as i32),
                    Value::string(s.clone()),
                ],
                Value::undefined(),
            )?;
            string_value(interp, module, r)?.to_string()
        } else {
            let m = crate::regex::RegexMatch {
                captures: vec![Some((idx, end))],
                captures_utf16: vec![Some((
                    byte_index_to_utf16(&s, idx),
                    byte_index_to_utf16(&s, end),
                ))],
            };
            substitute_replacement(replacement_text.as_deref().unwrap(), &s, &m, None)
        };
        let mut out = String::with_capacity(s.len() + replacement.len());
        out.push_str(&s[..idx]);
        out.push_str(&replacement);
        out.push_str(&s[end..]);
        Ok(NativeResult::Value(Value::string(out)))
    } else {
        Ok(NativeResult::Value(Value::string(s)))
    }
}

fn regexp_symbol_replace(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !regexp.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@replace receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let replacement = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let replacement_is_function = interp.is_callable_value(&replacement)?;
    let replacement_text = if replacement_is_function {
        None
    } else {
        Some(string_value(interp, module, replacement.clone())?)
    };

    let flags = interp.get_property_value(module, regexp, &Value::string("flags"), regexp)?;
    let flags = string_value(interp, module, flags)?;
    let global = flags.as_str().contains('g');
    let full_unicode = flags.as_str().contains('u') || flags.as_str().contains('v');
    if global {
        set_regexp_last_index(interp, module, regexp, Value::integer(0))?;
    }

    // RegExp.prototype[@@replace] first collects every result. Replacer calls
    // and result-property coercions happen only after RegExpExec is exhausted.
    let mut results = Vec::new();
    loop {
        let result = regexp_exec_value(interp, module, regexp, &input)?;
        if result.is_null() {
            break;
        }
        if global {
            let matched =
                interp.get_property_value(module, &result, &Value::string("0"), &result)?;
            let matched = string_value(interp, module, matched)?;
            if matched.is_empty() {
                let last = interp.get_property_value(
                    module,
                    regexp,
                    &Value::string("lastIndex"),
                    regexp,
                )?;
                let last = interp.to_length_value(module, last)?;
                let next = advance_string_index(&input, last, full_unicode);
                set_regexp_last_index(interp, module, regexp, length_value(next))?;
            }
        }
        results.push(result);
        if !global {
            break;
        }
    }

    let mut output = Vec::new();
    let mut next_source_position = 0usize;
    for result in results {
        let matched = interp.get_property_value(module, &result, &Value::string("0"), &result)?;
        let matched_text = string_value(interp, module, matched.clone())?;
        let index = interp.get_property_value(module, &result, &Value::string("index"), &result)?;
        let position_utf16 = interp.to_length_value(module, index)?;
        let position = position_utf16.min(input.len());
        let length =
            interp.get_property_value(module, &result, &Value::string("length"), &result)?;
        let capture_count = interp.to_length_value(module, length)?.saturating_sub(1);
        let mut captures = Vec::with_capacity(capture_count);
        for index in 1..=capture_count {
            let capture = interp.get_property_value(
                module,
                &result,
                &Value::string(index.to_string()),
                &result,
            )?;
            captures.push(if capture.is_undefined() {
                None
            } else {
                Some(string_value(interp, module, capture)?)
            });
        }
        let groups =
            interp.get_property_value(module, &result, &Value::string("groups"), &result)?;
        let groups = if replacement_is_function || groups.is_undefined() {
            groups
        } else {
            interp.to_object(&groups)?
        };
        if position < next_source_position {
            continue;
        }
        output.extend_from_slice(&input.code_units()[next_source_position..position]);
        if replacement_is_function {
            let mut args = vec![Value::string(matched_text.clone())];
            args.extend(captures.iter().map(|capture| {
                capture
                    .as_ref()
                    .map(|value| Value::string(value.clone()))
                    .unwrap_or_else(Value::undefined)
            }));
            args.push(Value::integer(position_utf16.min(i32::MAX as usize) as i32));
            args.push(Value::string(input.clone()));
            if !groups.is_undefined() {
                args.push(groups.clone());
            }
            let value = interp.call_value(module, replacement.clone(), args, Value::undefined())?;
            output.extend_from_slice(string_value(interp, module, value)?.code_units());
        } else {
            let substituted = substitute_replacement_values(
                interp,
                module,
                replacement_text.as_ref().unwrap(),
                &input,
                position,
                &matched_text,
                &captures,
                &groups,
            )?;
            output.extend_from_slice(substituted.code_units());
        }
        next_source_position = position.saturating_add(matched_text.len()).min(input.len());
    }
    output.extend_from_slice(&input.code_units()[next_source_position..]);
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(output),
    )))
}

#[allow(clippy::too_many_arguments)]
fn substitute_replacement_values(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    replacement: &JsString,
    input: &JsString,
    position: usize,
    matched: &JsString,
    captures: &[Option<JsString>],
    groups: &Value,
) -> Result<JsString, InterpError> {
    let chars = replacement.code_units();
    let mut output = Vec::new();
    let mut cursor = 0usize;
    while cursor < chars.len() {
        if chars[cursor] != b'$' as u16 || cursor + 1 == chars.len() {
            output.push(chars[cursor]);
            cursor += 1;
            continue;
        }
        match char::from_u32(u32::from(chars[cursor + 1])) {
            Some('$') => {
                output.push(b'$' as u16);
                cursor += 2;
            }
            Some('&') => {
                output.extend_from_slice(matched.code_units());
                cursor += 2;
            }
            Some('`') => {
                output.extend_from_slice(&input.code_units()[..position]);
                cursor += 2;
            }
            Some('\'') => {
                output.extend_from_slice(
                    &input.code_units()[position.saturating_add(matched.len()).min(input.len())..],
                );
                cursor += 2;
            }
            Some('<') if !groups.is_undefined() => {
                let mut end = cursor + 2;
                while end < chars.len() && chars[end] != b'>' as u16 {
                    end += 1;
                }
                if end == chars.len() {
                    output.push(b'$' as u16);
                    cursor += 1;
                    continue;
                }
                let name = String::from_utf16_lossy(&chars[cursor + 2..end]);
                let value =
                    interp.get_property_value(module, groups, &Value::string(name), groups)?;
                if !value.is_undefined() {
                    output.extend_from_slice(string_value(interp, module, value)?.code_units());
                }
                cursor = end + 1;
            }
            Some(digit) if digit.is_ascii_digit() => {
                let mut digit_count = usize::from(chars.get(cursor + 2).is_some_and(|unit| {
                    char::from_u32(u32::from(*unit)).is_some_and(|next| next.is_ascii_digit())
                })) + 1;
                let mut group = if digit_count == 2 {
                    (char::from_u32(u32::from(chars[cursor + 1]))
                        .unwrap()
                        .to_digit(10)
                        .unwrap()
                        * 10
                        + char::from_u32(u32::from(chars[cursor + 2]))
                            .unwrap()
                            .to_digit(10)
                            .unwrap()) as usize
                } else {
                    digit.to_digit(10).unwrap() as usize
                };
                if group > captures.len() && digit_count == 2 {
                    digit_count = 1;
                    group = digit.to_digit(10).unwrap() as usize;
                }
                if (1..=captures.len()).contains(&group) {
                    if let Some(value) = &captures[group - 1] {
                        output.extend_from_slice(value.code_units());
                    }
                } else {
                    output.push(b'$' as u16);
                    output.extend_from_slice(&chars[cursor + 1..cursor + 1 + digit_count]);
                }
                cursor += 1 + digit_count;
            }
            _ => {
                output.push(b'$' as u16);
                cursor += 1;
            }
        }
    }
    Ok(JsString::from_code_units(output))
}

fn str_replace_all(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.replaceAll called on null or undefined",
        )));
    }
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if !search.is_nullish() && search.is_object() {
        if is_regexp(interp, module, &search)? {
            let flags =
                interp.get_property_value(module, &search, &Value::string("flags"), &search)?;
            if flags.is_nullish() {
                return Err(InterpError::Throw(type_error_value(
                    "RegExp flags are null or undefined",
                )));
            }
            let flags = string_value(interp, module, flags)?;
            if !flags.contains('g') {
                return Err(InterpError::Throw(type_error_value(
                    "String.prototype.replaceAll requires a global RegExp",
                )));
            }
        }
        if let Some(replacer) = get_method(
            interp,
            module,
            &search,
            js_runtime::value::JsSymbol::replace(),
        )? {
            return interp
                .call_value(
                    module,
                    replacer,
                    vec![
                        this.clone(),
                        args.get(1).cloned().unwrap_or_else(Value::undefined),
                    ],
                    search,
                )
                .map(NativeResult::Value);
        }
    }

    let input = string_value(interp, module, this.clone())?.to_string();
    let needle = string_value(interp, module, search)?.to_string();
    let replacement = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let is_fn = interp.is_callable_value(&replacement)?;
    let replacement_text = if is_fn {
        None
    } else {
        Some(string_value(interp, module, replacement.clone())?.to_string())
    };
    let mut output = String::new();
    let mut cursor = 0usize;
    loop {
        let found = if needle.is_empty() {
            Some(cursor)
        } else {
            input[cursor..].find(&needle).map(|offset| cursor + offset)
        };
        let Some(start) = found else {
            break;
        };
        let end = start + needle.len();
        output.push_str(&input[cursor..start]);
        if is_fn {
            let value = interp.call_value(
                module,
                replacement.clone(),
                vec![
                    Value::string(needle.clone()),
                    Value::integer(byte_index_to_utf16(&input, start) as i32),
                    Value::string(input.clone()),
                ],
                Value::undefined(),
            )?;
            output.push_str(&string_value(interp, module, value)?);
        } else {
            let matched = crate::regex::RegexMatch {
                captures: vec![Some((start, end))],
                captures_utf16: vec![Some((
                    byte_index_to_utf16(&input, start),
                    byte_index_to_utf16(&input, end),
                ))],
            };
            output.push_str(&substitute_replacement(
                replacement_text.as_deref().unwrap(),
                &input,
                &matched,
                None,
            ));
        }
        cursor = end;
        if needle.is_empty() {
            if cursor == input.len() {
                break;
            }
            let next = input[cursor..]
                .char_indices()
                .nth(1)
                .map_or(input.len(), |(offset, _)| cursor + offset);
            output.push_str(&input[cursor..next]);
            cursor = next;
        }
    }
    output.push_str(&input[cursor..]);
    Ok(NativeResult::Value(Value::string(output)))
}

/// Which `get %RegExpPrototype%.<name>` slot a brand-checked getter exposes.
/// (`flags` is NOT here — it is the generic string-composition getter, see
/// [`regexp_flags_getter`], not a brand-checked internal-slot read.)
enum RegExpSlotField {
    Source,
    Global,
    HasIndices,
    IgnoreCase,
    Multiline,
    DotAll,
    Unicode,
    UnicodeSets,
    Sticky,
}

/// `EscapeRegExpPattern` (ECMA-262 22.2.5.4): escape `/` and LineTerminators so
/// that concatenating `/`, the result, and `/` re-parses as an equivalent
/// RegExp literal. `\` is NOT escaped — it is already a legal pattern escape in
/// `[[OriginalSource]]` and doubling it would change the matcher semantics.
/// Operates on UTF-16 code units (lone surrogates are copied verbatim).
fn escape_regexp_pattern(pattern: &JsString) -> JsString {
    let mut out: Vec<u16> = Vec::with_capacity(pattern.len());
    for &cu in pattern.code_units() {
        match cu {
            0x002F => out.extend_from_slice(&[0x005C, 0x002F]),
            0x000A => out.extend_from_slice(&[0x005C, b'n' as u16]),
            0x000D => out.extend_from_slice(&[0x005C, b'r' as u16]),
            0x2028 => out.extend_from_slice(&[
                0x005C,
                b'u' as u16,
                b'2' as u16,
                b'0' as u16,
                b'2' as u16,
                b'8' as u16,
            ]),
            0x2029 => out.extend_from_slice(&[
                0x005C,
                b'u' as u16,
                b'2' as u16,
                b'0' as u16,
                b'2' as u16,
                b'9' as u16,
            ]),
            c => out.push(c),
        }
    }
    JsString::from_code_units(out)
}

/// `RegExp.escape` and `EncodeForRegExpEscape` (ECMA-262 22.2.5.1).
/// Operates directly on UTF-16 so lone surrogates remain distinguishable from
/// supplementary code points represented by valid surrogate pairs.
fn regexp_escape(args: &[Value]) -> Result<Value, InterpError> {
    let Some(ValueData::String(string)) = args.first().map(Value::data) else {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.escape requires a string",
        )));
    };
    let units = string.code_units();
    let mut output = Vec::with_capacity(units.len());
    let mut index = 0;
    let mut first = true;
    while index < units.len() {
        let unit = units[index];
        let pair = (0xd800..=0xdbff).contains(&unit)
            && units
                .get(index + 1)
                .is_some_and(|trail| (0xdc00..=0xdfff).contains(trail));
        if pair {
            output.push(unit);
            output.push(units[index + 1]);
            index += 2;
            first = false;
            continue;
        }

        if first
            && ((b'0' as u16..=b'9' as u16).contains(&unit)
                || (b'a' as u16..=b'z' as u16).contains(&unit)
                || (b'A' as u16..=b'Z' as u16).contains(&unit))
        {
            push_hex_escape(&mut output, unit);
        } else if matches!(
            unit,
            0x005e // ^
                | 0x0024 // $
                | 0x005c // \
                | 0x002e // .
                | 0x002a // *
                | 0x002b // +
                | 0x003f // ?
                | 0x0028 // (
                | 0x0029 // )
                | 0x005b // [
                | 0x005d // ]
                | 0x007b // {
                | 0x007d // }
                | 0x007c // |
                | 0x002f // /
        ) {
            output.extend_from_slice(&[0x005c, unit]);
        } else if let Some(control) = match unit {
            0x0009 => Some(b't'),
            0x000a => Some(b'n'),
            0x000b => Some(b'v'),
            0x000c => Some(b'f'),
            0x000d => Some(b'r'),
            _ => None,
        } {
            output.extend_from_slice(&[0x005c, u16::from(control)]);
        } else if matches!(
            unit,
            0x002c
                | 0x002d
                | 0x003d
                | 0x003c
                | 0x003e
                | 0x0023
                | 0x0026
                | 0x0021
                | 0x0025
                | 0x003a
                | 0x003b
                | 0x0040
                | 0x007e
                | 0x0027
                | 0x0060
                | 0x0022
        ) || regexp_escape_whitespace(unit)
            || (0xd800..=0xdfff).contains(&unit)
        {
            if unit <= 0x00ff {
                push_hex_escape(&mut output, unit);
            } else {
                push_unicode_escape(&mut output, unit);
            }
        } else {
            output.push(unit);
        }
        index += 1;
        first = false;
    }
    Ok(Value::string(JsString::from_code_units(output)))
}

fn push_hex_escape(output: &mut Vec<u16>, unit: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    output.extend_from_slice(&[
        0x005c,
        u16::from(b'x'),
        u16::from(HEX[((unit >> 4) & 0x0f) as usize]),
        u16::from(HEX[(unit & 0x0f) as usize]),
    ]);
}

fn push_unicode_escape(output: &mut Vec<u16>, unit: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    output.extend_from_slice(&[0x005c, u16::from(b'u')]);
    for shift in [12, 8, 4, 0] {
        output.push(u16::from(HEX[((unit >> shift) & 0x0f) as usize]));
    }
}

fn regexp_escape_whitespace(unit: u16) -> bool {
    matches!(
        unit,
        0x0009..=0x000d
            | 0x0020
            | 0x00a0
            | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
            | 0xfeff
    )
}

/// Brand-checked body of every `get %RegExpPrototype%.<name>` accessor except
/// `flags` (ECMA-262 22.2.5): read the receiver's `[[OriginalSource]]` /
/// `[[OriginalFlags]]` internal slot, throwing a TypeError for a non-RegExp
/// receiver — except `%RegExpPrototype%` itself, which returns the sentinel
/// (`"(?:)"` for source, `undefined` for the boolean flags).
fn regexp_slot_getter(
    interp: &Interpreter,
    this: &Value,
    field: RegExpSlotField,
) -> Result<Value, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp getter requires an object receiver",
        )));
    }
    if let ValueData::Object(object) = this.data() {
        if let Some(regexp) = &object.borrow().regexp {
            let flags = &regexp.flags;
            return Ok(match field {
                RegExpSlotField::Source => Value::string(if regexp.pattern.is_empty() {
                    JsString::from("(?:)")
                } else {
                    escape_regexp_pattern(&regexp.pattern)
                }),
                RegExpSlotField::Global => Value::boolean(flags.contains('g')),
                RegExpSlotField::HasIndices => Value::boolean(flags.contains('d')),
                RegExpSlotField::IgnoreCase => Value::boolean(flags.contains('i')),
                RegExpSlotField::Multiline => Value::boolean(flags.contains('m')),
                RegExpSlotField::DotAll => Value::boolean(flags.contains('s')),
                RegExpSlotField::Unicode => Value::boolean(flags.contains('u')),
                RegExpSlotField::UnicodeSets => Value::boolean(flags.contains('v')),
                RegExpSlotField::Sticky => Value::boolean(flags.contains('y')),
            });
        }
    }
    if let Some(proto) = interp.regexp_prototype() {
        if same_object(this, &proto) {
            return Ok(match field {
                RegExpSlotField::Source => Value::string("(?:)"),
                _ => Value::undefined(),
            });
        }
    }
    Err(InterpError::Throw(type_error_value(
        "RegExp getter receiver has no [[OriginalFlags]] internal slot",
    )))
}

/// `get RegExp.prototype.flags` (ECMA-262 22.2.5.13): the GENERIC composition
/// getter. It performs no internal-slot brand check — only `Type(R) is Object`
/// — then reads `hasIndices`/`global`/`ignoreCase`/`multiline`/`dotAll`/
/// `unicode`/`sticky` via observable `Get` and concatenates the truthy ones in
/// that fixed order (`d g i m s u y`). This is what makes
/// `Object.defineProperty(RegExp.prototype, "flags", { get: … })` observable
/// inside `String.prototype.matchAll`, and lets `get.call({ dotAll: 1 })`
/// produce `"s"`.
fn regexp_flags_getter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<Value, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.prototype.flags getter requires an object receiver",
        )));
    }
    let mut result = String::new();
    for (name, ch) in [
        ("hasIndices", 'd'),
        ("global", 'g'),
        ("ignoreCase", 'i'),
        ("multiline", 'm'),
        ("dotAll", 's'),
        ("unicode", 'u'),
        ("unicodeSets", 'v'),
        ("sticky", 'y'),
    ] {
        let value = interp.get_property_value(module, this, &Value::string(name), this)?;
        if value.to_boolean() {
            result.push(ch);
        }
    }
    Ok(Value::string(result))
}

/// SameValue identity for objects (used by the RegExp getters' `%RegExpPrototype%`
/// sentinel branch). Two objects are identical iff they share an allocation.
fn same_object(left: &Value, right: &Value) -> bool {
    match (left.data(), right.data()) {
        (ValueData::Object(a), ValueData::Object(b)) => std::rc::Rc::ptr_eq(a, b),
        _ => false,
    }
}

/// Read a boolean flag property off a RegExp object.
fn regex_flag(obj: &Value, name: &str) -> bool {
    if let ValueData::Object(object) = obj.data() {
        if let Some(regexp) = &object.borrow().regexp {
            return match name {
                "global" => regexp.flags.contains('g'),
                "hasIndices" => regexp.flags.contains('d'),
                "ignoreCase" => regexp.flags.contains('i'),
                "multiline" => regexp.flags.contains('m'),
                "dotAll" => regexp.flags.contains('s'),
                "sticky" => regexp.flags.contains('y'),
                "unicode" => regexp.flags.contains('u') || regexp.flags.contains('v'),
                _ => false,
            };
        }
    }
    let v = crate::interp::get_property(obj, &Value::string(name));
    matches!(v.data(), ValueData::Boolean(true))
}

/// Expand `$`-escapes in a replacement string against a single match.
/// Supports: `$$`, `$&` (whole match), `` $` `` (before), `$'` (after),
/// `$1`..`$9` (capture groups, two-digit aware), `$<name>` (named group).
fn substitute_replacement(
    repl: &str,
    input: &str,
    m: &crate::regex::RegexMatch,
    program: Option<&crate::regex::RegexProgram>,
) -> String {
    let chars: Vec<char> = repl.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if i + 1 >= chars.len() {
            out.push('$');
            i += 1;
            continue;
        }
        let n = chars[i + 1];
        match n {
            '$' => {
                out.push('$');
                i += 2;
            }
            '&' => {
                if let Some((s, e)) = m.full_match() {
                    out.push_str(&input[s..e]);
                }
                i += 2;
            }
            '`' => {
                if let Some((s, _)) = m.full_match() {
                    out.push_str(&input[..s]);
                }
                i += 2;
            }
            '\'' => {
                if let Some((_, e)) = m.full_match() {
                    out.push_str(&input[e..]);
                }
                i += 2;
            }
            '<' => {
                if program.is_none() {
                    out.push('$');
                    out.push('<');
                    i += 2;
                    continue;
                }
                // named group $<name>
                let mut j = i + 2;
                let mut name = String::new();
                while j < chars.len() && chars[j] != '>' {
                    name.push(chars[j]);
                    j += 1;
                }
                if j < chars.len() {
                    if let Some(g) =
                        program.and_then(|program| program.matched_named_group(m, &name))
                    {
                        if let Some((s, e)) = m.captures.get(g).copied().flatten() {
                            out.push_str(&input[s..e]);
                        }
                    }
                    i = j + 1;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            d if d.is_ascii_digit() => {
                let capture_count = m.captures.len().saturating_sub(1);
                let mut digit_count =
                    usize::from(chars.get(i + 2).is_some_and(char::is_ascii_digit)) + 1;
                let mut index = if digit_count == 2 {
                    (chars[i + 1].to_digit(10).unwrap() * 10 + chars[i + 2].to_digit(10).unwrap())
                        as usize
                } else {
                    d.to_digit(10).unwrap() as usize
                };
                if index > capture_count && digit_count == 2 {
                    digit_count = 1;
                    index = d.to_digit(10).unwrap() as usize;
                }
                if (1..=capture_count).contains(&index) {
                    if let Some((start, end)) = m.captures.get(index).copied().flatten() {
                        out.push_str(&input[start..end]);
                    }
                } else {
                    out.push('$');
                    out.extend(chars[i + 1..i + 1 + digit_count].iter());
                }
                i += 1 + digit_count;
            }
            _ => {
                out.push('$');
                out.push(n);
                i += 2;
            }
        }
    }
    out
}

fn str_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.at called on null or undefined",
        )));
    }
    let primitive =
        interp.to_primitive(module, this.clone(), crate::interp::ToPrimitiveHint::String)?;
    let string = match primitive.data() {
        ValueData::String(value) => value.clone(),
        _ => JsString::from(crate::interp::to_string_of_primitive(&primitive)?),
    };
    let relative = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let length = string.len() as f64;
    let index = if relative >= 0.0 {
        relative
    } else {
        length + relative
    };
    let value = if index < 0.0 || index >= length {
        Value::undefined()
    } else {
        Value::string(JsString::from_code_units(vec![
            string.code_units()[index as usize],
        ]))
    };
    Ok(NativeResult::Value(value))
}

// ---- Callback Array methods ----------------------------------------------
//
// These methods deliberately share the observable ArrayLike primitives rather
// than reading ObjectData directly.  That preserves ToObject/length ordering,
// inherited sparse elements, accessor and Proxy traps, and abrupt completion.

fn array_like_object_and_length(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<(Value, usize), InterpError> {
    let object = interp.to_object_value(this)?;
    let length = interp.get_property_value(module, &object, &Value::string("length"), &object)?;
    let length = interp.to_length_value(module, length)?;
    Ok((object, length))
}

fn require_array_callback(interp: &Interpreter, callback: Value) -> Result<Value, InterpError> {
    if interp.is_callable_value(&callback)? {
        Ok(callback)
    } else {
        Err(InterpError::Throw(type_error_value(
            "Array callback is not callable",
        )))
    }
}

fn array_like_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    index: usize,
) -> Result<Option<Value>, InterpError> {
    let key = array_index_value(index);
    if !interp.has_property_value(module, object, &key)? {
        return Ok(None);
    }
    interp
        .get_property_value(module, object, &key, object)
        .map(Some)
}

/// Call `cb(element, index, array)` and return its result.
fn call_cb(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    cb: &Value,
    arr: &Value,
    element: Value,
    index: usize,
    this_arg: Value,
) -> Result<Value, InterpError> {
    interp.call_value(
        module,
        cb.clone(),
        vec![element, array_length_value(index), arr.clone()],
        this_arg,
    )
}

fn arr_map(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let result = array_species_create(interp, module, &object, len)?;
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        let mapped = call_cb(interp, module, &cb, &object, element, i, this_arg.clone())?;
        create_index_data_property_or_throw(interp, module, &result, i, mapped)?;
    }
    Ok(NativeResult::Value(result))
}

fn arr_filter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let result = array_species_create(interp, module, &object, 0)?;
    let mut to = 0;
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        let keep = call_cb(
            interp,
            module,
            &cb,
            &object,
            element.clone(),
            i,
            this_arg.clone(),
        )?;
        if is_truthy(&keep) {
            create_index_data_property_or_throw(interp, module, &result, to, element)?;
            to += 1;
        }
    }
    Ok(NativeResult::Value(result))
}

fn arr_for_each(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        call_cb(interp, module, &cb, &object, element, i, this_arg.clone())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

fn arr_reduce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    arr_reduce_direction(interp, module, this, args, false)
}

fn arr_reduce_right(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    arr_reduce_direction(interp, module, this, args, true)
}

fn arr_reduce_direction(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    from_right: bool,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let has_init = args.len() > 1;
    let mut acc = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut cursor = if from_right { len as i128 - 1 } else { 0 };
    let step = if from_right { -1 } else { 1 };
    let in_range = |index: i128| index >= 0 && index < len as i128;
    if !has_init {
        let mut found = false;
        while in_range(cursor) {
            if let Some(element) = array_like_element(interp, module, &object, cursor as usize)? {
                acc = element;
                cursor += step;
                found = true;
                break;
            }
            cursor += step;
        }
        if !found {
            return Err(InterpError::Throw(type_error_value(
                "Reduce of empty array with no initial value",
            )));
        }
    }
    while in_range(cursor) {
        let index = cursor as usize;
        cursor += step;
        let Some(element) = array_like_element(interp, module, &object, index)? else {
            continue;
        };
        acc = interp.call_value(
            module,
            cb.clone(),
            vec![acc, element, array_length_value(index), object.clone()],
            Value::undefined(),
        )?;
    }
    Ok(NativeResult::Value(acc))
}

fn arr_find_cb(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let cb = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let len = array_len(this);
    for i in 0..len {
        let elt = array_get(this, i);
        let found = call_cb(interp, module, &cb, this, elt.clone(), i, this_arg.clone())?;
        if is_truthy(&found) {
            return Ok(NativeResult::Value(elt));
        }
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// `some` (find_any=true: stop on first truthy) and `every` (find_any=false:
/// stop on first falsy) share this shape.
fn arr_some_every(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    is_every: bool,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let default = is_every; // every([]) = true, some([]) = false
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        let r = call_cb(interp, module, &cb, &object, element, i, this_arg.clone())?;
        let truthy = is_truthy(&r);
        if is_every && !truthy {
            return Ok(NativeResult::Value(Value::boolean(false)));
        }
        if !is_every && truthy {
            return Ok(NativeResult::Value(Value::boolean(true)));
        }
    }
    Ok(NativeResult::Value(Value::boolean(default)))
}

fn is_truthy(v: &Value) -> bool {
    v.to_boolean()
}

// ---- global builtins ------------------------------------------------------

/// Build a native function value for builtin `id`.
fn native_fn(name: &str, id: u16) -> Value {
    let mut f = JsFunction::new(name, 0, 0);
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

fn native_fn_with_length(name: &str, id: u16, length: u16) -> Value {
    let mut f = JsFunction::new_with_length(name, 0, length, length);
    f.native = Some(id);
    f.is_constructor = native_has_construct(id);
    if !f.is_constructor {
        f.object.borrow_mut().remove_string_property("prototype");
    } else if let Some(PropertyDescriptor::Data { attr, .. }) =
        f.object.borrow_mut().properties.get_mut("prototype")
    {
        *attr = Attribute::read_only();
    }
    Value::function(f)
}

fn native_has_construct(id: u16) -> bool {
    use self::id::*;
    matches!(
        id,
        NUMBER_FN
            | STRING_FN
            | BOOLEAN_FN
            | SYMBOL_FN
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
            | FLOAT32_ARRAY_CTOR
            | FLOAT64_ARRAY_CTOR
            | BIGINT64_ARRAY_CTOR
            | BIGUINT64_ARRAY_CTOR
            | TYPED_ARRAY_CTOR
            | OBJECT_CTOR
            | FUNCTION_CTOR
            | GENERATOR_FUNCTION_CTOR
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
    )
}

fn bind_function(this: &Value, mut args: Vec<Value>) -> Result<NativeResult, InterpError> {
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
    let mut bound = target.clone();
    let fresh = JsFunction::new(format!("bound {}", target.name), target.id, 0);
    bound.object = fresh.object;
    bound
        .object
        .borrow_mut()
        .remove_string_property("prototype");
    bound.object.borrow_mut().proto = target.object.borrow().proto.clone();
    bound.name = format!("bound {}", target.name);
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
        DynamicFunctionKind::AsyncGenerator => "async function*",
    };
    let source = format!("({prefix} anonymous({parameters}) {{\n{body}\n}})");
    interp.eval_value(module, Value::string(source), false, None)
}

/// Construct a namespace object (Math/console/Object/...) with given properties.
fn namespace(props: Vec<(&str, Value)>) -> Value {
    let o = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = o.borrow_mut();
        for (k, v) in props {
            b.properties.insert(k.to_string(), intrinsic_method(v));
        }
    }
    Value::object(o)
}

fn intrinsic_method(value: Value) -> PropertyDescriptor {
    PropertyDescriptor::Data {
        value,
        attr: Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        },
    }
}

fn tagged_namespace(tag: &'static str, props: Vec<(&str, Value)>) -> Value {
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
fn namespace_with_read_only_constants(props: Vec<(&str, Value)>, read_only: &[&str]) -> Value {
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

fn native_function_namespace(name: &str, native: u16, props: Vec<(&str, Value)>) -> Value {
    let mut value = native_fn(name, native);
    let object = &value
        .as_function_mut()
        .expect("native function namespace must be callable")
        .object;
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

fn install_native_static_methods(constructor: &Value, methods: &[(&str, u16, u16)]) {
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

/// Install the global builtins (`console`, `Math`, `Object`, `JSON`, `Array`,
/// `parseInt`, `Number`, …) into the realm's global map.
pub fn install_globals(globals: &mut std::collections::HashMap<String, Value>) {
    use id::*;
    globals.insert("undefined".to_string(), Value::undefined());
    globals.insert("NaN".to_string(), Value::number(f64::NAN));
    globals.insert("Infinity".to_string(), Value::number(f64::INFINITY));
    globals.insert("eval".to_string(), native_fn("eval", EVAL));
    globals.insert("Function".to_string(), native_fn("Function", FUNCTION_CTOR));

    globals.insert(
        "console".to_string(),
        namespace(vec![
            ("log", native_fn("log", CONSOLE_LOG)),
            ("error", native_fn("error", CONSOLE_ERROR)),
            ("warn", native_fn("warn", CONSOLE_WARN)),
            ("info", native_fn("log", CONSOLE_LOG)),
        ]),
    );

    globals.insert("Math".to_string(), {
        let value = namespace_with_read_only_constants(
            vec![
                ("max", native_fn("max", MATH_MAX)),
                ("min", native_fn("min", MATH_MIN)),
                ("abs", native_fn("abs", MATH_ABS)),
                ("floor", native_fn("floor", MATH_FLOOR)),
                ("ceil", native_fn("ceil", MATH_CEIL)),
                ("round", native_fn("round", MATH_ROUND)),
                ("trunc", native_fn_with_length("trunc", MATH_TRUNC, 1)),
                ("sqrt", native_fn("sqrt", MATH_SQRT)),
                ("sin", native_fn("sin", MATH_SIN)),
                ("exp", native_fn("exp", MATH_EXP)),
                ("acos", native_fn("acos", MATH_ACOS)),
                ("asin", native_fn("asin", MATH_ASIN)),
                ("atan", native_fn("atan", MATH_ATAN)),
                ("atan2", native_fn("atan2", MATH_ATAN2)),
                ("cos", native_fn("cos", MATH_COS)),
                ("log", native_fn("log", MATH_LOG)),
                ("log10", native_fn_with_length("log10", MATH_LOG10, 1)),
                ("random", native_fn("random", MATH_RANDOM)),
                ("tan", native_fn("tan", MATH_TAN)),
                ("pow", native_fn("pow", MATH_POW)),
                ("sign", native_fn("sign", MATH_SIGN)),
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
            native_fn("__lookupGetter__", OBJECT_LOOKUP_GETTER),
        ),
        (
            "__lookupSetter__",
            native_fn("__lookupSetter__", OBJECT_LOOKUP_SETTER),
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
            ("keys", native_fn("keys", OBJECT_KEYS)),
            ("values", native_fn("values", OBJECT_VALUES)),
            ("entries", native_fn("entries", OBJECT_ENTRIES)),
            ("assign", native_fn("assign", OBJECT_ASSIGN)),
            ("is", native_fn_with_length("is", OBJECT_IS, 2)),
            ("create", native_fn("create", OBJECT_CREATE)),
            ("prototype", object_prototype.clone()),
            (
                "getPrototypeOf",
                native_fn("getPrototypeOf", OBJECT_GET_PROTO),
            ),
            (
                "setPrototypeOf",
                native_fn("setPrototypeOf", OBJECT_SET_PROTO),
            ),
            (
                "isExtensible",
                native_fn("isExtensible", OBJECT_IS_EXTENSIBLE),
            ),
            (
                "preventExtensions",
                native_fn("preventExtensions", OBJECT_PREVENT_EXTENSIONS),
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
        namespace(vec![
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
            ("has", native_fn("has", REFLECT_HAS)),
            (
                "preventExtensions",
                native_fn("preventExtensions", REFLECT_PREVENT_EXTENSIONS),
            ),
            ("set", native_fn("set", REFLECT_SET)),
            (
                "setPrototypeOf",
                native_fn("setPrototypeOf", REFLECT_SET_PROTO),
            ),
            ("ownKeys", native_fn("ownKeys", REFLECT_OWN_KEYS)),
        ]),
    );

    globals.insert(
        "JSON".to_string(),
        tagged_namespace(
            "JSON",
            vec![
                ("stringify", native_fn("stringify", JSON_STRINGIFY)),
                ("parse", native_fn("parse", JSON_PARSE)),
            ],
        ),
    );

    let array_ctor = native_fn("Array", ARRAY_CTOR);
    install_native_static_methods(
        &array_ctor,
        &[("isArray", ARRAY_IS_ARRAY, 1), ("from", ARRAY_FROM, 1)],
    );
    globals.insert("Array".to_string(), array_ctor);
    globals.insert("Map".to_string(), native_fn("Map", MAP_CTOR));
    globals.insert("Set".to_string(), native_fn("Set", SET_CTOR));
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
        native_fn_with_length("BigInt", BIGINT_FN, 1),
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
        ],
    );
    globals.insert("String".to_string(), string_ctor);
    globals.insert("Boolean".to_string(), native_fn("Boolean", BOOLEAN_FN));
    let promise_ctor = native_fn("Promise", PROMISE_CTOR);
    install_native_static_methods(
        &promise_ctor,
        &[
            ("resolve", PROMISE_RESOLVE, 1),
            ("reject", PROMISE_REJECT, 1),
            ("all", PROMISE_ALL, 1),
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
    globals.insert(
        "RegExp".to_string(),
        native_fn_with_length("RegExp", REGEXP_CTOR, 2),
    );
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
}

/// Snapshot the currently bootstrapped realm's native Error prototype map.
/// Ownership is transferred to `Realm::error_prototypes`; the thread-local is
/// retained only as the active view used by legacy free error constructors.
pub(crate) fn snapshot_error_prototypes() -> std::collections::HashMap<String, Value> {
    ERROR_PROTOTYPES.with(|cell| cell.borrow().clone())
}

/// Select one realm's Error prototype registry as the active view. The weak
/// identity guard distinguishes separate engines whose local RealmId allocators
/// both start at 1, while avoiding a HashMap clone on every VM instruction.
pub(crate) fn activate_error_prototypes(
    realm: &std::rc::Rc<std::cell::RefCell<js_runtime::realm::Realm>>,
) {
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
}

fn math_min_max(args: Vec<Value>, is_min: bool) -> Value {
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

fn math_round(n: f64) -> f64 {
    // JS Math.round: round half toward +Infinity.
    (n + 0.5).floor()
}

fn math_sign(n: f64) -> Value {
    if n.is_nan() {
        return Value::number(f64::NAN);
    }
    Value::integer(if n > 0.0 {
        1
    } else if n < 0.0 {
        -1
    } else {
        0
    })
}

fn object_keys(args: &[Value], array_proto: Option<Value>) -> Value {
    let target = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let keys: Vec<Value> = match target.data() {
        ValueData::Object(o) => {
            let handle = o.clone();
            let (module_namespace, typed_array, is_exotic_array) = {
                let data = handle.borrow();
                (
                    data.module_namespace.clone(),
                    data.typed_array.clone(),
                    data.is_exotic_array,
                )
            };
            if let Some(namespace) = module_namespace {
                namespace
                    .keys()
                    .map(|key| Value::string(key.clone()))
                    .collect()
            } else if let Some(view) = typed_array {
                if view.storage.borrow().detached {
                    Vec::new()
                } else {
                    (0..view.current_length().unwrap_or(0))
                        .map(|i| Value::string(i.to_string()))
                        .collect()
                }
            } else if is_exotic_array {
                (0..array_len(&target))
                    .map(|i| Value::string(i.to_string()))
                    .collect()
            } else {
                // Use the spec's [[OwnPropertyKeys]] order (indices ascending,
                // then strings in insertion order) and keep only enumerable
                // own string keys — matching `Object.keys` semantics.
                let ordered = handle.borrow_mut().own_property_keys_ordered();
                let b = handle.borrow();
                ordered
                    .into_iter()
                    .filter_map(|key| match key {
                        PropertyKey::String(name) => {
                            let desc = b.properties.get(&name)?;
                            if desc.enumerable() {
                                Some(Value::string(name))
                            } else {
                                None
                            }
                        }
                        PropertyKey::Symbol(_) => None,
                    })
                    .collect()
            }
        }
        ValueData::String(s) => (0..s.chars().count())
            .map(|i| Value::string(i.to_string()))
            .collect(),
        _ => Vec::new(),
    };
    make_array(keys, array_proto)
}

fn object_values(args: &[Value], array_proto: Option<Value>) -> Value {
    let target = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let vals: Vec<Value> = match target.data() {
        ValueData::Object(o) => {
            let handle = o.clone();
            let (module_namespace, typed_array, is_exotic_array) = {
                let data = handle.borrow();
                (
                    data.module_namespace.clone(),
                    data.typed_array.clone(),
                    data.is_exotic_array,
                )
            };
            if let Some(namespace) = module_namespace {
                namespace
                    .values()
                    .filter_map(|binding| binding.get().ok())
                    .collect()
            } else if let Some(view) = typed_array {
                (0..view.current_length().unwrap_or(0))
                    .filter_map(|i| view.get(i))
                    .collect()
            } else if is_exotic_array {
                (0..array_len(&target))
                    .map(|i| array_get(&target, i))
                    .collect()
            } else {
                let ordered = handle.borrow_mut().own_property_keys_ordered();
                let b = handle.borrow();
                ordered
                    .into_iter()
                    .filter_map(|key| match key {
                        PropertyKey::String(name) => {
                            let desc = b.properties.get(&name)?;
                            if !desc.enumerable() {
                                return None;
                            }
                            match desc {
                                js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                                    Some(value.clone())
                                }
                                _ => None,
                            }
                        }
                        PropertyKey::Symbol(_) => None,
                    })
                    .collect()
            }
        }
        _ => Vec::new(),
    };
    make_array(vals, array_proto)
}

fn object_entries(args: &[Value], array_proto: Option<Value>) -> Value {
    let target = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let mut entries: Vec<Value> = Vec::new();
    if let ValueData::Object(o) = target.data() {
        let handle = o.clone();
        let (module_namespace, typed_array, is_exotic_array) = {
            let data = handle.borrow();
            (
                data.module_namespace.clone(),
                data.typed_array.clone(),
                data.is_exotic_array,
            )
        };
        if let Some(namespace) = module_namespace {
            for (key, binding) in namespace.iter() {
                if let Ok(value) = binding.get() {
                    entries.push(make_array(
                        vec![Value::string(key.clone()), value],
                        array_proto.clone(),
                    ));
                }
            }
            return make_array(entries, array_proto);
        }
        if let Some(view) = typed_array {
            for i in 0..view.current_length().unwrap_or(0) {
                if let Some(value) = view.get(i) {
                    entries.push(make_array(
                        vec![Value::string(i.to_string()), value],
                        array_proto.clone(),
                    ));
                }
            }
            return make_array(entries, array_proto);
        }
        if is_exotic_array {
            let len = array_len(&target);
            for i in 0..len {
                entries.push(make_array(
                    vec![Value::string(i.to_string()), array_get(&target, i)],
                    array_proto.clone(),
                ));
            }
            return make_array(entries, array_proto);
        }
        let ordered = handle.borrow_mut().own_property_keys_ordered();
        let b = handle.borrow();
        for key in ordered {
            let PropertyKey::String(name) = key else {
                continue;
            };
            let Some(desc) = b.properties.get(&name) else {
                continue;
            };
            if !desc.enumerable() {
                continue;
            }
            if let js_runtime::object::PropertyDescriptor::Data { value, .. } = desc {
                entries.push(make_array(
                    vec![Value::string(name.clone()), value.clone()],
                    array_proto.clone(),
                ));
            }
        }
    }
    make_array(entries, array_proto)
}

fn object_assign(args: Vec<Value>) -> Value {
    let target = args.get(0).cloned().unwrap_or_else(Value::undefined);
    for src in args.iter().skip(1) {
        if let ValueData::Object(o) = src.data() {
            let handle = o.clone();
            if handle.borrow().is_exotic_array {
                // Arrays: copy enumerable integer-indexed data properties.
                let len = array_len(src);
                for i in 0..len {
                    let v = array_get(src, i);
                    crate::interp::set_property(&target, &Value::string(i.to_string()), v);
                }
                continue;
            }
            let ordered = handle.borrow_mut().own_property_keys_ordered();
            let b = handle.borrow();
            for key in ordered {
                let PropertyKey::String(name) = key else {
                    continue;
                };
                let Some(desc) = b.properties.get(&name) else {
                    continue;
                };
                if !desc.enumerable() {
                    continue;
                }
                if let js_runtime::object::PropertyDescriptor::Data { value, .. } = desc {
                    crate::interp::set_property(
                        &target,
                        &Value::string(name.clone()),
                        value.clone(),
                    );
                }
            }
        }
    }
    target
}

fn parse_int(args: &[Value]) -> Value {
    let s = args.get(0).map(to_string).unwrap_or_default();
    let radix = arg_int(args, 1).filter(|&r| r != 0);
    let n = parse_int_impl(s.trim(), radix);
    match n {
        Some(n) if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 => {
            Value::integer(n as i32)
        }
        Some(n) => Value::number(n),
        None => Value::number(f64::NAN),
    }
}

fn parse_int_impl(s: &str, radix: Option<i32>) -> Option<f64> {
    let mut chars = s.chars().peekable();
    let mut sign = 1.0;
    if matches!(chars.peek(), Some('+')) {
        chars.next();
    } else if matches!(chars.peek(), Some('-')) {
        sign = -1.0;
        chars.next();
    }
    let mut base = radix.unwrap_or(10) as u32;
    if base == 16 || (radix.is_none() && matches!(chars.peek(), Some('0'))) {
        // Allow `0x` prefix only when base 16 (or unspecified leading-0 → still
        // decimal in modern JS, but accept 0x for base 16).
    }
    if (base == 16 || radix.is_none()) && chars.peek() == Some(&'0') {
        let mut clone = chars.clone();
        clone.next();
        if matches!(clone.peek(), Some('x') | Some('X')) {
            chars.next();
            chars.next();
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

fn parse_float(args: &[Value]) -> Value {
    let s = args.get(0).map(to_string).unwrap_or_default();
    let trimmed = s.trim_start();
    // Parse the longest valid float prefix.
    let end = trimmed
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | 'e' | 'E'))
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    let candidate = &trimmed[..end];
    match candidate.parse::<f64>() {
        Ok(n) => {
            if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 {
                Value::integer(n as i32)
            } else {
                Value::number(n)
            }
        }
        Err(_) => {
            if trimmed.starts_with("Infinity") {
                Value::number(f64::INFINITY)
            } else {
                Value::number(f64::NAN)
            }
        }
    }
}

fn json_stringify(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let property_list = match args.get(1) {
        Some(replacer) if matches!(replacer.data(), ValueData::Object(object) if object.borrow().is_exotic_array) => {
            Some(json_replacer_property_list(interp, module, replacer)?)
        }
        _ => None,
    };
    let mut context = JsonStringifyContext {
        interp,
        module,
        stack: Vec::new(),
        property_list,
    };
    Ok(NativeResult::Value(match context.serialize(&value)? {
        Some(serialized) => Value::string(serialized),
        None => Value::undefined(),
    }))
}

struct JsonStringifyContext<'a, 'm> {
    interp: &'a mut Interpreter,
    module: &'a BytecodeGraph<'m>,
    /// Active ancestors only: repeated sibling references are not cycles.
    stack: Vec<js_runtime::object::JsObject>,
    /// Ordered, duplicate-free names supplied by an array replacer.
    property_list: Option<Vec<String>>,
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
    fn serialize(&mut self, value: &Value) -> Result<Option<String>, InterpError> {
        Ok(match value.data() {
            ValueData::Undefined | ValueData::Function(_) | ValueData::Symbol(_) => None,
            ValueData::Null => Some("null".to_string()),
            ValueData::Boolean(value) => Some(value.to_string()),
            ValueData::Integer(value) => Some(value.to_string()),
            ValueData::Number(value) => Some(if value.is_nan() || value.is_infinite() {
                "null".to_string()
            } else {
                json_number(*value)
            }),
            ValueData::String(value) => Some(json_quote(value.as_str())),
            ValueData::BigInt(_) | ValueData::Generator(_, _) => None,
            ValueData::Object(object) => Some(self.serialize_object(object.clone())?),
        })
    }

    fn serialize_object(
        &mut self,
        object: js_runtime::object::JsObject,
    ) -> Result<String, InterpError> {
        if self
            .stack
            .iter()
            .any(|ancestor| std::rc::Rc::ptr_eq(ancestor, &object))
        {
            return Err(InterpError::Throw(error_ctor(
                &Value::undefined(),
                &[Value::string("Converting circular structure to JSON")],
                "TypeError",
            )));
        }
        self.stack.push(object.clone());
        let result = if object.borrow().is_exotic_array {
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
        let length = object
            .borrow()
            .properties
            .get("length")
            .and_then(|descriptor| match descriptor {
                PropertyDescriptor::Data { value, .. } => match value.data() {
                    ValueData::Integer(value) => Some(*value as usize),
                    ValueData::Number(value) => Some(*value as usize),
                    _ => None,
                },
                PropertyDescriptor::Accessor { .. } => None,
            })
            .unwrap_or(0);
        let receiver = Value::object(object.clone());
        let mut parts = Vec::with_capacity(length);
        for index in 0..length {
            let key = Value::string(index.to_string());
            let element =
                self.interp
                    .get_property_value(self.module, &receiver, &key, &receiver)?;
            parts.push(
                self.serialize(&element)?
                    .unwrap_or_else(|| "null".to_string()),
            );
        }
        Ok(format!("[{}]", parts.join(",")))
    }

    fn serialize_ordinary_object(
        &mut self,
        object: &js_runtime::object::JsObject,
    ) -> Result<String, InterpError> {
        let uses_property_list = self.property_list.is_some();
        let keys = match &self.property_list {
            Some(property_list) => property_list.clone(),
            None => object
                .borrow_mut()
                .own_property_keys_ordered()
                .into_iter()
                .filter_map(|key| match key {
                    PropertyKey::String(name) => Some(name),
                    PropertyKey::Symbol(_) => None,
                })
                .collect(),
        };
        let receiver = Value::object(object.clone());
        let mut parts = Vec::new();
        for name in keys {
            if !uses_property_list
                && !object
                    .borrow()
                    .properties
                    .get(&name)
                    .is_some_and(PropertyDescriptor::enumerable)
            {
                continue;
            }
            let key = Value::string(name.as_str());
            let property =
                self.interp
                    .get_property_value(self.module, &receiver, &key, &receiver)?;
            if let Some(serialized) = self.serialize(&property)? {
                parts.push(format!("{}:{}", json_quote(&name), serialized));
            }
        }
        Ok(format!("{{{}}}", parts.join(",")))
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

fn format_simple_value(args: &[Value]) -> Value {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let formatted = match value.data() {
        ValueData::String(string) => json_quote(string.as_str()),
        ValueData::BigInt(bigint) => format!("{}n", bigint.0),
        ValueData::Number(number) if *number == 0.0 && number.is_sign_negative() => "-0".into(),
        _ => to_string(&value),
    };
    Value::string(formatted)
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
        || !matches!(this.data(), ValueData::Object(_) | ValueData::Function(_));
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
    handle.borrow_mut().properties.insert(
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

fn active_error_prototype(name: &str) -> Option<Value> {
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

pub(crate) fn can_be_held_weakly(interp: &Interpreter, value: &Value) -> bool {
    value.is_object()
        || matches!(value.data(), ValueData::Symbol(symbol) if !interp.is_registered_symbol(symbol.id))
}

pub(crate) fn weak_ref_create(target: Value, prototype: Option<Value>) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "WeakRef";
        data.proto = prototype;
        data.weak_ref_target = Some(target);
    }
    Value::object(object)
}

fn weak_ref_deref(this: &Value) -> Result<Value, InterpError> {
    let target = obj_as_object_value(this)
        .and_then(|object| object.borrow().weak_ref_target.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "WeakRef.prototype.deref receiver has no [[WeakRefTarget]]",
            ))
        })?;
    Ok(target)
}

pub(crate) fn finalization_registry_create(
    cleanup_callback: Value,
    prototype: Option<Value>,
) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "FinalizationRegistry";
        data.proto = prototype;
        data.finalization_registry = Some(js_runtime::object::FinalizationRegistryData {
            cleanup_callback,
            registrations: Vec::new(),
        });
    }
    Value::object(object)
}

fn finalization_registry_object(this: &Value) -> Result<JsObject, InterpError> {
    let object = obj_as_object_value(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "FinalizationRegistry method receiver is not an object",
        ))
    })?;
    if object.borrow().finalization_registry.is_none() {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry method receiver has no [[Cells]]",
        )));
    }
    Ok(object)
}

fn finalization_registry_register(
    interp: &Interpreter,
    this: &Value,
    args: &[Value],
) -> Result<Value, InterpError> {
    let object = finalization_registry_object(this)?;
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if !can_be_held_weakly(interp, &target) {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry target cannot be held weakly",
        )));
    }
    let held_value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if crate::interp::same_value_runtime(&target, &held_value) {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry target and held value must differ",
        )));
    }
    let unregister_token = args.get(2).filter(|value| !value.is_undefined()).cloned();
    if unregister_token
        .as_ref()
        .is_some_and(|token| !can_be_held_weakly(interp, token))
    {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry unregister token cannot be held weakly",
        )));
    }
    object
        .borrow_mut()
        .finalization_registry
        .as_mut()
        .expect("brand checked above")
        .registrations
        .push(js_runtime::object::FinalizationRegistration {
            target,
            held_value,
            unregister_token,
        });
    Ok(Value::undefined())
}

fn finalization_registry_unregister(
    interp: &Interpreter,
    this: &Value,
    args: &[Value],
) -> Result<Value, InterpError> {
    let object = finalization_registry_object(this)?;
    let token = args.first().cloned().unwrap_or_else(Value::undefined);
    if !can_be_held_weakly(interp, &token) {
        return Err(InterpError::Throw(type_error_value(
            "FinalizationRegistry unregister token cannot be held weakly",
        )));
    }
    let mut data = object.borrow_mut();
    let registrations = &mut data
        .finalization_registry
        .as_mut()
        .expect("brand checked above")
        .registrations;
    let old_len = registrations.len();
    registrations.retain(|registration| {
        !registration
            .unregister_token
            .as_ref()
            .is_some_and(|candidate| crate::interp::same_value_runtime(candidate, &token))
    });
    Ok(Value::boolean(registrations.len() != old_len))
}

/// ECMA-262 `%SuppressedError%` (Explicit Resource Management). Carries the
/// disposer's error as `error` and the pre-existing completion as `suppressed`
/// (which may itself be a `SuppressedError`, forming the aggregation chain).
///
/// Per spec, `error` and `suppressed` are own, non-enumerable data properties;
/// `name`/"message" defaults come from `%SuppressedError.prototype%` (only a
/// non-undefined `message` argument creates an own `message`).
fn suppressed_error_ctor(this: &Value, args: &[Value]) -> Value {
    let error = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let suppressed = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let obj = if matches!(this.data(), ValueData::Object(_)) {
        this.clone()
    } else {
        Value::object(js_runtime::object::ObjectData::new_handle())
    };
    // Link the instance's [[Prototype]] to `%SuppressedError.prototype%` so
    // `e instanceof SuppressedError` and `e.name` resolve through the prototype
    // chain. Only when the instance was freshly created here (its proto is still
    // the realm default): a `super()` call inside `class E extends
    // SuppressedError {}` passes the subclass instance as `this`, whose
    // `[[Prototype]]` must stay `E.prototype`.
    let is_fresh = matches!(this.data(), ValueData::Undefined)
        || !matches!(this.data(), ValueData::Object(_) | ValueData::Function(_));
    if is_fresh {
        ERROR_PROTOTYPES.with(|cell| {
            if let Some(proto) = cell.borrow().get("SuppressedError").cloned() {
                if let Some(handle) = obj_as_object_value(&obj) {
                    handle.borrow_mut().proto = Some(proto);
                }
            }
        });
    }
    define_non_enumerable_data(&obj, "error", error);
    define_non_enumerable_data(&obj, "suppressed", suppressed);
    // `message` is only set when the argument is not `undefined` (ECMA-262
    // SuppressedError constructor step 5); the empty prototype default covers
    // the `undefined` case.
    if let Some(msg) = args.get(2) {
        if !msg.is_undefined() {
            define_non_enumerable_data(&obj, "message", Value::string(to_string(msg)));
        }
    }
    obj
}

/// Build a `%SuppressedError%` value wrapping `error` over `suppressed`
/// (used by the disposal aggregation path).
pub fn make_suppressed_error(error: Value, suppressed: Value) -> Value {
    suppressed_error_ctor(&Value::undefined(), &[error, suppressed])
}

/// Convert a Value to its object handle, matching `crate::interp::obj_as_object`
/// but accessible from builtins (which imports interp only loosely).
fn obj_as_object_value(v: &Value) -> Option<&js_runtime::object::JsObject> {
    match v.data() {
        ValueData::Object(o) => Some(o),
        ValueData::Function(function) => Some(&function.object),
        ValueData::Generator(_, object) => Some(object),
        _ => None,
    }
}

// ---- test262 harness natives ----------------------------------------------
//
// The runtime conformance runner (`js-test262 --execute`) drives programs that
// call the test262 assertion API. Rather than evaluate the upstream `assert.js`
// (which leans on features this engine lacks), the core API is implemented
// directly as natives: `assert.sameValue` / `assert.notSameValue` /
// `assert.throws`, the `Test262Error` constructor, and `$DONE`.

/// Build a fresh Test262Error object carrying `message`.
fn test262_error(msg: &str) -> Value {
    let obj = Value::object(js_runtime::object::ObjectData::new_handle());
    crate::interp::set_property(&obj, &Value::string("name"), Value::string("Test262Error"));
    crate::interp::set_property(&obj, &Value::string("message"), Value::string(msg));
    obj
}

/// `Object.is` semantics (NaN equals NaN; -0 differs from +0) — what test262's
/// `assert.sameValue` checks. Numbers are normalized through `f64`.
fn same_value(a: &Value, b: &Value) -> bool {
    crate::interp::same_value_runtime(a, b)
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

/// Whether `value` is a primitive per test262's `isPrimitive`: not an Object
/// and not a Function. `assert.compareArray` rejects a primitive
/// actual/expected BEFORE comparing (the spec throws `Test262Error` for a
/// primitive argument rather than reading properties off it).
fn is_primitive(value: &Value) -> bool {
    !matches!(
        value.data(),
        ValueData::Object(_) | ValueData::Function(_) | ValueData::Generator(_, _)
    )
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

/// Format an array-like as `"[a, b, c]"` (each element via `ToString`) for the
/// mismatch diagnostic — the role `compareArray.format` plays upstream. The
/// bound uses the same `ToNumber(length)` rule as the comparison; only called
/// after a comparison already read the elements without throwing.
fn format_array_like(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<String, InterpError> {
    let length = interp.get_property_value(module, value, &Value::string("length"), value)?;
    let bound = length_to_bound(&length);
    let mut parts = Vec::with_capacity(bound);
    for i in 0..bound {
        let v = interp.get_property_value(module, value, &Value::string(i.to_string()), value)?;
        parts.push(to_string(&v));
    }
    Ok(format!("[{}]", parts.join(", ")))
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
        .and_then(|function| function.bound_target.as_deref())
        .cloned()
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
        if Rc::ptr_eq(&object, &target_handle) {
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
    parse_json_intrinsic(&source, interp.array_prototype(), interp.object_prototype())
        .map(NativeResult::Value)
        .map_err(|error| {
            InterpError::Throw(error_ctor(
                &Value::undefined(),
                &[Value::string(error)],
                "SyntaxError",
            ))
        })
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

impl JsonParser {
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

fn num_to_fixed(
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

/// Format a finite binary64 with the exact rounding required by
/// `Number.prototype.toFixed`. The scaled value is computed as an integer
/// ratio from the IEEE-754 mantissa and exponent; no intermediate `f64`
/// multiplication or host formatter is allowed to round it a second time.
fn format_fixed_decimal(number: f64, fraction_digits: usize) -> String {
    debug_assert!(number.is_finite());
    let negative = number.is_sign_negative() && number != 0.0;
    let bits = number.abs().to_bits();
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    let (mantissa, exponent) = if exponent_bits == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1_u64 << 52), exponent_bits - 1023 - 52)
    };

    let ten_scale = js_runtime::value::JsBigInt::from_i64(5)
        .pow(&js_runtime::value::JsBigInt::from_i64(
            fraction_digits as i64,
        ))
        .expect("fractionDigits is bounded to 100");
    let mut scaled = js_runtime::value::JsBigInt::from_i64(mantissa as i64).mul(&ten_scale);
    let binary_shift = exponent + fraction_digits as i32;
    if binary_shift >= 0 {
        scaled = scaled
            .shl(&js_runtime::value::JsBigInt::from_i64(binary_shift as i64))
            .expect("binary64 fixed-format shift is bounded");
    } else {
        let divisor = js_runtime::value::JsBigInt::from_i64(2)
            .pow(&js_runtime::value::JsBigInt::from_i64(
                (-binary_shift) as i64,
            ))
            .expect("binary64 denominator exponent is bounded");
        let (quotient, remainder) = scaled
            .div_rem(&divisor)
            .expect("the power-of-two divisor is non-zero");
        scaled = if remainder
            .mul(&js_runtime::value::JsBigInt::from_i64(2))
            .cmp_signed(&divisor)
            != std::cmp::Ordering::Less
        {
            quotient.add(&js_runtime::value::JsBigInt::from_i64(1))
        } else {
            quotient
        };
    }

    let mut digits = scaled.0;
    if fraction_digits > 0 {
        if digits.len() <= fraction_digits {
            digits.insert_str(0, &"0".repeat(fraction_digits + 1 - digits.len()));
        }
        digits.insert(digits.len() - fraction_digits, '.');
    }
    if negative {
        digits.insert(0, '-');
    }
    digits
}

fn num_to_exponential(this: &Value, args: &[Value]) -> Result<NativeResult, InterpError> {
    let number = this_wrapper_value(this, js_runtime::object::PrimitiveBrand::Number)?;
    let n = arg_f64(&[number], 0).unwrap_or(f64::NAN);
    let digits = arg_int(args, 0).unwrap_or(0).max(0) as usize;
    if !n.is_finite() {
        return Ok(NativeResult::Value(Value::string(format_number_simple(n))));
    }
    let raw = format!("{:.*e}", digits, n);
    let (mantissa, exponent) = raw
        .split_once('e')
        .expect("Rust exponential formatting always contains an exponent");
    let exponent = exponent.parse::<i32>().unwrap_or(0);
    Ok(NativeResult::Value(Value::string(format!(
        "{mantissa}e{exponent:+}"
    ))))
}

fn num_to_precision(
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

fn num_to_string(this: &Value, radix: i64) -> Result<NativeResult, InterpError> {
    // `radix` is already validated to be in 2..=36 by the shared `resolve_radix`
    // entry; an out-of-range value raises a catchable `RangeError` there (never
    // an `Internal` error, which `try/catch` could not observe).
    let n = match this.data() {
        ValueData::Integer(i) => *i as f64,
        ValueData::Number(x) => *x,
        _ => f64::NAN,
    };
    if radix == 10 {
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

fn format_number_simple(n: f64) -> String {
    crate::interp::format_number(n)
}

fn num_is_integer(args: &[Value]) -> bool {
    match args.get(0).map(|v| v.data().clone()) {
        Some(ValueData::Integer(_)) => true,
        Some(ValueData::Number(n)) if n.fract() == 0.0 && n.is_finite() => true,
        _ => false,
    }
}

// ---- String extras ----

fn uri_argument_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<JsString, InterpError> {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    match primitive.data() {
        ValueData::String(string) => Ok(string.clone()),
        _ => crate::interp::to_string_of_primitive(&primitive).map(JsString::from),
    }
}

fn uri_error() -> InterpError {
    InterpError::Throw(error_ctor(&Value::undefined(), &[], "URIError"))
}

fn is_uri_unescaped(code_unit: u16, component: bool) -> bool {
    let ascii = u8::try_from(code_unit).ok();
    ascii.is_some_and(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
            || (!component
                && matches!(
                    byte,
                    b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
                ))
    })
}

fn is_uri_reserved(code_unit: u16) -> bool {
    u8::try_from(code_unit).ok().is_some_and(|byte| {
        matches!(
            byte,
            b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
        )
    })
}

fn push_percent_encoded(output: &mut Vec<u16>, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    output.push(b'%' as u16);
    output.push(HEX[(byte >> 4) as usize] as u16);
    output.push(HEX[(byte & 0x0f) as usize] as u16);
}

fn uri_encode(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    component: bool,
) -> Result<NativeResult, InterpError> {
    let input = uri_argument_string(interp, module, args)?;
    let units = input.code_units();
    let mut output = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let first = units[index];
        if is_uri_unescaped(first, component) {
            output.push(first);
            index += 1;
            continue;
        }

        let scalar = if (0xd800..=0xdbff).contains(&first) {
            let Some(&second) = units.get(index + 1) else {
                return Err(uri_error());
            };
            if !(0xdc00..=0xdfff).contains(&second) {
                return Err(uri_error());
            }
            index += 2;
            0x10000 + (((first as u32 - 0xd800) << 10) | (second as u32 - 0xdc00))
        } else if (0xdc00..=0xdfff).contains(&first) {
            return Err(uri_error());
        } else {
            index += 1;
            first as u32
        };
        let character = char::from_u32(scalar).ok_or_else(uri_error)?;
        let mut bytes = [0u8; 4];
        for byte in character.encode_utf8(&mut bytes).bytes() {
            push_percent_encoded(&mut output, byte);
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(output),
    )))
}

fn hex_value(code_unit: u16) -> Option<u8> {
    match code_unit {
        value @ 0x30..=0x39 => Some((value - 0x30) as u8),
        value @ 0x41..=0x46 => Some((value - 0x41 + 10) as u8),
        value @ 0x61..=0x66 => Some((value - 0x61 + 10) as u8),
        _ => None,
    }
}

fn decode_percent_byte(units: &[u16], index: usize) -> Option<u8> {
    if units.get(index) != Some(&(b'%' as u16)) {
        return None;
    }
    let high = hex_value(*units.get(index + 1)?)?;
    let low = hex_value(*units.get(index + 2)?)?;
    Some((high << 4) | low)
}

fn uri_decode(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    component: bool,
) -> Result<NativeResult, InterpError> {
    let input = uri_argument_string(interp, module, args)?;
    let units = input.code_units();
    let mut output = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        if units[index] != b'%' as u16 {
            output.push(units[index]);
            index += 1;
            continue;
        }

        let start = index;
        let first = decode_percent_byte(units, index).ok_or_else(uri_error)?;
        index += 3;
        if first < 0x80 {
            let decoded = first as u16;
            if !component && is_uri_reserved(decoded) {
                output.extend_from_slice(&units[start..index]);
            } else {
                output.push(decoded);
            }
            continue;
        }

        let length = match first {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return Err(uri_error()),
        };
        let mut bytes = [0u8; 4];
        bytes[0] = first;
        for byte in bytes.iter_mut().take(length).skip(1) {
            *byte = decode_percent_byte(units, index).ok_or_else(uri_error)?;
            if !matches!(*byte, 0x80..=0xbf) {
                return Err(uri_error());
            }
            index += 3;
        }
        let decoded = std::str::from_utf8(&bytes[..length]).map_err(|_| uri_error())?;
        let character = decoded.chars().next().ok_or_else(uri_error)?;
        let mut encoded = [0u16; 2];
        output.extend_from_slice(character.encode_utf16(&mut encoded));
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(output),
    )))
}

fn str_from_char_code(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let mut out = Vec::with_capacity(args.len());
    for argument in args {
        let numeric = interp.to_numeric(module, argument.clone())?;
        let number = match numeric.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            ValueData::BigInt(_) => {
                return Err(InterpError::Throw(type_error_value(
                    "cannot convert BigInt to a number",
                )))
            }
            _ => unreachable!("ToNumeric returned a non-numeric value"),
        };
        let code_unit = if !number.is_finite() || number == 0.0 {
            0
        } else {
            number.trunc().rem_euclid(65536.0) as u16
        };
        out.push(code_unit);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(out),
    )))
}

fn str_from_code_point(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let mut units = Vec::with_capacity(args.len());
    for argument in args {
        let code_point = code_point_value(interp, module, argument.clone())?;
        append_code_point(&mut units, code_point);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

fn code_point_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<u32, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let numeric = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match numeric.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if !number.is_finite() || number.trunc() != number || !(0.0..=0x10ffff as f64).contains(&number)
    {
        return Err(InterpError::Throw(range_error_value(
            "value is not a valid Unicode code point",
        )));
    }
    Ok(number as u32)
}

fn append_code_point(units: &mut Vec<u16>, code_point: u32) {
    if code_point <= 0xffff {
        units.push(code_point as u16);
    } else {
        let supplementary = code_point - 0x10000;
        units.push(0xd800 + ((supplementary >> 10) as u16));
        units.push(0xdc00 + ((supplementary & 0x3ff) as u16));
    }
}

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

fn str_code_point_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "codePointAt")?;
    let index = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if index < 0.0 || index >= string.len() as f64 {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let index = index as usize;
    let first = string.code_units()[index];
    let code_point = if (0xd800..=0xdbff).contains(&first) {
        match string.code_units().get(index + 1).copied() {
            Some(second) if (0xdc00..=0xdfff).contains(&second) => {
                0x10000 + ((u32::from(first) - 0xd800) << 10) + (u32::from(second) - 0xdc00)
            }
            _ => u32::from(first),
        }
    } else {
        u32::from(first)
    };
    Ok(NativeResult::Value(Value::number(code_point as f64)))
}

// ---- Regex matching (.test / .exec / String.match / String.search) --------

fn is_regexp_object(value: &Value) -> bool {
    matches!(value.data(), ValueData::Object(object) if object.borrow().class == "RegExp")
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

/// ECMA-262 `IsRegExp`: an explicit `@@match` property overrides the internal
/// RegExp slot, and reading it is observable (including accessor/proxy throws).
fn is_regexp(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<bool, InterpError> {
    if !value.is_object() {
        return Ok(false);
    }
    let matcher = interp.get_property_value(
        module,
        value,
        &Value::symbol(js_runtime::value::JsSymbol::r#match()),
        value,
    )?;
    if !matcher.is_undefined() {
        return Ok(matcher.to_boolean());
    }
    Ok(is_regexp_object(value))
}

fn regexp_constructor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    prototype: Option<Value>,
    called_function: Option<&JsFunction>,
) -> Result<Value, InterpError> {
    let pattern_arg = args.first().cloned().unwrap_or_else(Value::undefined);
    let flags_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    // 21.2.3.1 RegExp(pattern, flags) step 1: `IsRegExp(pattern)` reads `@@match`
    // and is observable even though the modern constructor keys the source/flags
    // decision off the internal [[RegExpMatcher]] slot below. The result is not
    // otherwise used, but the getter/proxy must run.
    let pattern_is_regexp = is_regexp(interp, module, &pattern_arg)?;
    if pattern_is_regexp && flags_arg.is_undefined() {
        if let Some(called_function) = called_function {
            let constructor = interp.get_property_value(
                module,
                &pattern_arg,
                &Value::string("constructor"),
                &pattern_arg,
            )?;
            if constructor.as_function().is_some_and(|constructor| {
                std::rc::Rc::ptr_eq(&constructor.object, &called_function.object)
            }) {
                return Ok(pattern_arg);
            }
        }
    }
    let (pattern, inherited_flags) = if pattern_is_regexp {
        // 21.2.3.1 step 4: when `pattern` has a [[RegExpMatcher]] slot and
        // `flags` is undefined, the new object copies `source`/`flags` via the
        // observable `Get` (an own accessor over `source`/`flags` must run).
        let source = interp.get_property_value(
            module,
            &pattern_arg,
            &Value::string("source"),
            &pattern_arg,
        )?;
        let pattern = match source.data() {
            ValueData::String(value) => value.clone(),
            _ => js_runtime::value::JsString::from(to_string(&source)),
        };
        let flags = if flags_arg.is_undefined() {
            let flags = interp.get_property_value(
                module,
                &pattern_arg,
                &Value::string("flags"),
                &pattern_arg,
            )?;
            to_string(&flags)
        } else {
            String::new()
        };
        (pattern, flags)
    } else if pattern_arg.is_undefined() {
        (js_runtime::value::JsString::default(), String::new())
    } else {
        // 21.2.3.1 step 5: an ordinary (non-RegExp) pattern is coerced with the
        // observable `ToString` — a user `toString`/`@@toPrimitive` runs and its
        // abrupt completion propagates.
        let pattern = string_value(interp, module, pattern_arg.clone())?;
        (pattern, String::new())
    };
    // 21.2.3.1 step 6: `flags` is coerced with the observable `ToString` too.
    let flags = if flags_arg.is_undefined() {
        inherited_flags
    } else {
        string_value(interp, module, flags_arg.clone())?
            .as_str()
            .to_string()
    };
    regexp_object(pattern, flags, prototype)
}

pub(crate) fn regexp_object(
    pattern: js_runtime::value::JsString,
    flags: String,
    prototype: Option<Value>,
) -> Result<Value, InterpError> {
    let mut seen = HashSet::new();
    if flags.chars().any(|flag| {
        !matches!(flag, 'd' | 'g' | 'i' | 'm' | 's' | 'u' | 'v' | 'y') || !seen.insert(flag)
    }) || (flags.contains('u') && flags.contains('v'))
    {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("invalid regular expression flags")],
            "SyntaxError",
        )));
    }
    let flags: String = "dgimsuvy"
        .chars()
        .filter(|flag| flags.contains(*flag))
        .collect();
    crate::regex::compile_js_string(&pattern, &flags).map_err(|message| {
        InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(message)],
            "SyntaxError",
        ))
    })?;

    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "RegExp";
        data.proto = prototype;
        data.regexp = Some(js_runtime::object::RegExpData { pattern, flags });
        data.insert_string_property(
            "lastIndex".into(),
            PropertyDescriptor::Data {
                value: Value::integer(0),
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    Ok(Value::object(object))
}

/// Extract source+flags from a RegExp object and compile.
fn compile_regex_obj(obj: &Value) -> Option<crate::regex::RegexProgram> {
    if let ValueData::Object(object) = obj.data() {
        if let Some(regexp) = &object.borrow().regexp {
            return crate::regex::compile_js_string(&regexp.pattern, &regexp.flags).ok();
        }
    }
    let src = match crate::interp::get_property(obj, &Value::string("source"))
        .data()
        .clone()
    {
        ValueData::String(s) => s.as_str().to_string(),
        _ => return None,
    };
    let flags = match crate::interp::get_property(obj, &Value::string("flags"))
        .data()
        .clone()
    {
        ValueData::String(s) => s.as_str().to_string(),
        _ => String::new(),
    };
    crate::regex::compile(&src, &flags).ok()
}

fn regex_test(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.prototype.test requires an object receiver",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let result = regexp_exec_value(interp, module, this, &input)?;
    Ok(NativeResult::Value(Value::boolean(!result.is_null())))
}

fn byte_index_to_utf16(input: &str, byte: usize) -> usize {
    input[..byte].encode_utf16().count()
}

fn length_value(index: usize) -> Value {
    if index <= i32::MAX as usize {
        Value::integer(index as i32)
    } else {
        Value::number(index as f64)
    }
}

fn set_regexp_last_index(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    value: Value,
) -> Result<(), InterpError> {
    if interp.set_property_value(module, this, &Value::string("lastIndex"), value, this)? {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "cannot assign to RegExp lastIndex",
        )))
    }
}

fn regexp_builtin_exec(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    input: JsString,
) -> Result<
    Option<(
        JsString,
        crate::regex::RegexProgram,
        crate::regex::RegexMatch,
    )>,
    InterpError,
> {
    let has_matcher = obj_as_object(this).is_some_and(|object| object.borrow().regexp.is_some());
    if !has_matcher {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.prototype.exec requires a RegExp receiver",
        )));
    }
    let prog = compile_regex_obj(this).expect("RegExp internal slot must compile");
    let global = regex_flag(this, "global");
    let sticky = regex_flag(this, "sticky");
    let stateful = global || sticky;
    let raw = interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
    let last_index = interp.to_length_value(module, raw)?;
    let start_utf16 = if stateful { last_index } else { 0 };
    if start_utf16 > input.encode_utf16().count() {
        if stateful {
            set_regexp_last_index(interp, module, this, Value::integer(0))?;
        }
        return Ok(None);
    }

    let matched = prog.run_js_string(&input, start_utf16);
    let matched = matched.filter(|result| {
        !sticky
            || result
                .full_match_utf16()
                .is_some_and(|(start, _)| start == start_utf16)
    });
    let Some(result) = matched else {
        if stateful {
            set_regexp_last_index(interp, module, this, Value::integer(0))?;
        }
        return Ok(None);
    };
    if stateful {
        let end = result
            .full_match_utf16()
            .map_or(start_utf16, |(_, end)| end);
        set_regexp_last_index(interp, module, this, length_value(end))?;
    }
    Ok(Some((input, prog, result)))
}

/// RegExpExec(R, S): honor an observable callable `exec`, validate its result,
/// and otherwise fall back to RegExpBuiltinExec only for a real matcher.
fn regexp_exec_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    input: &JsString,
) -> Result<Value, InterpError> {
    let exec = interp.get_property_value(module, regexp, &Value::string("exec"), regexp)?;
    if interp.is_callable_value(&exec)? {
        let result = interp.call_value(
            module,
            exec,
            vec![Value::string(input.clone())],
            regexp.clone(),
        )?;
        if result.is_null() || result.is_object() {
            return Ok(result);
        }
        return Err(InterpError::Throw(type_error_value(
            "RegExp exec must return an object or null",
        )));
    }
    let array_prototype = interp.array_prototype();
    match regex_exec(
        interp,
        module,
        regexp,
        &[Value::string(input.clone())],
        array_prototype,
    )? {
        NativeResult::Value(result) => Ok(result),
        _ => Err(InterpError::Internal(
            "RegExpBuiltinExec unexpectedly suspended".into(),
        )),
    }
}

fn advance_string_index(input: &JsString, index: usize, unicode: bool) -> usize {
    if !unicode {
        return index.saturating_add(1);
    }
    let units = input.code_units();
    if units
        .get(index)
        .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
        && units
            .get(index + 1)
            .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
    {
        index.saturating_add(2)
    } else {
        index.saturating_add(1)
    }
}

fn regexp_groups(
    program: &crate::regex::RegexProgram,
    matched: &crate::regex::RegexMatch,
    input: &JsString,
) -> Value {
    if program.names.is_empty() {
        return Value::undefined();
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.explicit_null_prototype = true;
        for name in program.capture_names() {
            let value = program
                .matched_named_group(matched, name)
                .and_then(|group| matched.captures_utf16.get(group).copied().flatten())
                .map(|(start, end)| {
                    Value::string(JsString::from_code_units(
                        input.code_units()[start..end].to_vec(),
                    ))
                })
                .unwrap_or_else(Value::undefined);
            data.insert_string_property(name.into(), PropertyDescriptor::data(value));
        }
    }
    Value::object(object)
}

fn regexp_indices(
    program: &crate::regex::RegexProgram,
    matched: &crate::regex::RegexMatch,
    array_proto: Option<Value>,
) -> Value {
    let values: Vec<Value> = matched
        .captures_utf16
        .iter()
        .map(|capture| {
            capture.map_or_else(Value::undefined, |(start, end)| {
                make_array(
                    vec![Value::integer(start as i32), Value::integer(end as i32)],
                    array_proto.clone(),
                )
            })
        })
        .collect();
    let indices = make_array(values.clone(), array_proto);
    let groups = if program.names.is_empty() {
        Value::undefined()
    } else {
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.explicit_null_prototype = true;
            for name in program.capture_names() {
                let value = program
                    .matched_named_group(matched, name)
                    .and_then(|group| values.get(group).cloned())
                    .unwrap_or_else(Value::undefined);
                data.insert_string_property(name.into(), PropertyDescriptor::data(value));
            }
        }
        Value::object(object)
    };
    crate::interp::set_property(&indices, &Value::string("groups"), groups);
    indices
}

fn regexp_to_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.prototype.toString requires an object receiver",
        )));
    }
    let source = interp.get_property_value(module, this, &Value::string("source"), this)?;
    let source = interp.to_primitive(module, source, crate::interp::ToPrimitiveHint::String)?;
    let source = crate::interp::to_string_of_primitive(&source)?;

    let flags = interp.get_property_value(module, this, &Value::string("flags"), this)?;
    let flags = interp.to_primitive(module, flags, crate::interp::ToPrimitiveHint::String)?;
    let flags = crate::interp::to_string_of_primitive(&flags)?;

    Ok(NativeResult::Value(Value::string(format!(
        "/{source}/{flags}"
    ))))
}

fn regex_exec(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    array_proto: Option<Value>,
) -> Result<NativeResult, InterpError> {
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    match regexp_builtin_exec(interp, module, this, input)? {
        Some((input, program, m)) => {
            // Build result array: [fullMatch, group1, group2, ...]
            let mut items = Vec::new();
            for cap in &m.captures_utf16 {
                if let Some((s, e)) = cap {
                    items.push(Value::string(JsString::from_code_units(
                        input.code_units()[*s..*e].to_vec(),
                    )));
                } else {
                    items.push(Value::undefined());
                }
            }
            // Set .index and .input on the result array.
            let arr = make_array(items, array_proto.clone());
            if let Some((start, _)) = m.full_match_utf16() {
                crate::interp::set_property(
                    &arr,
                    &Value::string("index"),
                    Value::integer(start as i32),
                );
            }
            crate::interp::set_property(
                &arr,
                &Value::string("input"),
                Value::string(input.clone()),
            );
            crate::interp::set_property(
                &arr,
                &Value::string("groups"),
                regexp_groups(&program, &m, &input),
            );
            if regex_flag(this, "hasIndices") {
                crate::interp::set_property(
                    &arr,
                    &Value::string("indices"),
                    regexp_indices(&program, &m, array_proto),
                );
            }
            Ok(NativeResult::Value(arr))
        }
        None => Ok(NativeResult::Value(Value::null())),
    }
}

fn str_match(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    array_proto: Option<Value>,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.match called on null or undefined",
        )));
    }
    let re = args.get(0).cloned().unwrap_or_else(Value::undefined);
    if !re.is_nullish() && re.is_object() {
        if let Some(matcher) =
            get_method(interp, module, &re, js_runtime::value::JsSymbol::r#match())?
        {
            return interp
                .call_value(module, matcher, vec![this.clone()], re)
                .map(NativeResult::Value);
        }
    }
    let pattern = if re.is_undefined() {
        JsString::default()
    } else {
        string_value(interp, module, re)?
    };
    let regexp = regexp_object(pattern, String::new(), interp.regexp_prototype())?;
    let input = string_value(interp, module, this.clone())?;
    let matcher = get_method(
        interp,
        module,
        &regexp,
        js_runtime::value::JsSymbol::r#match(),
    )?
    .ok_or_else(|| InterpError::Throw(type_error_value("RegExp @@match is missing")))?;
    let _ = array_proto;
    interp
        .call_value(module, matcher, vec![Value::string(input)], regexp)
        .map(NativeResult::Value)
}

fn str_match_all(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.matchAll called on null or undefined",
        )));
    }
    let regexp = args.first().cloned().unwrap_or_else(Value::undefined);
    if !regexp.is_nullish() && regexp.is_object() {
        if is_regexp(interp, module, &regexp)? {
            let flags =
                interp.get_property_value(module, &regexp, &Value::string("flags"), &regexp)?;
            if flags.is_nullish() {
                return Err(InterpError::Throw(type_error_value(
                    "RegExp flags are null or undefined",
                )));
            }
            let flags = string_value(interp, module, flags)?;
            if !flags.as_str().contains('g') {
                return Err(InterpError::Throw(type_error_value(
                    "String.prototype.matchAll requires a global RegExp",
                )));
            }
        }
        if let Some(matcher) = get_method(
            interp,
            module,
            &regexp,
            js_runtime::value::JsSymbol::match_all(),
        )? {
            return interp
                .call_value(module, matcher, vec![this.clone()], regexp)
                .map(NativeResult::Value);
        }
    }

    let string = string_value(interp, module, this.clone())?;
    let pattern = if regexp.is_undefined() {
        JsString::default()
    } else {
        string_value(interp, module, regexp)?
    };
    let matcher = regexp_object(pattern, "g".into(), interp.regexp_prototype())?;
    let method = get_method(
        interp,
        module,
        &matcher,
        js_runtime::value::JsSymbol::match_all(),
    )?
    .ok_or_else(|| InterpError::Throw(type_error_value("RegExp @@matchAll is missing")))?;
    interp
        .call_value(module, method, vec![Value::string(string)], matcher)
        .map(NativeResult::Value)
}

fn str_search(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.search called on null or undefined",
        )));
    }
    let re = args.get(0).cloned().unwrap_or_else(Value::undefined);
    if !re.is_nullish() && re.is_object() {
        if let Some(searcher) =
            get_method(interp, module, &re, js_runtime::value::JsSymbol::search())?
        {
            return interp
                .call_value(module, searcher, vec![this.clone()], re)
                .map(NativeResult::Value);
        }
    }
    let pattern = if re.is_undefined() {
        JsString::default()
    } else {
        string_value(interp, module, re)?
    };
    let regexp = regexp_object(pattern, String::new(), interp.regexp_prototype())?;
    let input = string_value(interp, module, this.clone())?;
    let searcher = get_method(
        interp,
        module,
        &regexp,
        js_runtime::value::JsSymbol::search(),
    )?
    .ok_or_else(|| InterpError::Throw(type_error_value("RegExp @@search is missing")))?;
    interp
        .call_value(module, searcher, vec![Value::string(input)], regexp)
        .map(NativeResult::Value)
}

fn regexp_symbol_match(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@match receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let flags = interp.get_property_value(module, this, &Value::string("flags"), this)?;
    let flags = string_value(interp, module, flags)?;
    let global = flags.as_str().contains('g');
    if !global {
        return regexp_exec_value(interp, module, this, &input).map(NativeResult::Value);
    }
    let full_unicode = flags.as_str().contains('u') || flags.as_str().contains('v');
    set_regexp_last_index(interp, module, this, Value::integer(0))?;
    let mut matches = Vec::new();
    loop {
        let result = regexp_exec_value(interp, module, this, &input)?;
        if result.is_null() {
            break;
        }
        let matched = interp.get_property_value(module, &result, &Value::string("0"), &result)?;
        let matched = string_value(interp, module, matched)?;
        matches.push(Value::string(matched.clone()));
        if matched.is_empty() {
            let last =
                interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
            let last = interp.to_length_value(module, last)?;
            let next = advance_string_index(&input, last, full_unicode);
            set_regexp_last_index(interp, module, this, length_value(next))?;
        }
    }
    Ok(NativeResult::Value(if matches.is_empty() {
        Value::null()
    } else {
        make_array(matches, interp.array_prototype())
    }))
}

/// ECMA-262 `SpeciesConstructor(O, %RegExp%)` for the RegExp family. Mirrors
/// the observable steps: `Get(O, "constructor")` (abrupt/getter observable),
/// the undefined/non-object/`@@species` null-undefined falls back to
/// `%RegExp%`, and a non-constructor species throws a TypeError.
fn regexp_species_constructor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &Value,
) -> Result<Value, InterpError> {
    let default = interp
        .regexp_constructor()
        .ok_or_else(|| InterpError::Throw(type_error_value("missing %RegExp% intrinsic")))?;
    let constructor =
        interp.get_property_value(module, source, &Value::string("constructor"), source)?;
    if constructor.is_undefined() {
        return Ok(default);
    }
    if !constructor.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp constructor property is not an object",
        )));
    }
    let species = interp.get_property_value(
        module,
        &constructor,
        &Value::symbol(js_runtime::value::JsSymbol::species()),
        &constructor,
    )?;
    if species.is_null() || species.is_undefined() {
        return Ok(default);
    }
    if !species
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "RegExp species is not a constructor",
        )));
    }
    Ok(species)
}

fn regexp_symbol_match_all(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    // 1. Let R be the this value.
    // 2. If Type(R) is not Object, throw a TypeError exception.
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@matchAll receiver is not an object",
        )));
    }
    // 3. Let S be ? ToString(string).
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    // 4. Let C be ? SpeciesConstructor(R, %RegExp%).
    let constructor = regexp_species_constructor(interp, module, this)?;
    // 5. Let flags be ? ToString(? Get(R, "flags")).
    let flags = interp.get_property_value(module, this, &Value::string("flags"), this)?;
    let flags = string_value(interp, module, flags)?;
    // 6. Let matcher be ? Construct(C, « R, flags »). Constructing the species
    // (or %RegExp%) runs its own observable IsRegExp(pattern) step.
    let matcher = interp.construct_value(
        module,
        constructor.clone(),
        vec![this.clone(), Value::string(flags.clone())],
        constructor,
    )?;
    // 7. Let lastIndex be ? ToLength(? Get(R, "lastIndex")).
    let last_index = interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
    let last_index = interp.to_length_value(module, last_index)?;
    // 8. Perform ? Set(matcher, "lastIndex", lastIndex, true).
    set_regexp_last_index(interp, module, &matcher, length_value(last_index))?;
    // 9-12. global / fullUnicode derive from `flags` (never `Get(matcher, ...)`).
    let global = flags.as_str().contains('g');
    let unicode = flags.as_str().contains('u') || flags.as_str().contains('v');

    let iterator = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = iterator.borrow_mut();
        data.class = "RegExp String Iterator";
        data.proto = interp.regexp_string_iterator_prototype();
        data.regexp_string_iterator = Some(js_runtime::object::RegExpStringIteratorData {
            regexp: matcher,
            string: input,
            global,
            unicode,
            done: false,
        });
    }
    Ok(NativeResult::Value(Value::object(iterator)))
}

fn regexp_string_iterator_next(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let iterator = obj_as_object(this)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error_value("invalid RegExp string iterator")))?;
    let state = iterator
        .borrow()
        .regexp_string_iterator
        .clone()
        .ok_or_else(|| InterpError::Throw(type_error_value("invalid RegExp string iterator")))?;
    if state.done {
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }

    let result = regexp_exec_value(interp, module, &state.regexp, &state.string)?;
    if result.is_null() {
        iterator
            .borrow_mut()
            .regexp_string_iterator
            .as_mut()
            .unwrap()
            .done = true;
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp exec must return an object or null",
        )));
    }
    if !state.global {
        iterator
            .borrow_mut()
            .regexp_string_iterator
            .as_mut()
            .unwrap()
            .done = true;
        return Ok(NativeResult::Value(crate::interp::iter_result(
            result, false,
        )));
    }

    let matched = interp.get_property_value(module, &result, &Value::string("0"), &result)?;
    let matched = string_value(interp, module, matched)?;
    if matched.is_empty() {
        let last_index = interp.get_property_value(
            module,
            &state.regexp,
            &Value::string("lastIndex"),
            &state.regexp,
        )?;
        let last_index = interp.to_length_value(module, last_index)?;
        let next = advance_string_index(&state.string, last_index, state.unicode);
        set_regexp_last_index(interp, module, &state.regexp, length_value(next))?;
    }
    Ok(NativeResult::Value(crate::interp::iter_result(
        result, false,
    )))
}

fn regexp_symbol_search(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@search receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let previous = interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
    if !crate::interp::same_value_runtime(&previous, &Value::integer(0)) {
        set_regexp_last_index(interp, module, this, Value::integer(0))?;
    }
    let result = regexp_exec_value(interp, module, this, &input)?;
    let current = interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
    if !crate::interp::same_value_runtime(&current, &previous) {
        set_regexp_last_index(interp, module, this, previous)?;
    }
    if result.is_null() {
        Ok(NativeResult::Value(Value::integer(-1)))
    } else {
        interp
            .get_property_value(module, &result, &Value::string("index"), &result)
            .map(NativeResult::Value)
    }
}

fn split_limit(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<&Value>,
) -> Result<usize, InterpError> {
    let Some(value) = value.filter(|value| !value.is_undefined()) else {
        return Ok(u32::MAX as usize);
    };
    let primitive = interp.to_primitive(
        module,
        (*value).clone(),
        crate::interp::ToPrimitiveHint::Number,
    )?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    Ok(if !number.is_finite() || number == 0.0 {
        0
    } else {
        number.trunc().rem_euclid(4_294_967_296.0) as usize
    })
}

fn regexp_symbol_split(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !regexp.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@split receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let constructor = regexp_species_constructor(interp, module, regexp)?;
    let flags = interp.get_property_value(module, regexp, &Value::string("flags"), regexp)?;
    let flags = string_value(interp, module, flags)?;
    let full_unicode = flags.as_str().contains('u') || flags.as_str().contains('v');
    let new_flags = if flags.as_str().contains('y') {
        flags.clone()
    } else {
        JsString::from(format!("{}y", flags.as_str()))
    };
    let splitter = interp.construct_value(
        module,
        constructor.clone(),
        vec![regexp.clone(), Value::string(new_flags)],
        constructor,
    )?;
    let limit = split_limit(interp, module, args.get(1))?;
    let array_proto = interp.array_prototype();
    if limit == 0 {
        return Ok(NativeResult::Value(make_array(Vec::new(), array_proto)));
    }
    let size = input.len();
    if size == 0 {
        let result = regexp_exec_value(interp, module, &splitter, &input)?;
        let values = if result.is_null() {
            vec![Value::string(input)]
        } else {
            Vec::new()
        };
        return Ok(NativeResult::Value(make_array(values, array_proto)));
    }

    let mut values = Vec::new();
    let mut p = 0usize;
    let mut q = 0usize;
    while q < size {
        set_regexp_last_index(interp, module, &splitter, length_value(q))?;
        let result = regexp_exec_value(interp, module, &splitter, &input)?;
        if result.is_null() {
            q = advance_string_index(&input, q, full_unicode);
            continue;
        }
        let end =
            interp.get_property_value(module, &splitter, &Value::string("lastIndex"), &splitter)?;
        let end = interp.to_length_value(module, end)?.min(size);
        if end == p {
            q = advance_string_index(&input, q, full_unicode);
            continue;
        }
        values.push(Value::string(JsString::from_code_units(
            input.code_units()[p..q].to_vec(),
        )));
        if values.len() == limit {
            return Ok(NativeResult::Value(make_array(values, array_proto)));
        }
        p = end;
        let length =
            interp.get_property_value(module, &result, &Value::string("length"), &result)?;
        let captures = interp.to_length_value(module, length)?.saturating_sub(1);
        for index in 1..=captures {
            let capture = interp.get_property_value(
                module,
                &result,
                &Value::string(index.to_string()),
                &result,
            )?;
            values.push(capture);
            if values.len() == limit {
                return Ok(NativeResult::Value(make_array(values, array_proto)));
            }
        }
        q = p;
    }
    values.push(Value::string(JsString::from_code_units(
        input.code_units()[p..size].to_vec(),
    )));
    Ok(NativeResult::Value(make_array(values, array_proto)))
}

// ============================================================================
// CopyDataProperties — shared runtime helper for object spread and object rest
// ============================================================================
//
// ECMA-262 reference: `CopyDataProperties ( target, source, excludedItems )`.
//
// Both object-spread (`{ ...x }`) and object-rest (`{ a, ...rest }`) lower to
// the same opcode, which calls this helper. The handler in `interp.rs` is
// responsible for creating a fresh ordinary object whose `[[Prototype]]` is the
// current realm's `%ObjectPrototype%`; this function only writes the copied
// properties onto that target.
//
// Stack contract consumed by the `CopyDataProperties` opcode:
//     [target, source, excluded]  ->  [target]
// where `excluded` is an `Array` whose elements are the already-evaluated
// property keys (strings or symbols) to omit from the rest.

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
        ValueData::Object(_) | ValueData::Function(_) | ValueData::Generator(_, _) => {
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
fn array_proto_iterator(
    interp: &Interpreter,
    this: &Value,
    kind: CollectionIteratorKind,
) -> Result<NativeResult, InterpError> {
    let source = interp.to_object(this)?;
    Ok(NativeResult::Value(make_collection_iterator(
        IteratorSource::Indexed(source),
        kind,
        interp.array_iterator_prototype(),
        "Array Iterator",
    )))
}

/// `%StringPrototype%[Symbol.iterator]`: RequireObjectCoercible followed by
/// ToString, then a fresh code-point iterator.
fn string_proto_iterator(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String iterator receiver is null or undefined",
        )));
    }
    let primitive =
        interp.to_primitive(module, this.clone(), crate::interp::ToPrimitiveHint::String)?;
    let string = match primitive.data() {
        ValueData::String(string) => string.clone(),
        _ => JsString::new(crate::interp::to_string_of_primitive(&primitive)?),
    };
    Ok(NativeResult::Value(make_collection_iterator(
        IteratorSource::String(string),
        CollectionIteratorKind::Value,
        interp.string_iterator_prototype(),
        "String Iterator",
    )))
}

fn index_iterator_next(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let iterator = crate::interp::obj_as_object(this)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error_value("invalid iterator receiver")))?;
    let (source, index, kind) = {
        let data = iterator.borrow();
        let state = data
            .iterator
            .as_ref()
            .ok_or_else(|| InterpError::Throw(type_error_value("invalid iterator receiver")))?;
        (state.source.clone(), state.next_index, state.kind)
    };
    let Some(source) = source else {
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    };

    let next = match source {
        IteratorSource::Indexed(source) => {
            if crate::interp::obj_as_object(&source)
                .and_then(|object| object.borrow().typed_array.clone())
                .is_some_and(|view| view.current_length().is_none())
            {
                return Err(InterpError::Throw(type_error_value(
                    "TypedArray iterator source is out of bounds",
                )));
            }
            let length =
                interp.get_property_value(module, &source, &Value::string("length"), &source)?;
            let length = interp.to_length_value(module, length)?;
            if index >= length {
                None
            } else {
                iterator.borrow_mut().iterator.as_mut().unwrap().next_index += 1;
                let key = if index <= i32::MAX as usize {
                    Value::integer(index as i32)
                } else {
                    Value::number(index as f64)
                };
                let value = match kind {
                    CollectionIteratorKind::Key => key.clone(),
                    CollectionIteratorKind::Value | CollectionIteratorKind::KeyValue => interp
                        .get_property_value(
                            module,
                            &source,
                            &Value::string(index.to_string()),
                            &source,
                        )?,
                };
                Some(match kind {
                    CollectionIteratorKind::Key | CollectionIteratorKind::Value => value,
                    CollectionIteratorKind::KeyValue => {
                        make_array(vec![key, value], interp.array_prototype())
                    }
                })
            }
        }
        IteratorSource::String(string) => {
            let units = string.code_units();
            if index >= units.len() {
                None
            } else {
                let width = if (0xd800..=0xdbff).contains(&units[index])
                    && units
                        .get(index + 1)
                        .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
                {
                    2
                } else {
                    1
                };
                iterator.borrow_mut().iterator.as_mut().unwrap().next_index += width;
                Some(Value::string(JsString::from_code_units(
                    units[index..index + width].to_vec(),
                )))
            }
        }
        IteratorSource::Map(collection) => {
            let data = collection.borrow();
            let Some(CollectionData::Map(entries)) = data.collection.as_ref() else {
                return Err(InterpError::Throw(type_error_value(
                    "iterator source is not a Map",
                )));
            };
            let mut cursor = index;
            let mut found = None;
            while cursor < entries.len() {
                let entry = entries[cursor].clone();
                cursor += 1;
                if let Some((key, value)) = entry {
                    found = Some(match kind {
                        CollectionIteratorKind::Key => key,
                        CollectionIteratorKind::Value => value,
                        CollectionIteratorKind::KeyValue => {
                            make_array(vec![key, value], interp.array_prototype())
                        }
                    });
                    break;
                }
            }
            iterator.borrow_mut().iterator.as_mut().unwrap().next_index = cursor;
            found
        }
        IteratorSource::Set(collection) => {
            let data = collection.borrow();
            let Some(CollectionData::Set(entries)) = data.collection.as_ref() else {
                return Err(InterpError::Throw(type_error_value(
                    "iterator source is not a Set",
                )));
            };
            let mut cursor = index;
            let mut found = None;
            while cursor < entries.len() {
                let entry = entries[cursor].clone();
                cursor += 1;
                if let Some(value) = entry {
                    found = Some(match kind {
                        CollectionIteratorKind::Key | CollectionIteratorKind::Value => value,
                        CollectionIteratorKind::KeyValue => {
                            make_array(vec![value.clone(), value], interp.array_prototype())
                        }
                    });
                    break;
                }
            }
            iterator.borrow_mut().iterator.as_mut().unwrap().next_index = cursor;
            found
        }
    };
    if let Some(value) = next {
        Ok(NativeResult::Value(crate::interp::iter_result(
            value, false,
        )))
    } else {
        iterator.borrow_mut().iterator.as_mut().unwrap().source = None;
        Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )))
    }
}

fn make_collection_iterator(
    source: IteratorSource,
    kind: CollectionIteratorKind,
    proto: Option<Value>,
    class: &'static str,
) -> Value {
    let handle = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = handle.borrow_mut();
        b.class = class;
        b.proto = proto;
        b.iterator = Some(IteratorData {
            source: Some(source),
            next_index: 0,
            kind,
        });
    }
    Value::object(handle)
}

fn iterator_prototype_setter(
    interp: &mut Interpreter,
    this: &Value,
    args: &[Value],
    native: u16,
) -> Result<NativeResult, InterpError> {
    let receiver = obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "Iterator prototype accessor receiver is not an object",
        ))
    })?;
    let home = interp
        .iterator_prototype_handle()
        .ok_or_else(|| InterpError::Internal("Iterator prototype is not initialized".into()))?;
    if Rc::ptr_eq(&receiver, &home) {
        return Err(InterpError::Throw(type_error_value(
            "Iterator prototype intrinsic property is read-only",
        )));
    }
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let mut data = receiver.borrow_mut();
    let descriptor = PropertyDescriptor::Data {
        value,
        attr: Attribute {
            writable: true,
            enumerable: true,
            configurable: true,
        },
    };
    if native == id::ITERATOR_PROTO_CONSTRUCTOR_SET {
        if data.non_extensible && !data.properties.contains_key("constructor") {
            return Err(InterpError::Throw(type_error_value(
                "Iterator prototype accessor receiver is not extensible",
            )));
        }
        data.insert_string_property("constructor".into(), descriptor);
    } else {
        let symbol = js_runtime::value::JsSymbol::to_string_tag().id;
        if data.non_extensible && !data.symbol_properties.contains_key(&symbol) {
            return Err(InterpError::Throw(type_error_value(
                "Iterator prototype accessor receiver is not extensible",
            )));
        }
        data.insert_symbol_property(symbol, descriptor);
    }
    Ok(NativeResult::Value(Value::undefined()))
}

fn iterator_prototype_dispose(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let method = interp.get_property_value(modules, this, &Value::string("return"), this)?;
    if !matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        if !interp.is_callable_value(&method)? {
            return Err(InterpError::Throw(type_error_value(
                "iterator return method is not callable",
            )));
        }
        interp.call_value(modules, method, Vec::new(), this.clone())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

fn close_iterator_preserving_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterator: Value,
) {
    let Ok(method) =
        interp.get_property_value(modules, &iterator, &Value::string("return"), &iterator)
    else {
        return;
    };
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return;
    }
    if interp.is_callable_value(&method).ok() != Some(true) {
        return;
    }
    let _ = interp.call_value(modules, method, Vec::new(), iterator);
}

#[derive(Clone)]
struct DirectIterator {
    iterator: Value,
    next_method: Value,
    done: bool,
}

fn direct_iterator(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<DirectIterator, InterpError> {
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator helper receiver is not an object",
        )));
    }
    let next_method = interp.get_property_value(modules, value, &Value::string("next"), value)?;
    Ok(DirectIterator {
        iterator: value.clone(),
        next_method,
        done: false,
    })
}

fn direct_iterator_step_value(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut DirectIterator,
) -> Result<Option<Value>, InterpError> {
    if record.done {
        return Ok(None);
    }
    if !interp.is_callable_value(&record.next_method)? {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator.next is not callable",
        )));
    }
    let result = interp.call_value(
        modules,
        record.next_method.clone(),
        Vec::new(),
        record.iterator.clone(),
    )?;
    if !result.is_object() {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator result is not an object",
        )));
    }
    let done = interp.get_property_value(modules, &result, &Value::string("done"), &result)?;
    if is_truthy(&done) {
        record.done = true;
        return Ok(None);
    }
    interp
        .get_property_value(modules, &result, &Value::string("value"), &result)
        .map(Some)
}

fn iterator_record_step_value(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut js_runtime::value::IteratorRecord,
) -> Result<Option<Value>, InterpError> {
    if record.done {
        return Ok(None);
    }
    if !interp.is_callable_value(&record.next_method)? {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator.next is not callable",
        )));
    }
    let result = interp.call_value(
        modules,
        record.next_method.clone(),
        Vec::new(),
        record.iterator.clone(),
    )?;
    if !result.is_object() {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator result is not an object",
        )));
    }
    let done = interp.get_property_value(modules, &result, &Value::string("done"), &result)?;
    if is_truthy(&done) {
        record.done = true;
        return Ok(None);
    }
    interp
        .get_property_value(modules, &result, &Value::string("value"), &result)
        .map(Some)
}

fn flat_map_inner_record(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    mapped: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    if !mapped.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.flatMap mapper result is not an object",
        )));
    }
    let method = interp.get_property_value(
        modules,
        &mapped,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &mapped,
    )?;
    let iterator = if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        mapped
    } else {
        if !interp.is_callable_value(&method)? {
            return Err(InterpError::Throw(type_error_value(
                "flatMap iterator method is not callable",
            )));
        }
        let iterator = interp.call_value(modules, method, Vec::new(), mapped)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "flatMap iterator method returned a non-object",
            )));
        }
        iterator
    };
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    Ok(js_runtime::value::IteratorRecord {
        iterator,
        next_method,
        done: false,
        async_from_sync: false,
    })
}

fn close_direct_iterator_normal(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut DirectIterator,
) -> Result<(), InterpError> {
    if record.done {
        return Ok(());
    }
    record.done = true;
    let method = interp.get_property_value(
        modules,
        &record.iterator,
        &Value::string("return"),
        &record.iterator,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return Ok(());
    }
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator return method is not callable",
        )));
    }
    let result = interp.call_value(modules, method, Vec::new(), record.iterator.clone())?;
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator return result is not an object",
        )));
    }
    Ok(())
}

fn close_direct_iterator_preserving_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut DirectIterator,
) {
    if record.done {
        return;
    }
    record.done = true;
    close_iterator_preserving_throw(interp, modules, record.iterator.clone());
}

fn iterator_prototype_map(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.map receiver is not an object",
        )));
    }
    let mapper = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&mapper)? {
        let original = type_error_value("Iterator.prototype.map mapper is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    // GetIteratorDirect: capture `next` exactly once, without validating
    // callability until IteratorNext is actually performed.
    let next_method = interp.get_property_value(modules, this, &Value::string("next"), this)?;
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: Some(js_runtime::value::IteratorRecord {
                iterator: this.clone(),
                next_method,
                done: false,
                async_from_sync: false,
            }),
            state: IteratorHelperState::SuspendedStart,
            kind: IteratorHelperKind::Map { mapper, counter: 0 },
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

fn make_iterator_helper(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterator: Value,
    kind: IteratorHelperKind,
) -> Result<NativeResult, InterpError> {
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: Some(js_runtime::value::IteratorRecord {
                iterator,
                next_method,
                done: false,
                async_from_sync: false,
            }),
            state: IteratorHelperState::SuspendedStart,
            kind,
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

fn iterator_prototype_filter(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.filter receiver is not an object",
        )));
    }
    let predicate = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&predicate)? {
        let original = type_error_value("Iterator.prototype.filter predicate is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    make_iterator_helper(
        interp,
        modules,
        this.clone(),
        IteratorHelperKind::Filter {
            predicate,
            counter: 0,
        },
    )
}

fn iterator_prototype_flat_map(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.flatMap receiver is not an object",
        )));
    }
    let mapper = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&mapper)? {
        let original = type_error_value("Iterator.prototype.flatMap mapper is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    make_iterator_helper(
        interp,
        modules,
        this.clone(),
        IteratorHelperKind::FlatMap {
            mapper,
            counter: 0,
            inner: None,
        },
    )
}

fn object_inherits_from(value: &Value, prototype: &JsObject) -> bool {
    let mut current = obj_as_object(value).cloned();
    let mut seen = HashSet::new();
    while let Some(object) = current {
        let identity = Rc::as_ptr(&object) as usize;
        if !seen.insert(identity) {
            return false;
        }
        if Rc::ptr_eq(&object, prototype) {
            return true;
        }
        current = object
            .borrow()
            .proto
            .as_ref()
            .and_then(obj_as_object)
            .cloned();
    }
    false
}

fn iterator_from(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    let source = match source.data() {
        // Keep the primitive receiver through observable [[Get]]/Call. The
        // property walk boxes only for lookup, so a String.prototype accessor
        // still receives the original primitive as `this`.
        ValueData::String(_) => source,
        _ if source.is_object() => source,
        _ => {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.from input is not an object or string",
            )))
        }
    };
    let iterator_method = interp.get_property_value(
        modules,
        &source,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &source,
    )?;
    let iterator = if matches!(
        iterator_method.data(),
        ValueData::Undefined | ValueData::Null
    ) {
        source
    } else {
        if !interp.is_callable_value(&iterator_method)? {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.from iterator method is not callable",
            )));
        }
        let iterator = interp.call_value(modules, iterator_method, Vec::new(), source)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.from iterator method returned a non-object",
            )));
        }
        iterator
    };
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    let iterator_proto = interp
        .iterator_prototype_handle()
        .ok_or_else(|| InterpError::Internal("Iterator prototype is not initialized".into()))?;
    if object_inherits_from(&iterator, &iterator_proto) {
        return Ok(NativeResult::Value(iterator));
    }
    let proto = interp.iterator_wrapper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator wrapper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator";
        data.proto = Some(proto);
        data.wrapped_iterator = Some(WrappedIteratorData {
            iterator,
            next_method,
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

fn iterator_concat(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let mut iterables = Vec::with_capacity(args.len());
    for item in args {
        if !item.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.concat item is not an object",
            )));
        }
        let method = interp.get_property_value(
            modules,
            item,
            &Value::symbol(js_runtime::value::JsSymbol::iterator()),
            item,
        )?;
        if matches!(method.data(), ValueData::Undefined | ValueData::Null)
            || !interp.is_callable_value(&method)?
        {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.concat item is not iterable",
            )));
        }
        iterables.push((item.clone(), method));
    }
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: None,
            state: IteratorHelperState::SuspendedStart,
            kind: IteratorHelperKind::Concat {
                iterables,
                index: 0,
                inner: None,
            },
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

fn iterator_zip_options(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    options: Value,
) -> Result<(IteratorZipMode, Option<Value>), InterpError> {
    if !options.is_undefined() && !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.zip options must be an object",
        )));
    }
    if options.is_undefined() {
        return Ok((IteratorZipMode::Shortest, None));
    }
    let mode = interp.get_property_value(modules, &options, &Value::string("mode"), &options)?;
    let mode = match mode.data() {
        ValueData::Undefined => IteratorZipMode::Shortest,
        ValueData::String(value) if value.as_str() == "shortest" => IteratorZipMode::Shortest,
        ValueData::String(value) if value.as_str() == "longest" => IteratorZipMode::Longest,
        ValueData::String(value) if value.as_str() == "strict" => IteratorZipMode::Strict,
        _ => {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.zip mode is invalid",
            )))
        }
    };
    let padding = if mode == IteratorZipMode::Longest {
        let value =
            interp.get_property_value(modules, &options, &Value::string("padding"), &options)?;
        if !value.is_undefined() && !value.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.zip padding must be an object",
            )));
        }
        (!value.is_undefined()).then_some(value)
    } else {
        None
    };
    Ok((mode, padding))
}

fn get_iterator_from_method(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
    method: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator method is not callable",
        )));
    }
    let iterator = interp.call_value(modules, method, Vec::new(), value)?;
    if !iterator.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator method returned a non-object",
        )));
    }
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    Ok(js_runtime::value::IteratorRecord {
        iterator,
        next_method,
        done: false,
        async_from_sync: false,
    })
}

fn get_sync_iterator(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    let method = interp.get_property_value(
        modules,
        &value,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &value,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return Err(InterpError::Throw(type_error_value(
            "value is not iterable",
        )));
    }
    get_iterator_from_method(interp, modules, value, method)
}

fn get_iterator_flattenable(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "joint iteration input must be an object",
        )));
    }
    let method = interp.get_property_value(
        modules,
        &value,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &value,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        let next_method =
            interp.get_property_value(modules, &value, &Value::string("next"), &value)?;
        return Ok(js_runtime::value::IteratorRecord {
            iterator: value,
            next_method,
            done: false,
            async_from_sync: false,
        });
    }
    get_iterator_from_method(interp, modules, value, method)
}

fn close_iterator_records_preserving_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    records: &mut [js_runtime::value::IteratorRecord],
) {
    for record in records.iter_mut().rev() {
        if !record.done {
            record.done = true;
            close_iterator_preserving_throw(interp, modules, record.iterator.clone());
        }
    }
}

fn close_iterator_records_normal(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    records: &mut [js_runtime::value::IteratorRecord],
) -> Result<(), InterpError> {
    let mut first_error = None;
    for record in records.iter_mut().rev() {
        if record.done {
            continue;
        }
        record.done = true;
        if first_error.is_some() {
            close_iterator_preserving_throw(interp, modules, record.iterator.clone());
            continue;
        }
        let mut direct = DirectIterator {
            iterator: record.iterator.clone(),
            next_method: record.next_method.clone(),
            done: false,
        };
        if let Err(error) = close_direct_iterator_normal(interp, modules, &mut direct) {
            first_error = Some(error);
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn collect_zip_records(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterables: Value,
) -> Result<Vec<js_runtime::value::IteratorRecord>, InterpError> {
    let mut input = get_sync_iterator(interp, modules, iterables)?;
    let mut records = Vec::new();
    loop {
        let value = match iterator_record_step_value(interp, modules, &mut input) {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(records),
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                return Err(error);
            }
        };
        match get_iterator_flattenable(interp, modules, value) {
            Ok(record) => records.push(record),
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                close_iterator_preserving_throw(interp, modules, input.iterator);
                return Err(error);
            }
        }
    }
}

fn collect_zip_keyed_records(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterables: Value,
) -> Result<(Vec<js_runtime::value::IteratorRecord>, Vec<PropertyKey>), InterpError> {
    let mut records = Vec::new();
    let mut keys = Vec::new();
    let all_keys = interp.own_property_keys(modules, &iterables)?;
    for key in all_keys {
        let descriptor = match interp.get_own_property(modules, &iterables, &key) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                return Err(error);
            }
        };
        if !descriptor.is_some_and(|descriptor| descriptor.enumerable()) {
            continue;
        }
        let value =
            match interp.get_property_value(modules, &iterables, &key.to_value(), &iterables) {
                Ok(value) => value,
                Err(error) => {
                    close_iterator_records_preserving_throw(interp, modules, &mut records);
                    return Err(error);
                }
            };
        if value.is_undefined() {
            continue;
        }
        match get_iterator_flattenable(interp, modules, value) {
            Ok(record) => {
                keys.push(key);
                records.push(record);
            }
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                return Err(error);
            }
        }
    }
    Ok((records, keys))
}

fn zip_padding_from_iterator(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    padding: Value,
    count: usize,
    records: &mut [js_runtime::value::IteratorRecord],
) -> Result<Vec<Value>, InterpError> {
    let mut padding_iter = match get_sync_iterator(interp, modules, padding) {
        Ok(record) => record,
        Err(error) => {
            close_iterator_records_preserving_throw(interp, modules, records);
            return Err(error);
        }
    };
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        if padding_iter.done {
            values.push(Value::undefined());
            continue;
        }
        match iterator_record_step_value(interp, modules, &mut padding_iter) {
            Ok(Some(value)) => values.push(value),
            Ok(None) => values.push(Value::undefined()),
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, records);
                return Err(error);
            }
        }
    }
    if !padding_iter.done {
        let mut direct = DirectIterator {
            iterator: padding_iter.iterator,
            next_method: padding_iter.next_method,
            done: false,
        };
        if let Err(error) = close_direct_iterator_normal(interp, modules, &mut direct) {
            close_iterator_records_preserving_throw(interp, modules, records);
            return Err(error);
        }
    }
    Ok(values)
}

fn iterator_zip(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: &[Value],
    keyed: bool,
) -> Result<NativeResult, InterpError> {
    let iterables = args.first().cloned().unwrap_or_else(Value::undefined);
    if !iterables.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.zip input must be an object",
        )));
    }
    let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let (mode, padding_option) = iterator_zip_options(interp, modules, options)?;
    let (mut records, keys) = if keyed {
        let (records, keys) = collect_zip_keyed_records(interp, modules, iterables)?;
        (records, Some(keys))
    } else {
        (collect_zip_records(interp, modules, iterables)?, None)
    };
    let padding = if mode != IteratorZipMode::Longest {
        Vec::new()
    } else if let Some(option) = padding_option {
        if let Some(keys) = &keys {
            let mut values = Vec::with_capacity(keys.len());
            for key in keys {
                match interp.get_property_value(modules, &option, &key.to_value(), &option) {
                    Ok(value) => values.push(value),
                    Err(error) => {
                        close_iterator_records_preserving_throw(interp, modules, &mut records);
                        return Err(error);
                    }
                }
            }
            values
        } else {
            zip_padding_from_iterator(interp, modules, option, records.len(), &mut records)?
        }
    } else {
        vec![Value::undefined(); records.len()]
    };
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: None,
            state: IteratorHelperState::SuspendedStart,
            kind: IteratorHelperKind::Zip {
                records,
                mode,
                padding,
                keys,
            },
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

fn wrapped_iterator(this: &Value) -> Result<WrappedIteratorData, InterpError> {
    obj_as_object(this)
        .and_then(|object| object.borrow().wrapped_iterator.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Iterator wrapper receiver has no [[Iterated]] slot",
            ))
        })
}

fn iterator_wrapper_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let wrapped = wrapped_iterator(this)?;
    if !interp.is_callable_value(&wrapped.next_method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator.next is not callable",
        )));
    }
    let result = interp.call_value(modules, wrapped.next_method, Vec::new(), wrapped.iterator)?;
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator result is not an object",
        )));
    }
    Ok(NativeResult::Value(result))
}

fn iterator_wrapper_return(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let wrapped = wrapped_iterator(this)?;
    let method = interp.get_property_value(
        modules,
        &wrapped.iterator,
        &Value::string("return"),
        &wrapped.iterator,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator return method is not callable",
        )));
    }
    let result = interp.call_value(modules, method, Vec::new(), wrapped.iterator)?;
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator return result is not an object",
        )));
    }
    Ok(NativeResult::Value(result))
}

fn iterator_prototype_limit(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    take: bool,
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator helper receiver is not an object",
        )));
    }
    let raw_limit = args.first().cloned().unwrap_or_else(Value::undefined);
    let converted = (|| -> Result<f64, InterpError> {
        let primitive =
            interp.to_primitive(modules, raw_limit, crate::interp::ToPrimitiveHint::Number)?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        if number.is_nan() {
            return Err(InterpError::Throw(range_error_value(
                "Iterator helper limit must be a non-negative number",
            )));
        }
        let integer = if number == 0.0 { 0.0 } else { number.trunc() };
        if integer < 0.0 {
            return Err(InterpError::Throw(range_error_value(
                "Iterator helper limit must be a non-negative number",
            )));
        }
        Ok(integer)
    })();
    let limit = match converted {
        Ok(limit) => limit,
        Err(error) => {
            close_iterator_preserving_throw(interp, modules, this.clone());
            return Err(error);
        }
    };
    make_iterator_helper(
        interp,
        modules,
        this.clone(),
        if take {
            IteratorHelperKind::Take { remaining: limit }
        } else {
            IteratorHelperKind::Drop { remaining: limit }
        },
    )
}

#[derive(Clone, Copy)]
enum TerminalKind {
    Every,
    Some,
    Find,
    ForEach,
}

fn iterator_prototype_terminal(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: TerminalKind,
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator helper receiver is not an object",
        )));
    }
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        let original = type_error_value("Iterator helper callback is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    let mut record = direct_iterator(interp, modules, this)?;
    let mut counter = 0_u64;
    loop {
        let value = match direct_iterator_step_value(interp, modules, &mut record) {
            Ok(Some(value)) => value,
            Ok(None) => {
                let result = match kind {
                    TerminalKind::Every => Value::boolean(true),
                    TerminalKind::Some => Value::boolean(false),
                    TerminalKind::Find | TerminalKind::ForEach => Value::undefined(),
                };
                return Ok(NativeResult::Value(result));
            }
            Err(error) => return Err(error),
        };
        let selected = match interp.call_value(
            modules,
            callback.clone(),
            vec![value.clone(), Value::number(counter as f64)],
            Value::undefined(),
        ) {
            Ok(result) => result,
            Err(error) => {
                close_direct_iterator_preserving_throw(interp, modules, &mut record);
                return Err(error);
            }
        };
        counter = counter.checked_add(1).ok_or_else(|| {
            InterpError::Throw(range_error_value("Iterator helper counter overflowed"))
        })?;
        let truthy = is_truthy(&selected);
        let early = match kind {
            TerminalKind::Every if !truthy => Some(Value::boolean(false)),
            TerminalKind::Some if truthy => Some(Value::boolean(true)),
            TerminalKind::Find if truthy => Some(value),
            TerminalKind::ForEach
            | TerminalKind::Every
            | TerminalKind::Some
            | TerminalKind::Find => None,
        };
        if let Some(result) = early {
            close_direct_iterator_normal(interp, modules, &mut record)?;
            return Ok(NativeResult::Value(result));
        }
    }
}

fn iterator_prototype_to_array(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let mut record = direct_iterator(interp, modules, this)?;
    let mut values = Vec::new();
    loop {
        match direct_iterator_step_value(interp, modules, &mut record) {
            Ok(Some(value)) => values.push(value),
            Ok(None) => {
                return Ok(NativeResult::Value(make_array(
                    values,
                    interp.array_prototype(),
                )))
            }
            Err(error) => return Err(error),
        }
    }
}

fn iterator_prototype_reduce(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.reduce receiver is not an object",
        )));
    }
    let reducer = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&reducer)? {
        let original = type_error_value("Iterator.prototype.reduce reducer is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    let mut record = direct_iterator(interp, modules, this)?;
    let has_initial = args.len() > 1;
    let mut accumulator = if has_initial {
        args[1].clone()
    } else {
        match direct_iterator_step_value(interp, modules, &mut record)? {
            Some(value) => value,
            None => {
                return Err(InterpError::Throw(type_error_value(
                    "Reduce of empty iterator with no initial value",
                )))
            }
        }
    };
    let mut counter = if has_initial { 0_u64 } else { 1_u64 };
    loop {
        let value = match direct_iterator_step_value(interp, modules, &mut record) {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(NativeResult::Value(accumulator)),
            Err(error) => return Err(error),
        };
        accumulator = match interp.call_value(
            modules,
            reducer.clone(),
            vec![accumulator, value, Value::number(counter as f64)],
            Value::undefined(),
        ) {
            Ok(value) => value,
            Err(error) => {
                close_direct_iterator_preserving_throw(interp, modules, &mut record);
                return Err(error);
            }
        };
        counter = counter.checked_add(1).ok_or_else(|| {
            InterpError::Throw(range_error_value("Iterator helper counter overflowed"))
        })?;
    }
}

fn iterator_helper_handle(this: &Value) -> Result<JsObject, InterpError> {
    let object = obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "Iterator Helper receiver is not an object",
        ))
    })?;
    if object.borrow().iterator_helper.is_none() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator Helper receiver has no helper state",
        )));
    }
    Ok(object)
}

fn finish_iterator_helper(object: &JsObject) {
    if let Some(helper) = object.borrow_mut().iterator_helper.as_mut() {
        helper.state = IteratorHelperState::Completed;
        if let Some(iterated) = helper.iterated.as_mut() {
            iterated.done = true;
        }
    }
}

fn iterator_concat_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    object: &JsObject,
) -> Result<NativeResult, InterpError> {
    loop {
        let (inner, next_item) = {
            let data = object.borrow();
            let IteratorHelperKind::Concat {
                iterables,
                index,
                inner,
            } = &data.iterator_helper.as_ref().unwrap().kind
            else {
                unreachable!()
            };
            (inner.clone(), iterables.get(*index).cloned())
        };
        if let Some(mut inner) = inner {
            match iterator_record_step_value(interp, modules, &mut inner)? {
                Some(value) => {
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Concat { inner: slot, .. } = &mut helper.kind {
                        *slot = Some(inner);
                    }
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        value, false,
                    )));
                }
                None => {
                    let mut data = object.borrow_mut();
                    if let IteratorHelperKind::Concat { index, inner, .. } =
                        &mut data.iterator_helper.as_mut().unwrap().kind
                    {
                        *index += 1;
                        *inner = None;
                    }
                    continue;
                }
            }
        }
        let Some((iterable, method)) = next_item else {
            finish_iterator_helper(object);
            return Ok(NativeResult::Value(crate::interp::iter_result(
                Value::undefined(),
                true,
            )));
        };
        let iterator = interp.call_value(modules, method, Vec::new(), iterable)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.concat iterator method returned a non-object",
            )));
        }
        let next_method =
            interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
        let mut data = object.borrow_mut();
        if let IteratorHelperKind::Concat { inner, .. } =
            &mut data.iterator_helper.as_mut().unwrap().kind
        {
            *inner = Some(js_runtime::value::IteratorRecord {
                iterator,
                next_method,
                done: false,
                async_from_sync: false,
            });
        }
    }
}

fn zip_result(
    values: Vec<Value>,
    keys: Option<&[PropertyKey]>,
    array_proto: Option<Value>,
) -> Value {
    let Some(keys) = keys else {
        return make_array(values, array_proto);
    };
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.explicit_null_prototype = true;
        for (key, value) in keys.iter().zip(values) {
            match key {
                PropertyKey::String(key) => {
                    data.insert_string_property(key.clone(), PropertyDescriptor::data(value));
                }
                PropertyKey::Symbol(key) => {
                    data.insert_symbol_property(key.id, PropertyDescriptor::data(value));
                }
            }
        }
    }
    Value::object(object)
}

fn iterator_zip_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    object: &JsObject,
) -> Result<NativeResult, InterpError> {
    let (mut records, mode, padding, keys) = {
        let data = object.borrow();
        let IteratorHelperKind::Zip {
            records,
            mode,
            padding,
            keys,
        } = &data.iterator_helper.as_ref().unwrap().kind
        else {
            unreachable!()
        };
        (records.clone(), *mode, padding.clone(), keys.clone())
    };
    if records.is_empty() {
        finish_iterator_helper(object);
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }

    let mut values = Vec::with_capacity(records.len());
    for index in 0..records.len() {
        if records[index].done {
            debug_assert_eq!(mode, IteratorZipMode::Longest);
            values.push(padding[index].clone());
            continue;
        }
        let step = iterator_record_step_value(interp, modules, &mut records[index]);
        let value = match step {
            Ok(value) => value,
            Err(error) => {
                records[index].done = true;
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                finish_iterator_helper(object);
                return Err(error);
            }
        };
        if let Some(value) = value {
            values.push(value);
            continue;
        }

        match mode {
            IteratorZipMode::Shortest => {
                let close = close_iterator_records_normal(interp, modules, &mut records);
                finish_iterator_helper(object);
                close?;
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }
            IteratorZipMode::Longest => values.push(padding[index].clone()),
            IteratorZipMode::Strict if index != 0 => {
                let error = type_error_value("Iterator.zip inputs have different lengths");
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                finish_iterator_helper(object);
                return Err(InterpError::Throw(error));
            }
            IteratorZipMode::Strict => {
                for remaining in records.iter_mut().skip(1) {
                    match iterator_record_step_value(interp, modules, remaining) {
                        Ok(None) => {}
                        Ok(Some(_)) => {
                            let error =
                                type_error_value("Iterator.zip inputs have different lengths");
                            close_iterator_records_preserving_throw(interp, modules, &mut records);
                            finish_iterator_helper(object);
                            return Err(InterpError::Throw(error));
                        }
                        Err(error) => {
                            remaining.done = true;
                            close_iterator_records_preserving_throw(interp, modules, &mut records);
                            finish_iterator_helper(object);
                            return Err(error);
                        }
                    }
                }
                finish_iterator_helper(object);
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }
        }
    }

    if mode == IteratorZipMode::Longest && records.iter().all(|record| record.done) {
        finish_iterator_helper(object);
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    let value = zip_result(values, keys.as_deref(), interp.array_prototype());
    {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        if let IteratorHelperKind::Zip {
            records: stored, ..
        } = &mut helper.kind
        {
            *stored = records;
        }
        helper.state = IteratorHelperState::SuspendedYield;
    }
    Ok(NativeResult::Value(crate::interp::iter_result(
        value, false,
    )))
}

fn helper_inner_record(
    helper: &mut IteratorHelperData,
) -> Option<js_runtime::value::IteratorRecord> {
    match &mut helper.kind {
        IteratorHelperKind::FlatMap { inner, .. } | IteratorHelperKind::Concat { inner, .. } => {
            inner.take()
        }
        _ => None,
    }
}

fn iterator_helper_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let object = iterator_helper_handle(this)?;
    let (iterator, next_method) = {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        match helper.state {
            IteratorHelperState::Executing => {
                return Err(InterpError::Throw(type_error_value(
                    "Iterator Helper is already executing",
                )))
            }
            IteratorHelperState::Completed => {
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )))
            }
            IteratorHelperState::SuspendedStart | IteratorHelperState::SuspendedYield => {}
        }
        helper.state = IteratorHelperState::Executing;
        if matches!(helper.kind, IteratorHelperKind::Concat { .. }) {
            drop(data);
            let outcome = iterator_concat_next(interp, modules, &object);
            if outcome.is_err() {
                let inner = {
                    let mut data = object.borrow_mut();
                    helper_inner_record(data.iterator_helper.as_mut().unwrap())
                };
                if let Some(inner) = inner.filter(|inner| !inner.done) {
                    close_iterator_preserving_throw(interp, modules, inner.iterator);
                }
                finish_iterator_helper(&object);
            }
            return outcome;
        }
        if matches!(helper.kind, IteratorHelperKind::Zip { .. }) {
            drop(data);
            return iterator_zip_next(interp, modules, &object);
        }
        let iterated = helper.iterated.as_ref().ok_or_else(|| {
            InterpError::Internal("Iterator helper kind has no outer iterator".into())
        })?;
        (iterated.iterator.clone(), iterated.next_method.clone())
    };

    let outcome = (|| -> Result<NativeResult, InterpError> {
        if !interp.is_callable_value(&next_method)? {
            return Err(InterpError::Throw(type_error_value(
                "iterator.next is not callable",
            )));
        }
        loop {
            let inner = {
                let data = object.borrow();
                match &data.iterator_helper.as_ref().unwrap().kind {
                    IteratorHelperKind::FlatMap { inner, .. } => inner.clone(),
                    _ => None,
                }
            };
            if let Some(mut inner) = inner {
                match iterator_record_step_value(interp, modules, &mut inner)? {
                    Some(value) => {
                        let mut data = object.borrow_mut();
                        let helper = data.iterator_helper.as_mut().unwrap();
                        if let IteratorHelperKind::FlatMap { inner: slot, .. } = &mut helper.kind {
                            *slot = Some(inner);
                        }
                        helper.state = IteratorHelperState::SuspendedYield;
                        return Ok(NativeResult::Value(crate::interp::iter_result(
                            value, false,
                        )));
                    }
                    None => {
                        let mut data = object.borrow_mut();
                        if let IteratorHelperKind::FlatMap { inner: slot, .. } =
                            &mut data.iterator_helper.as_mut().unwrap().kind
                        {
                            *slot = None;
                        }
                    }
                }
            }
            let should_close_take = {
                let data = object.borrow();
                matches!(
                    data.iterator_helper.as_ref().unwrap().kind,
                    IteratorHelperKind::Take { remaining } if remaining == 0.0
                )
            };
            if should_close_take {
                let method = interp.get_property_value(
                    modules,
                    &iterator,
                    &Value::string("return"),
                    &iterator,
                )?;
                if !matches!(method.data(), ValueData::Undefined | ValueData::Null) {
                    if !interp.is_callable_value(&method)? {
                        return Err(InterpError::Throw(type_error_value(
                            "iterator return method is not callable",
                        )));
                    }
                    let close = interp.call_value(modules, method, Vec::new(), iterator.clone())?;
                    if !close.is_object() {
                        return Err(InterpError::Throw(type_error_value(
                            "iterator return result is not an object",
                        )));
                    }
                }
                finish_iterator_helper(&object);
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }

            let result =
                interp.call_value(modules, next_method.clone(), Vec::new(), iterator.clone())?;
            if !result.is_object() {
                return Err(InterpError::Throw(type_error_value(
                    "iterator result is not an object",
                )));
            }
            let done =
                interp.get_property_value(modules, &result, &Value::string("done"), &result)?;
            if is_truthy(&done) {
                finish_iterator_helper(&object);
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }
            let value =
                interp.get_property_value(modules, &result, &Value::string("value"), &result)?;
            let action = {
                let data = object.borrow();
                data.iterator_helper.as_ref().unwrap().kind.clone()
            };
            match action {
                IteratorHelperKind::Map { mapper, counter } => {
                    let mapped = interp.call_value(
                        modules,
                        mapper,
                        vec![value, Value::number(counter as f64)],
                        Value::undefined(),
                    )?;
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Map { counter, .. } = &mut helper.kind {
                        *counter = counter.checked_add(1).ok_or_else(|| {
                            InterpError::Throw(range_error_value(
                                "Iterator helper counter overflowed",
                            ))
                        })?;
                    }
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        mapped, false,
                    )));
                }
                IteratorHelperKind::Filter { predicate, counter } => {
                    let selected = interp.call_value(
                        modules,
                        predicate,
                        vec![value.clone(), Value::number(counter as f64)],
                        Value::undefined(),
                    )?;
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Filter { counter, .. } = &mut helper.kind {
                        *counter = counter.checked_add(1).ok_or_else(|| {
                            InterpError::Throw(range_error_value(
                                "Iterator helper counter overflowed",
                            ))
                        })?;
                    }
                    if is_truthy(&selected) {
                        helper.state = IteratorHelperState::SuspendedYield;
                        return Ok(NativeResult::Value(crate::interp::iter_result(
                            value, false,
                        )));
                    }
                }
                IteratorHelperKind::Take { remaining } => {
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Take { remaining } = &mut helper.kind {
                        if remaining.is_finite() {
                            *remaining -= 1.0;
                        }
                    }
                    debug_assert!(remaining > 0.0);
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        value, false,
                    )));
                }
                IteratorHelperKind::Drop { remaining } => {
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Drop { remaining } = &mut helper.kind {
                        if *remaining > 0.0 {
                            if remaining.is_finite() {
                                *remaining -= 1.0;
                            }
                            continue;
                        }
                    }
                    debug_assert!(remaining == 0.0);
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        value, false,
                    )));
                }
                IteratorHelperKind::FlatMap {
                    mapper,
                    counter,
                    inner: _,
                } => {
                    let mapped = interp.call_value(
                        modules,
                        mapper,
                        vec![value, Value::number(counter as f64)],
                        Value::undefined(),
                    )?;
                    let inner = flat_map_inner_record(interp, modules, mapped)?;
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::FlatMap {
                        counter,
                        inner: slot,
                        ..
                    } = &mut helper.kind
                    {
                        *counter = counter.checked_add(1).ok_or_else(|| {
                            InterpError::Throw(range_error_value(
                                "Iterator helper counter overflowed",
                            ))
                        })?;
                        *slot = Some(inner);
                    }
                }
                IteratorHelperKind::Concat { .. } => {
                    unreachable!("concat helpers use the multi-source driver")
                }
                IteratorHelperKind::Zip { .. } => {
                    unreachable!("zip helpers use the multi-source driver")
                }
            }
        }
    })();

    if outcome.is_err() {
        finish_iterator_helper(&object);
        close_iterator_preserving_throw(interp, modules, iterator);
    }
    outcome
}

fn iterator_helper_return(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let object = iterator_helper_handle(this)?;
    let zip_records = {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        match helper.state {
            IteratorHelperState::Executing => {
                return Err(InterpError::Throw(type_error_value(
                    "Iterator Helper is already executing",
                )))
            }
            IteratorHelperState::Completed => {
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )))
            }
            IteratorHelperState::SuspendedStart | IteratorHelperState::SuspendedYield => {}
        }
        let was_start = helper.state == IteratorHelperState::SuspendedStart;
        if let IteratorHelperKind::Zip { records, .. } = &mut helper.kind {
            let records = std::mem::take(records);
            helper.state = if was_start {
                IteratorHelperState::Completed
            } else {
                IteratorHelperState::Executing
            };
            Some(records)
        } else {
            None
        }
    };
    if let Some(mut records) = zip_records {
        let close = close_iterator_records_normal(interp, modules, &mut records);
        finish_iterator_helper(&object);
        close?;
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    let (iterator, inner) = {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        match helper.state {
            IteratorHelperState::Executing => {
                return Err(InterpError::Throw(type_error_value(
                    "Iterator Helper is already executing",
                )))
            }
            IteratorHelperState::Completed => {
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )))
            }
            IteratorHelperState::SuspendedStart | IteratorHelperState::SuspendedYield => {}
        }
        helper.state = IteratorHelperState::Executing;
        if let Some(iterated) = helper.iterated.as_mut() {
            iterated.done = true;
        }
        let inner = helper_inner_record(helper);
        let iterator = helper
            .iterated
            .as_ref()
            .map(|iterated| iterated.iterator.clone())
            .unwrap_or_else(Value::undefined);
        (iterator, inner)
    };
    if let Some(inner) = inner.filter(|inner| !inner.done) {
        let mut direct = DirectIterator {
            iterator: inner.iterator,
            next_method: inner.next_method,
            done: false,
        };
        if let Err(error) = close_direct_iterator_normal(interp, modules, &mut direct) {
            close_iterator_preserving_throw(interp, modules, iterator);
            finish_iterator_helper(&object);
            return Err(error);
        }
    }
    if iterator.is_undefined() {
        finish_iterator_helper(&object);
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    let method =
        match interp.get_property_value(modules, &iterator, &Value::string("return"), &iterator) {
            Ok(method) => method,
            Err(error) => {
                finish_iterator_helper(&object);
                return Err(error);
            }
        };
    if !matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        if !interp.is_callable_value(&method)? {
            return Err(InterpError::Throw(type_error_value(
                "iterator return method is not callable",
            )));
        }
        let result = match interp.call_value(modules, method, Vec::new(), iterator) {
            Ok(result) => result,
            Err(error) => {
                finish_iterator_helper(&object);
                return Err(error);
            }
        };
        if !result.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "iterator return result is not an object",
            )));
        }
    }
    finish_iterator_helper(&object);
    Ok(NativeResult::Value(crate::interp::iter_result(
        Value::undefined(),
        true,
    )))
}

/// Install iterator and collection intrinsics on the real per-realm
/// prototypes: `%ArrayPrototype%` gets the array-dispatch iterator and
/// `%StringPrototype%` gets the string-dispatch iterator. They must NOT live
/// on `%ObjectPrototype%` — otherwise every ordinary object inherits them and
/// a non-iterable receiver's TypeError is raised *inside* the dispatch native,
/// from where it escapes an enclosing `try/catch`. With them on their own
/// prototypes, `GetMethod(Symbol.iterator)` returns `undefined` for ordinary
/// objects, so `get_iterator_record` raises the "not iterable" TypeError in VM
/// code, which correctly enters the current frame's handler.
/// Install a real non-enumerable `%ArrayPrototype%.toString` (join ",") on the
/// realm's array prototype so it shadows the generic `%ObjectPrototype%.toString`
/// during ToPrimitive. Called once from the realm bootstrap.
pub fn install_array_prototype_methods(array_proto: &JsObject) {
    let mut prototype = array_proto.borrow_mut();
    prototype.insert_string_property(
        "toString".to_string(),
        PropertyDescriptor::Data {
            value: native_fn("toString", id::ARRAY_PROTO_TO_STRING),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    prototype.insert_string_property(
        "splice".to_string(),
        PropertyDescriptor::Data {
            value: native_fn_with_length("splice", id::ARRAY_PROTO_SPLICE, 2),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    prototype.insert_string_property(
        "slice".to_string(),
        PropertyDescriptor::Data {
            value: native_fn_with_length("slice", id::ARR_SLICE, 2),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    for (name, native, length) in [
        ("push", id::ARR_PUSH, 1),
        ("pop", id::ARR_POP, 0),
        ("shift", id::ARR_SHIFT, 0),
        ("unshift", id::ARR_UNSHIFT, 1),
        ("join", id::ARR_JOIN, 1),
        ("reverse", id::ARR_REVERSE, 0),
        ("sort", id::ARR_SORT, 1),
        ("toLocaleString", id::ARR_TO_LOCALE_STRING, 0),
        ("concat", id::ARR_CONCAT, 1),
        ("indexOf", id::ARR_INDEX_OF, 1),
        ("lastIndexOf", id::ARR_LAST_INDEX_OF, 1),
        ("map", id::ARR_MAP, 1),
        ("filter", id::ARR_FILTER, 1),
        ("forEach", id::ARR_FOR_EACH, 1),
        ("reduce", id::ARR_REDUCE, 1),
        ("reduceRight", id::ARR_REDUCE_RIGHT, 1),
        ("some", id::ARR_SOME, 1),
        ("every", id::ARR_EVERY, 1),
    ] {
        prototype.insert_string_property(
            name.into(),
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

pub fn install_iterator_builtins(
    realm: &mut js_runtime::Realm,
    array_proto: &JsObject,
    string_proto: &JsObject,
) -> Value {
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    let make_method = |name: &str, native: u16, length: u16| {
        let method = native_fn_with_length(name, native, length);
        if let Some(function) = method.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        method
    };
    let install_method = |prototype: &JsObject, name: &str, value: Value| {
        prototype.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Data {
                value,
                attr: method_attr,
            },
        );
    };
    let install_tag = |prototype: &JsObject, tag: &str| {
        prototype.borrow_mut().insert_symbol_property(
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
    };

    let iterator_proto = js_runtime::object::ObjectData::new_handle();
    iterator_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    if let Some(generator_proto) = &realm.generator_proto {
        generator_proto.borrow_mut().proto = Some(Value::object(iterator_proto.clone()));
    }

    // `%Iterator%` is subclassable but rejects both an ordinary call and a
    // direct `new Iterator()`. `Interpreter::construct_value` handles the one
    // permitted case (a distinct derived newTarget) before native dispatch.
    let iterator_constructor = native_fn_with_length("Iterator", id::ITERATOR_CTOR, 0);
    if let Some(function) = iterator_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = realm.function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(iterator_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    realm
        .globals
        .insert("Iterator".into(), iterator_constructor.clone());
    if let Some(function) = iterator_constructor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: make_method("from", id::ITERATOR_FROM, 1),
                attr: method_attr,
            },
        );
        function.object.borrow_mut().insert_string_property(
            "concat".into(),
            PropertyDescriptor::Data {
                value: make_method("concat", id::ITERATOR_CONCAT, 0),
                attr: method_attr,
            },
        );
        function.object.borrow_mut().insert_string_property(
            "zip".into(),
            PropertyDescriptor::Data {
                value: make_method("zip", id::ITERATOR_ZIP, 1),
                attr: method_attr,
            },
        );
        function.object.borrow_mut().insert_string_property(
            "zipKeyed".into(),
            PropertyDescriptor::Data {
                value: make_method("zipKeyed", id::ITERATOR_ZIP_KEYED, 1),
                attr: method_attr,
            },
        );
    }

    let constructor_get = make_method("get constructor", id::ITERATOR_PROTO_CONSTRUCTOR_GET, 0);
    let constructor_set = make_method("set constructor", id::ITERATOR_PROTO_CONSTRUCTOR_SET, 1);
    iterator_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Accessor {
            get: Some(constructor_get),
            set: Some(constructor_set),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    let tag_get = make_method("get [Symbol.toStringTag]", id::ITERATOR_PROTO_TAG_GET, 0);
    let tag_set = make_method("set [Symbol.toStringTag]", id::ITERATOR_PROTO_TAG_SET, 1);
    iterator_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Accessor {
            get: Some(tag_get),
            set: Some(tag_set),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    install_method(
        &iterator_proto,
        "map",
        make_method("map", id::ITERATOR_PROTO_MAP, 1),
    );
    install_method(
        &iterator_proto,
        "filter",
        make_method("filter", id::ITERATOR_PROTO_FILTER, 1),
    );
    install_method(
        &iterator_proto,
        "take",
        make_method("take", id::ITERATOR_PROTO_TAKE, 1),
    );
    install_method(
        &iterator_proto,
        "drop",
        make_method("drop", id::ITERATOR_PROTO_DROP, 1),
    );
    for (name, native, length) in [
        ("every", id::ITERATOR_PROTO_EVERY, 1),
        ("some", id::ITERATOR_PROTO_SOME, 1),
        ("find", id::ITERATOR_PROTO_FIND, 1),
        ("forEach", id::ITERATOR_PROTO_FOR_EACH, 1),
        ("toArray", id::ITERATOR_PROTO_TO_ARRAY, 0),
        ("reduce", id::ITERATOR_PROTO_REDUCE, 1),
        ("flatMap", id::ITERATOR_PROTO_FLAT_MAP, 1),
    ] {
        install_method(&iterator_proto, name, make_method(name, native, length));
    }

    let iterator_helper_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut helper = iterator_helper_proto.borrow_mut();
        helper.proto = Some(Value::object(iterator_proto.clone()));
        helper.insert_string_property(
            "next".into(),
            PropertyDescriptor::Data {
                value: make_method("next", id::ITERATOR_HELPER_NEXT, 0),
                attr: method_attr,
            },
        );
        helper.insert_string_property(
            "return".into(),
            PropertyDescriptor::Data {
                value: make_method("return", id::ITERATOR_HELPER_RETURN, 0),
                attr: method_attr,
            },
        );
        helper.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Iterator Helper"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let iterator_wrapper_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut wrapper = iterator_wrapper_proto.borrow_mut();
        wrapper.proto = Some(Value::object(iterator_proto.clone()));
        wrapper.insert_string_property(
            "next".into(),
            PropertyDescriptor::Data {
                value: make_method("next", id::ITERATOR_WRAPPER_NEXT, 0),
                attr: method_attr,
            },
        );
        wrapper.insert_string_property(
            "return".into(),
            PropertyDescriptor::Data {
                value: make_method("return", id::ITERATOR_WRAPPER_RETURN, 0),
                attr: method_attr,
            },
        );
    }
    let iterator_identity = make_method("[Symbol.iterator]", id::ITERATOR_IDENTITY, 0);
    iterator_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: iterator_identity,
            attr: method_attr,
        },
    );
    iterator_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::dispose().id,
        PropertyDescriptor::Data {
            value: make_method("[Symbol.dispose]", id::ITERATOR_PROTO_DISPOSE, 0),
            attr: method_attr,
        },
    );

    let make_iterator_proto = |tag: &str| {
        let prototype = js_runtime::object::ObjectData::new_handle();
        prototype.borrow_mut().proto = Some(Value::object(iterator_proto.clone()));
        install_method(
            &prototype,
            "next",
            make_method("next", id::INDEX_ITERATOR_NEXT, 0),
        );
        install_tag(&prototype, tag);
        prototype
    };
    let array_iterator_proto = make_iterator_proto("Array Iterator");
    let string_iterator_proto = make_iterator_proto("String Iterator");
    let regexp_string_iterator_proto = {
        let prototype = js_runtime::object::ObjectData::new_handle();
        prototype.borrow_mut().proto = Some(Value::object(iterator_proto.clone()));
        install_method(
            &prototype,
            "next",
            make_method("next", id::REGEXP_STRING_ITERATOR_NEXT, 0),
        );
        install_tag(&prototype, "RegExp String Iterator");
        prototype
    };
    let map_iterator_proto = make_iterator_proto("Map Iterator");
    let set_iterator_proto = make_iterator_proto("Set Iterator");

    let array_values = make_method("values", id::ARRAY_PROTO_ITERATOR, 0);
    install_method(array_proto, "values", array_values.clone());
    install_method(
        array_proto,
        "keys",
        make_method("keys", id::ARRAY_PROTO_KEYS, 0),
    );
    install_method(
        array_proto,
        "entries",
        make_method("entries", id::ARRAY_PROTO_ENTRIES, 0),
    );
    array_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: array_values.clone(),
            attr: method_attr,
        },
    );
    string_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: make_method("[Symbol.iterator]", id::STRING_PROTO_ITERATOR, 0),
            attr: method_attr,
        },
    );

    let map_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = map_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        data.class = "Map";
        data.collection = Some(CollectionData::Map(Vec::new()));
    }
    let set_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = set_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        data.class = "Set";
        data.collection = Some(CollectionData::Set(Vec::new()));
    }
    let weak_map_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = weak_map_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        data.class = "WeakMap";
    }
    let weak_set_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = weak_set_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        data.class = "WeakSet";
    }
    install_tag(&map_proto, "Map");
    install_tag(&set_proto, "Set");
    install_tag(&weak_map_proto, "WeakMap");
    install_tag(&weak_set_proto, "WeakSet");

    for (name, native, length) in [
        ("clear", id::MAP_PROTO_CLEAR, 0),
        ("delete", id::MAP_PROTO_DELETE, 1),
        ("entries", id::MAP_PROTO_ENTRIES, 0),
        ("forEach", id::MAP_PROTO_FOR_EACH, 1),
        ("get", id::MAP_PROTO_GET, 1),
        ("has", id::MAP_PROTO_HAS, 1),
        ("keys", id::MAP_PROTO_KEYS, 0),
        ("set", id::MAP_PROTO_SET, 2),
        ("values", id::MAP_PROTO_VALUES, 0),
    ] {
        install_method(&map_proto, name, make_method(name, native, length));
    }
    let map_entries =
        crate::interp::get_property(&Value::object(map_proto.clone()), &Value::string("entries"));
    map_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: map_entries,
            attr: method_attr,
        },
    );
    map_proto.borrow_mut().insert_string_property(
        "size".into(),
        PropertyDescriptor::Accessor {
            get: Some(make_method("get size", id::MAP_PROTO_SIZE, 0)),
            set: None,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );

    for (name, native, length) in [
        ("add", id::SET_PROTO_ADD, 1),
        ("clear", id::SET_PROTO_CLEAR, 0),
        ("delete", id::SET_PROTO_DELETE, 1),
        ("entries", id::SET_PROTO_ENTRIES, 0),
        ("forEach", id::SET_PROTO_FOR_EACH, 1),
        ("has", id::SET_PROTO_HAS, 1),
    ] {
        install_method(&set_proto, name, make_method(name, native, length));
    }
    let set_values = make_method("values", id::SET_PROTO_VALUES, 0);
    install_method(&set_proto, "values", set_values.clone());
    // Set.prototype.keys and @@iterator are the exact same function object as
    // Set.prototype.values.
    install_method(&set_proto, "keys", set_values.clone());
    set_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: set_values,
            attr: method_attr,
        },
    );
    set_proto.borrow_mut().insert_string_property(
        "size".into(),
        PropertyDescriptor::Accessor {
            get: Some(make_method("get size", id::SET_PROTO_SIZE, 0)),
            set: None,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );

    for (name, native, length) in [
        ("delete", id::WEAK_MAP_PROTO_DELETE, 1),
        ("get", id::WEAK_MAP_PROTO_GET, 1),
        ("getOrInsert", id::WEAK_MAP_PROTO_GET_OR_INSERT, 2),
        (
            "getOrInsertComputed",
            id::WEAK_MAP_PROTO_GET_OR_INSERT_COMPUTED,
            2,
        ),
        ("has", id::WEAK_MAP_PROTO_HAS, 1),
        ("set", id::WEAK_MAP_PROTO_SET, 2),
    ] {
        install_method(&weak_map_proto, name, make_method(name, native, length));
    }
    for (name, native, length) in [
        ("add", id::WEAK_SET_PROTO_ADD, 1),
        ("delete", id::WEAK_SET_PROTO_DELETE, 1),
        ("has", id::WEAK_SET_PROTO_HAS, 1),
    ] {
        install_method(&weak_set_proto, name, make_method(name, native, length));
    }

    for (name, prototype) in [
        ("Map", &map_proto),
        ("Set", &set_proto),
        ("WeakMap", &weak_map_proto),
        ("WeakSet", &weak_set_proto),
    ] {
        if let Some(constructor) = realm.globals.get(name).cloned() {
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
            prototype.borrow_mut().insert_string_property(
                "constructor".into(),
                PropertyDescriptor::Data {
                    value: constructor,
                    attr: method_attr,
                },
            );
        }
    }

    let typed_array_proto = js_runtime::object::ObjectData::new_handle();
    typed_array_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    let typed_values = make_method("values", id::TYPED_ARRAY_PROTO_VALUES, 0);
    install_method(&typed_array_proto, "values", typed_values.clone());
    install_method(
        &typed_array_proto,
        "keys",
        make_method("keys", id::TYPED_ARRAY_PROTO_KEYS, 0),
    );
    install_method(
        &typed_array_proto,
        "entries",
        make_method("entries", id::TYPED_ARRAY_PROTO_ENTRIES, 0),
    );
    install_method(
        &typed_array_proto,
        "subarray",
        make_method("subarray", id::TYPED_ARRAY_PROTO_SUBARRAY, 2),
    );
    install_method(
        &typed_array_proto,
        "slice",
        make_method("slice", id::TYPED_ARRAY_PROTO_SLICE, 2),
    );
    install_method(
        &typed_array_proto,
        "set",
        make_method("set", id::TYPED_ARRAY_PROTO_SET, 1),
    );
    install_method(
        &typed_array_proto,
        "join",
        make_method("join", id::TYPED_ARRAY_PROTO_JOIN, 1),
    );
    for (name, native, length) in [
        ("at", id::TYPED_ARRAY_PROTO_AT, 1),
        ("includes", id::TYPED_ARRAY_PROTO_INCLUDES, 1),
        ("indexOf", id::TYPED_ARRAY_PROTO_INDEX_OF, 1),
        ("lastIndexOf", id::TYPED_ARRAY_PROTO_LAST_INDEX_OF, 1),
        ("every", id::TYPED_ARRAY_PROTO_EVERY, 1),
        ("some", id::TYPED_ARRAY_PROTO_SOME, 1),
        ("find", id::TYPED_ARRAY_PROTO_FIND, 1),
        ("findIndex", id::TYPED_ARRAY_PROTO_FIND_INDEX, 1),
        ("findLast", id::TYPED_ARRAY_PROTO_FIND_LAST, 1),
        ("findLastIndex", id::TYPED_ARRAY_PROTO_FIND_LAST_INDEX, 1),
        ("forEach", id::TYPED_ARRAY_PROTO_FOR_EACH, 1),
        ("reduce", id::TYPED_ARRAY_PROTO_REDUCE, 1),
        ("reduceRight", id::TYPED_ARRAY_PROTO_REDUCE_RIGHT, 1),
        ("fill", id::TYPED_ARRAY_PROTO_FILL, 1),
        ("map", id::TYPED_ARRAY_PROTO_MAP, 1),
        ("filter", id::TYPED_ARRAY_PROTO_FILTER, 1),
        ("copyWithin", id::TYPED_ARRAY_PROTO_COPY_WITHIN, 2),
        ("reverse", id::TYPED_ARRAY_PROTO_REVERSE, 0),
        ("toReversed", id::TYPED_ARRAY_PROTO_TO_REVERSED, 0),
        ("sort", id::TYPED_ARRAY_PROTO_SORT, 1),
        ("toSorted", id::TYPED_ARRAY_PROTO_TO_SORTED, 1),
        ("with", id::TYPED_ARRAY_PROTO_WITH, 2),
        ("toLocaleString", id::TYPED_ARRAY_PROTO_TO_LOCALE_STRING, 0),
    ] {
        install_method(&typed_array_proto, name, make_method(name, native, length));
    }
    typed_array_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: typed_values,
            attr: method_attr,
        },
    );
    typed_array_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Accessor {
            get: Some(make_method(
                "get [Symbol.toStringTag]",
                id::TYPED_ARRAY_PROTO_TO_STRING_TAG,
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
    for (name, native) in [
        ("buffer", id::TYPED_ARRAY_PROTO_BUFFER),
        ("length", id::TYPED_ARRAY_PROTO_LENGTH),
        ("byteLength", id::TYPED_ARRAY_PROTO_BYTE_LENGTH),
        ("byteOffset", id::TYPED_ARRAY_PROTO_BYTE_OFFSET),
    ] {
        typed_array_proto.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Accessor {
                get: Some(make_method(&format!("get {name}"), native, 0)),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    // `%TypedArray%` is an intrinsic constructor (not a global binding). Every
    // concrete typed-array constructor inherits from it, and its `prototype`
    // is the shared object above. Direct call/construct always throws.
    let typed_array_constructor = native_fn_with_length("TypedArray", id::TYPED_ARRAY_CTOR, 0);
    if let Some(function) = typed_array_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = realm.function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(typed_array_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        object.insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: make_method("from", id::TYPED_ARRAY_FROM, 1),
                attr: method_attr,
            },
        );
        object.insert_string_property(
            "of".into(),
            PropertyDescriptor::Data {
                value: make_method("of", id::TYPED_ARRAY_OF, 0),
                attr: method_attr,
            },
        );
        object.insert_symbol_property(
            js_runtime::value::JsSymbol::species().id,
            PropertyDescriptor::Accessor {
                get: Some(make_method(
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
    typed_array_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: typed_array_constructor.clone(),
            attr: method_attr,
        },
    );

    let mut typed_array_protos = std::collections::HashMap::new();
    for (name, native) in [
        ("Int8Array", id::INT8_ARRAY_CTOR),
        ("Uint8Array", id::UINT8_ARRAY_CTOR),
        ("Uint8ClampedArray", id::UINT8_CLAMPED_ARRAY_CTOR),
        ("Int16Array", id::INT16_ARRAY_CTOR),
        ("Uint16Array", id::UINT16_ARRAY_CTOR),
        ("Int32Array", id::INT32_ARRAY_CTOR),
        ("Uint32Array", id::UINT32_ARRAY_CTOR),
        ("Float32Array", id::FLOAT32_ARRAY_CTOR),
        ("Float64Array", id::FLOAT64_ARRAY_CTOR),
        ("BigInt64Array", id::BIGINT64_ARRAY_CTOR),
        ("BigUint64Array", id::BIGUINT64_ARRAY_CTOR),
    ] {
        let prototype = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = prototype.borrow_mut();
            data.proto = Some(Value::object(typed_array_proto.clone()));
            data.insert_string_property(
                "BYTES_PER_ELEMENT".into(),
                PropertyDescriptor::Data {
                    value: Value::integer(
                        typed_array_kind_from_native(native)
                            .unwrap()
                            .bytes_per_element() as i32,
                    ),
                    attr: Attribute::read_only(),
                },
            );
        }
        if let Some(constructor) = realm.globals.get(name).cloned() {
            if let Some(function) = constructor.as_function() {
                let mut object = function.object.borrow_mut();
                object.proto = Some(typed_array_constructor.clone());
                object.insert_string_property(
                    "BYTES_PER_ELEMENT".into(),
                    PropertyDescriptor::Data {
                        value: Value::integer(
                            typed_array_kind_from_native(native)
                                .unwrap()
                                .bytes_per_element() as i32,
                        ),
                        attr: Attribute::read_only(),
                    },
                );
                object.insert_string_property(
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
            prototype.borrow_mut().insert_string_property(
                "constructor".into(),
                PropertyDescriptor::Data {
                    value: constructor,
                    attr: method_attr,
                },
            );
        }
        typed_array_protos.insert(name, prototype);
    }

    let array_buffer_proto = js_runtime::object::ObjectData::new_handle();
    array_buffer_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    for (name, native) in [
        ("byteLength", id::ARRAY_BUFFER_PROTO_BYTE_LENGTH),
        ("maxByteLength", id::ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH),
        ("resizable", id::ARRAY_BUFFER_PROTO_RESIZABLE),
        ("immutable", id::ARRAY_BUFFER_PROTO_IMMUTABLE),
        ("detached", id::ARRAY_BUFFER_PROTO_DETACHED),
    ] {
        array_buffer_proto.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Accessor {
                get: Some(make_method(&format!("get {name}"), native, 0)),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    install_method(
        &array_buffer_proto,
        "resize",
        make_method("resize", id::ARRAY_BUFFER_PROTO_RESIZE, 1),
    );
    install_method(
        &array_buffer_proto,
        "slice",
        make_method("slice", id::ARRAY_BUFFER_PROTO_SLICE, 2),
    );
    install_method(
        &array_buffer_proto,
        "transfer",
        make_method("transfer", id::ARRAY_BUFFER_PROTO_TRANSFER, 0),
    );
    install_method(
        &array_buffer_proto,
        "transferToFixedLength",
        make_method(
            "transferToFixedLength",
            id::ARRAY_BUFFER_PROTO_TRANSFER_TO_FIXED_LENGTH,
            0,
        ),
    );
    install_method(
        &array_buffer_proto,
        "transferToImmutable",
        make_method(
            "transferToImmutable",
            id::ARRAY_BUFFER_PROTO_TRANSFER_TO_IMMUTABLE,
            0,
        ),
    );
    install_method(
        &array_buffer_proto,
        "sliceToImmutable",
        make_method(
            "sliceToImmutable",
            id::ARRAY_BUFFER_PROTO_SLICE_TO_IMMUTABLE,
            2,
        ),
    );
    if let Some(constructor) = realm.globals.get("ArrayBuffer").cloned() {
        if let Some(function) = constructor.as_function() {
            let mut object = function.object.borrow_mut();
            object.insert_string_property(
                "prototype".into(),
                PropertyDescriptor::Data {
                    value: Value::object(array_buffer_proto.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                    },
                },
            );
            object.insert_string_property(
                "isView".into(),
                PropertyDescriptor::Data {
                    value: make_method("isView", id::ARRAY_BUFFER_IS_VIEW, 1),
                    attr: method_attr,
                },
            );
            object.insert_symbol_property(
                js_runtime::value::JsSymbol::species().id,
                PropertyDescriptor::Accessor {
                    get: Some(make_method(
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
        array_buffer_proto.borrow_mut().insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor,
                attr: method_attr,
            },
        );
    }

    let shared_array_buffer_proto = js_runtime::object::ObjectData::new_handle();
    shared_array_buffer_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    for (name, native) in [
        ("byteLength", id::SHARED_ARRAY_BUFFER_PROTO_BYTE_LENGTH),
        (
            "maxByteLength",
            id::SHARED_ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH,
        ),
        ("growable", id::SHARED_ARRAY_BUFFER_PROTO_GROWABLE),
    ] {
        shared_array_buffer_proto
            .borrow_mut()
            .insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(make_method(&format!("get {name}"), native, 0)),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
    }
    install_method(
        &shared_array_buffer_proto,
        "grow",
        make_method("grow", id::SHARED_ARRAY_BUFFER_PROTO_GROW, 1),
    );
    install_method(
        &shared_array_buffer_proto,
        "slice",
        make_method("slice", id::SHARED_ARRAY_BUFFER_PROTO_SLICE, 2),
    );
    shared_array_buffer_proto
        .borrow_mut()
        .insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("SharedArrayBuffer"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    if let Some(constructor) = realm.globals.get("SharedArrayBuffer").cloned() {
        if let Some(function) = constructor.as_function() {
            function.object.borrow_mut().insert_string_property(
                "prototype".into(),
                PropertyDescriptor::Data {
                    value: Value::object(shared_array_buffer_proto.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                    },
                },
            );
        }
        shared_array_buffer_proto
            .borrow_mut()
            .insert_string_property(
                "constructor".into(),
                PropertyDescriptor::Data {
                    value: constructor,
                    attr: method_attr,
                },
            );
    }

    let data_view_proto = js_runtime::object::ObjectData::new_handle();
    data_view_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    for (name, native) in [
        ("buffer", id::DATA_VIEW_PROTO_BUFFER),
        ("byteLength", id::DATA_VIEW_PROTO_BYTE_LENGTH),
        ("byteOffset", id::DATA_VIEW_PROTO_BYTE_OFFSET),
    ] {
        data_view_proto.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Accessor {
                get: Some(make_method(&format!("get {name}"), native, 0)),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    for (name, native) in [
        ("getInt8", id::DATA_VIEW_PROTO_GET_INT8),
        ("getUint8", id::DATA_VIEW_PROTO_GET_UINT8),
        ("getInt16", id::DATA_VIEW_PROTO_GET_INT16),
        ("getUint16", id::DATA_VIEW_PROTO_GET_UINT16),
        ("getInt32", id::DATA_VIEW_PROTO_GET_INT32),
        ("getUint32", id::DATA_VIEW_PROTO_GET_UINT32),
        ("getFloat16", id::DATA_VIEW_PROTO_GET_FLOAT16),
        ("getFloat32", id::DATA_VIEW_PROTO_GET_FLOAT32),
        ("getFloat64", id::DATA_VIEW_PROTO_GET_FLOAT64),
        ("getBigInt64", id::DATA_VIEW_PROTO_GET_BIGINT64),
        ("getBigUint64", id::DATA_VIEW_PROTO_GET_BIGUINT64),
    ] {
        install_method(&data_view_proto, name, make_method(name, native, 1));
    }
    for (name, native) in [
        ("setInt8", id::DATA_VIEW_PROTO_SET_INT8),
        ("setUint8", id::DATA_VIEW_PROTO_SET_UINT8),
        ("setInt16", id::DATA_VIEW_PROTO_SET_INT16),
        ("setUint16", id::DATA_VIEW_PROTO_SET_UINT16),
        ("setInt32", id::DATA_VIEW_PROTO_SET_INT32),
        ("setUint32", id::DATA_VIEW_PROTO_SET_UINT32),
        ("setFloat16", id::DATA_VIEW_PROTO_SET_FLOAT16),
        ("setFloat32", id::DATA_VIEW_PROTO_SET_FLOAT32),
        ("setFloat64", id::DATA_VIEW_PROTO_SET_FLOAT64),
        ("setBigInt64", id::DATA_VIEW_PROTO_SET_BIGINT64),
        ("setBigUint64", id::DATA_VIEW_PROTO_SET_BIGUINT64),
    ] {
        install_method(&data_view_proto, name, make_method(name, native, 2));
    }
    if let Some(constructor) = realm.globals.get("DataView").cloned() {
        if let Some(function) = constructor.as_function() {
            function.object.borrow_mut().insert_string_property(
                "prototype".into(),
                PropertyDescriptor::Data {
                    value: Value::object(data_view_proto.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                    },
                },
            );
        }
        data_view_proto.borrow_mut().insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor,
                attr: method_attr,
            },
        );
    }

    realm.iterator_proto = Some(iterator_proto);
    realm.iterator_helper_proto = Some(iterator_helper_proto);
    realm.iterator_wrapper_proto = Some(iterator_wrapper_proto);
    realm.array_iterator_proto = Some(array_iterator_proto);
    realm.string_iterator_proto = Some(string_iterator_proto);
    realm.regexp_string_iterator_proto = Some(regexp_string_iterator_proto);
    realm.map_iterator_proto = Some(map_iterator_proto);
    realm.set_iterator_proto = Some(set_iterator_proto);
    realm.map_proto = Some(map_proto);
    realm.set_proto = Some(set_proto);
    realm.weak_map_proto = Some(weak_map_proto);
    realm.weak_set_proto = Some(weak_set_proto);
    realm.typed_array_proto = Some(typed_array_proto);
    realm.typed_array_protos = typed_array_protos;
    realm.array_buffer_proto = Some(array_buffer_proto);
    realm.shared_array_buffer_proto = Some(shared_array_buffer_proto);
    realm.data_view_proto = Some(data_view_proto);
    array_values
}

/// Install the prototype methods on `%NumberPrototype%` / `%BooleanPrototype%`
/// / `%SymbolPrototype%` / `%BigIntPrototype%` and wire each constructor's
/// `prototype` property to the matching proto.
///
/// The four primitive prototypes are created (as bare objects inheriting from
/// `%ObjectPrototype%`) in `Interpreter::new`; this function fills in the
/// per-family surface so wrappers resolve `valueOf` / `toString` /
/// `constructor` through the real prototype chain. It must run after the
/// interpreter bootstrap (which creates the proto handles and installs the
/// Number/Boolean/Symbol globals).
///
/// `valueOf` and `toString` resolve to the per-family `*_PROTO_VALUE_OF` /
/// `*_PROTO_TO_STRING` natives — each performs the brand-checked
/// `ThisXxxValue` against the receiver's non-reflectable `primitive_slot` (the
/// slot `box_primitive` writes on every wrapper). They are installed as
/// `{writable:true, enumerable:false, configurable:true}` data properties,
/// mirroring `%ObjectPrototype%`'s own method posture.
///
/// The constructor `prototype` link reuses the property `JsFunction::new`
/// already installs on every callable (a fresh, non-configurable data
/// property); we overwrite its `value` with the realm's proto handle so
/// `Number.prototype === realm.number_proto` holds by identity. `%BigInt%` is
/// wired the same way even though it is callable-only (never constructible).
///
/// This function lives in js-vm (not js-runtime) because the method natives
/// are js-vm ids; js-runtime cannot depend on js-vm. It takes a `&mut Realm`
/// so the caller — the interpreter bootstrap in `interp.rs` — can invoke it
/// directly after creating the proto handles.
pub fn install_wrapper_prototype_methods(realm: &mut js_runtime::realm::Realm) {
    use id::*;
    use js_runtime::object::PrimitiveBrand;
    // (proto handle, @@toStringTag, global ctor name to rewire, family brand,
    //  per-family valueOf/toString native ids, and the family's zero primitive
    //  installed as the proto's OWN `primitive_slot` so
    //  `Number.prototype.valueOf()` is `0`, not a throw). Per spec
    //  `%SymbolPrototype%` / `%BigIntPrototype%` are ORDINARY objects (no
    //  internal slot), so their `valueOf`/`toString` throw on the proto itself —
    //  they carry `None` for the zero.
    #[allow(clippy::type_complexity)]
    let entries: Vec<(
        Option<JsObject>,
        &'static str,
        Option<&'static str>,
        PrimitiveBrand,
        u16,
        u16,
        Option<Value>,
    )> = vec![
        (
            realm.number_proto.as_ref().cloned(),
            "Number",
            Some("Number"),
            PrimitiveBrand::Number,
            NUMBER_PROTO_VALUE_OF,
            NUMBER_PROTO_TO_STRING,
            Some(Value::integer(0)),
        ),
        (
            realm.boolean_proto.as_ref().cloned(),
            "Boolean",
            Some("Boolean"),
            PrimitiveBrand::Boolean,
            BOOLEAN_PROTO_VALUE_OF,
            BOOLEAN_PROTO_TO_STRING,
            Some(Value::boolean(false)),
        ),
        (
            realm.symbol_proto.as_ref().cloned(),
            "Symbol",
            Some("Symbol"),
            PrimitiveBrand::Symbol,
            SYMBOL_PROTO_VALUE_OF,
            SYMBOL_PROTO_TO_STRING,
            None,
        ),
        (
            realm.string_proto.as_ref().cloned(),
            "String",
            Some("String"),
            PrimitiveBrand::String,
            STRING_PROTO_VALUE_OF,
            STRING_PROTO_TO_STRING,
            Some(Value::string("")),
        ),
        (
            realm.bigint_proto.as_ref().cloned(),
            "BigInt",
            Some("BigInt"),
            PrimitiveBrand::BigInt,
            BIGINT_PROTO_VALUE_OF,
            BIGINT_PROTO_TO_STRING,
            None,
        ),
    ];

    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };

    for (proto, tag, ctor_global, brand, value_of_id, to_string_id, proto_zero) in entries {
        let Some(proto) = proto else {
            continue;
        };
        // Per-family `valueOf` / `toString`: brand-checked `ThisXxxValue`.
        // `Number.prototype.toString.length` is 1 (the `radix` argument); every
        // other family's toString/valueOf is length 0.
        let to_string_length: u16 = if brand == PrimitiveBrand::Number {
            1
        } else {
            0
        };
        let mut value_of = JsFunction::new("valueOf", 0, 0);
        value_of.native = Some(value_of_id);
        let mut to_string_fn = JsFunction::new("toString", 0, to_string_length);
        to_string_fn.native = Some(to_string_id);
        {
            let mut b = proto.borrow_mut();
            // The prototype's builtin `[[Class]]` name: `%ObjectPrototype%.toString`
            // derives "[object Number]" / "[object Boolean]" / ... from this (NOT
            // from an own @@toStringTag — only Symbol/BigInt carry one, below).
            b.class = tag;
            b.properties.insert(
                "valueOf".into(),
                PropertyDescriptor::Data {
                    value: Value::function(value_of),
                    attr: method_attr,
                },
            );
            b.properties.insert(
                "toString".into(),
                PropertyDescriptor::Data {
                    value: Value::function(to_string_fn),
                    attr: method_attr,
                },
            );
            if matches!(
                brand,
                PrimitiveBrand::Number | PrimitiveBrand::String | PrimitiveBrand::BigInt
            ) {
                let mut to_locale_string = JsFunction::new("toLocaleString", 0, 0);
                to_locale_string.native = Some(to_string_id);
                b.properties.insert(
                    "toLocaleString".into(),
                    PropertyDescriptor::Data {
                        value: Value::function(to_locale_string),
                        attr: method_attr,
                    },
                );
            }
            // `@@toStringTag` — ONLY `%SymbolPrototype%` / `%BigIntPrototype%`
            // own it (§19.4.3 / §21.x), as a NON-writable, non-enumerable,
            // CONFIGURABLE data property. Number/Boolean/String.prototype do
            // NOT carry one: their wrappers classify via the builtin brand
            // (`class` above), so a wrapper has no @@toStringTag property at
            // all — `(new Number(1))[Symbol.toStringTag] === undefined`.
            if matches!(brand, PrimitiveBrand::Symbol | PrimitiveBrand::BigInt) {
                let sym = js_runtime::value::JsSymbol::to_string_tag();
                b.insert_symbol_property(
                    sym.id,
                    PropertyDescriptor::Data {
                        value: Value::string(tag),
                        attr: Attribute {
                            writable: false,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
            }
            // `%NumberPrototype%` / `%StringPrototype%` / `%BooleanPrototype%`
            // ARE wrappers carrying the family's zero internal slot, so
            // `Number.prototype.valueOf()` is `0` (not a throw). The slot is
            // non-reflectable and brand-checked, so a plain `{}` receiver (no
            // slot) does NOT inherit a value — its `valueOf()` throws.
            if let Some(zero) = proto_zero {
                b.primitive_slot = Some(js_runtime::object::PrimitiveSlot { brand, value: zero });
            }
            match brand {
                PrimitiveBrand::Number => {
                    b.insert_string_property(
                        "toFixed".into(),
                        PropertyDescriptor::Data {
                            value: native_fn_with_length("toFixed", NUM_TO_FIXED, 1),
                            attr: method_attr,
                        },
                    );
                    b.insert_string_property(
                        "toExponential".into(),
                        PropertyDescriptor::Data {
                            value: native_fn_with_length(
                                "toExponential",
                                NUMBER_PROTO_TO_EXPONENTIAL,
                                1,
                            ),
                            attr: method_attr,
                        },
                    );
                    b.insert_string_property(
                        "toPrecision".into(),
                        PropertyDescriptor::Data {
                            value: native_fn_with_length(
                                "toPrecision",
                                NUMBER_PROTO_TO_PRECISION,
                                1,
                            ),
                            attr: method_attr,
                        },
                    );
                }
                PrimitiveBrand::String => {
                    for (name, native, length) in [
                        ("at", STR_AT, 1),
                        ("charAt", STR_CHAR_AT, 1),
                        ("charCodeAt", STR_CHAR_CODE_AT, 1),
                        ("codePointAt", STR_CODE_POINT_AT, 1),
                        ("concat", STR_CONCAT, 1),
                        ("endsWith", STR_ENDS_WITH, 1),
                        ("includes", STR_INCLUDES, 1),
                        ("indexOf", STR_INDEX_OF, 1),
                        ("isWellFormed", STR_IS_WELL_FORMED, 0),
                        ("lastIndexOf", STR_LAST_INDEX_OF, 1),
                        ("match", STR_MATCH, 1),
                        ("matchAll", STR_MATCH_ALL, 1),
                        ("normalize", STR_NORMALIZE, 0),
                        ("padEnd", STR_PAD_END, 1),
                        ("padStart", STR_PAD_START, 1),
                        ("replace", STR_REPLACE, 2),
                        ("replaceAll", STR_REPLACE_ALL, 2),
                        ("repeat", STR_REPEAT, 1),
                        ("search", STR_SEARCH, 1),
                        ("slice", STR_SLICE, 2),
                        ("split", STR_SPLIT, 2),
                        ("startsWith", STR_STARTS_WITH, 1),
                        ("substring", STR_SUBSTRING, 2),
                        ("toLowerCase", STR_LOWER, 0),
                        ("toLocaleLowerCase", STR_LOWER, 0),
                        ("toLocaleUpperCase", STR_UPPER, 0),
                        ("localeCompare", STR_LOCALE_COMPARE, 1),
                        ("toWellFormed", STR_TO_WELL_FORMED, 0),
                        ("toUpperCase", STR_UPPER, 0),
                        ("trim", STR_TRIM, 0),
                        ("trimEnd", STR_TRIM_END, 0),
                        ("trimStart", STR_TRIM_START, 0),
                    ] {
                        b.insert_string_property(
                            name.into(),
                            PropertyDescriptor::Data {
                                value: native_fn_with_length(name, native, length),
                                attr: method_attr,
                            },
                        );
                    }
                    b.insert_string_property(
                        "length".into(),
                        PropertyDescriptor::Data {
                            value: Value::integer(0),
                            attr: Attribute::read_only(),
                        },
                    );
                }
                _ => {}
            }
        }

        // Rewire the constructor's `prototype` property to this proto handle,
        // and install `constructor` on the proto pointing back at the ctor.
        // `JsFunction::new` already created the prototype slot as a writable,
        // non-configurable data property holding a fresh ordinary object; we
        // overwrite its `value` with the realm's proto handle (the spec allows
        // this because the slot stays writable), so
        // `Number.prototype === realm.number_proto` holds by identity.
        if let Some(global_name) = ctor_global {
            if let Some(ctor_value) = realm.globals.get(global_name).cloned() {
                if let Some(ctor_obj) = crate::interp::obj_as_object(&ctor_value).cloned() {
                    let already_wired = ctor_obj
                        .borrow()
                        .properties
                        .get("prototype")
                        .and_then(|d| match d {
                            PropertyDescriptor::Data { value, .. } => match value.data() {
                                ValueData::Object(o) => Some(o.clone()),
                                _ => None,
                            },
                            _ => None,
                        })
                        .map(|current| std::rc::Rc::ptr_eq(&current, &proto))
                        .unwrap_or(false);
                    if !already_wired {
                        ctor_obj.borrow_mut().properties.insert(
                            "prototype".into(),
                            PropertyDescriptor::Data {
                                value: Value::object(proto.clone()),
                                attr: Attribute::read_only(),
                            },
                        );
                    }
                    proto.borrow_mut().properties.insert(
                        "constructor".into(),
                        PropertyDescriptor::Data {
                            value: ctor_value,
                            attr: method_attr,
                        },
                    );
                    if global_name == "Number" {
                        let constant_attr = Attribute {
                            writable: false,
                            enumerable: false,
                            configurable: false,
                        };
                        let constants = [
                            ("EPSILON", f64::EPSILON),
                            ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
                            ("MAX_VALUE", f64::MAX),
                            ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
                            ("MIN_VALUE", f64::from_bits(1)),
                            ("NaN", f64::NAN),
                            ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
                            ("POSITIVE_INFINITY", f64::INFINITY),
                        ];
                        let mut constructor = ctor_obj.borrow_mut();
                        for (name, number) in constants {
                            constructor.properties.insert(
                                name.into(),
                                PropertyDescriptor::Data {
                                    value: Value::number(number),
                                    attr: constant_attr,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    // `%SymbolPrototype%[Symbol.toPrimitive]` — present ONLY on
    // Symbol.prototype (not the other wrapper protos). §19.4.3.4.1:
    // `ThisSymbolValue` returns the symbol for a Symbol primitive OR a Symbol
    // wrapper (it does NOT throw on a wrapper), so `Object(s)[@@toPrimitive]()`
    // === s; `String(Object(Symbol()))` still throws, but at the later
    // `ToString(symbol)` — not here. Installed length 1 (the `hint`),
    // non-writable, non-enumerable, CONFIGURABLE.
    if let Some(symbol_proto) = realm.symbol_proto.clone() {
        let mut to_prim = JsFunction::new("[Symbol.toPrimitive]", 0, 1);
        to_prim.native = Some(SYMBOL_TO_PRIMITIVE);
        symbol_proto.borrow_mut().insert_symbol_property(
            js_runtime::value::JsSymbol::to_primitive().id,
            PropertyDescriptor::Data {
                value: Value::function(to_prim),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
}

/// ValidateAndApplyPropertyDescriptor (ECMA-262 §7.3.3) — the core of
/// `[[DefineOwnProperty]]`.
///
/// `descriptor` is the already-`ToPropertyDescriptor`-converted record. `key`
/// is the property name. `extensible` is `O.[[Extensible]]`. The current own
/// property is read from `obj` via the ordinary `[[GetOwnProperty]]`.
///
/// Returns `Ok(())` when the descriptor is compatible (and has been applied),
/// or `Err(Throw(TypeError))` when it violates an invariant. The two notable
/// behaviours the legacy `object_define_property` got wrong, both fixed here:
///
/// - `current == None` and `extensible` → the property is created (the legacy
///   code returned `compatible = false` for every absent property, rejecting
///   `Object.defineProperty({}, 'x', {value:1})`).
/// - accessor ↔ data transitions and the non-configurable invariants are
///   honoured.
/// ECMA-262 7.3.4 ValidateAndApplyPropertyDescriptor, presence-aware: a
/// descriptor object's absent fields must inherit from the current property
/// (step 9-12). `presence` records which fields the caller's descriptor
/// actually specified. The descriptor-object entry (`..._requested`) computes
/// it from the raw object; CreateDataProperty (a fully-specified descriptor)
/// passes all-present.
pub fn validate_and_apply_property_descriptor(
    obj: &JsObject,
    key: PropertyKey,
    descriptor: PropertyDescriptor,
    presence: Presence,
    extensible: bool,
) -> Result<(), InterpError> {
    let desc_is_accessor = presence.get || presence.set;
    let desc_is_data = (presence.value || presence.writable) && !desc_is_accessor;

    // Arguments Exotic Object [[DefineOwnProperty]] (sec-arguments-exotic-
    // objects-defineownproperty-p-desc): determine whether `P` is a mapped
    // index BEFORE the ordinary define, and apply the post-define mapping
    // effects after it.
    let arg_index = match (&key, obj.borrow().arguments.as_ref()) {
        (PropertyKey::String(name), Some(args)) => crate::interp::array_index(name).and_then(|i| {
            if args.mapped
                && i < args.parameter_cells.len()
                && args.parameter_cells[i].is_some()
                && !args.deleted.get(i).copied().unwrap_or(true)
            {
                Some(i)
            } else {
                None
            }
        }),
        _ => None,
    };

    // 1. Read O.[[GetOwnProperty]](P) as `current`.
    let current = read_own_descriptor(obj, &key);

    // 2. current == None case.
    let Some(current) = current else {
        if !extensible {
            return Err(InterpError::Throw(type_error_value(
                "Cannot define property: object is not extensible",
            )));
        }
        // 7.3.3 step 3: create a fresh property from `descriptor`, filling
        // attribute defaults (false) for any unspecified attribute.
        write_own_descriptor(obj, &key, descriptor);
        return Ok(());
    };

    // 3. If the descriptor carries no field, return without writing.
    if !(presence.value
        || presence.writable
        || presence.get
        || presence.set
        || presence.enumerable
        || presence.configurable)
    {
        return Ok(());
    }

    let current_configurable = current.configurable();

    // 4. Non-configurable invariants.
    if !current_configurable {
        // 4.a. [[Configurable]] may not transition to true.
        if presence.configurable && descriptor.configurable() {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: non-configurable property cannot become configurable",
            )));
        }
        // 4.b. [[Enumerable]] may not change.
        if presence.enumerable && descriptor.enumerable() != current.enumerable() {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: cannot change enumerability of a non-configurable property",
            )));
        }
    }

    // 5. Data ↔ accessor transitions against a non-configurable current.
    if !current_configurable {
        if current.is_data() && desc_is_accessor {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: cannot convert data property to accessor",
            )));
        }
        if current.is_accessor() && desc_is_data {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: cannot convert accessor to data property",
            )));
        }
    }

    // 6. Same-category refinements (only present fields constrain).
    if let PropertyDescriptor::Data {
        value: cur_val,
        attr: cur_attr,
    } = &current
    {
        if desc_is_data && !cur_attr.configurable && !cur_attr.writable {
            // 6.a [[Writable]] may transition true→false, not false→true.
            if presence.writable && descriptor.writable() {
                return Err(InterpError::Throw(type_error_value(
                    "Cannot redefine property: non-writable property cannot become writable",
                )));
            }
            // 6.b If current is non-writable, value may not change (SameValue).
            if presence.value {
                let new_val = match &descriptor {
                    PropertyDescriptor::Data { value, .. } => value,
                    _ => unreachable!("desc_is_data implies Data"),
                };
                if !same_value(new_val, cur_val) {
                    return Err(InterpError::Throw(type_error_value(
                        "Cannot redefine property: cannot change value of a non-writable property",
                    )));
                }
            }
        }
    }
    if let PropertyDescriptor::Accessor {
        get: cur_get,
        set: cur_set,
        ..
    } = &current
    {
        if desc_is_accessor && !current_configurable {
            let new_get = match &descriptor {
                PropertyDescriptor::Accessor { get, .. } => get,
                _ => unreachable!("desc_is_accessor implies Accessor"),
            };
            let new_set = match &descriptor {
                PropertyDescriptor::Accessor { set, .. } => set,
                _ => unreachable!("desc_is_accessor implies Accessor"),
            };
            if (presence.get && !same_value_opt(new_get, cur_get))
                || (presence.set && !same_value_opt(new_set, cur_set))
            {
                return Err(InterpError::Throw(type_error_value(
                    "Cannot redefine property: cannot change get/set of a non-configurable accessor",
                )));
            }
        }
    }

    // 7. Apply — merge present fields over the current property. Extract what
    //    the arguments post-define step needs BEFORE `descriptor` is moved.
    let arg_forward_value = arg_index
        .filter(|_| presence.value)
        .and_then(|_| match &descriptor {
            PropertyDescriptor::Data { value, .. } => Some(value.clone()),
            _ => Some(Value::undefined()),
        });
    let arg_break_for_nonwritable = presence.writable && !descriptor.writable();
    let merged = merge_descriptors(current, descriptor, presence);
    write_own_descriptor(obj, &key, merged);

    // 8. Arguments post-define mapping effects (sec-arguments-exotic-objects-
    //    defineownproperty-p-desc):
    //    a. `[[Value]]` present → forward the value to the shared parameter
    //       cell FIRST (so the formal parameter sees it even when the mapping
    //       is about to be broken — spec step "Set mappedValue to
    //       Desc.[[Value]]" then writes it back into the map).
    //    b. Accessor descriptor OR `[[Writable]]` present-and-false → break the
    //       parameter mapping (the live value was already baked into the own
    //       property via the merge above, so the property keeps it).
    if let Some(i) = arg_index {
        let mut data = obj.borrow_mut();
        if let Some(args_rc) = data.arguments.as_mut() {
            let args_mut = std::rc::Rc::make_mut(args_rc);
            if i < args_mut.deleted.len() {
                if let Some(v) = arg_forward_value {
                    if let Some(cell) = &args_mut.parameter_cells[i] {
                        let _ = cell.set_mutable(v);
                    }
                }
                if desc_is_accessor || arg_break_for_nonwritable {
                    args_mut.deleted[i] = true;
                }
            }
        }
    }
    Ok(())
}

/// Read an ordinary own property descriptor for `key` from `obj` (string or
/// symbol storage). Returns `None` when the property is absent. Mirrors
/// `[[GetOwnProperty]]` for ordinary objects.
fn read_own_descriptor(obj: &JsObject, key: &PropertyKey) -> Option<PropertyDescriptor> {
    let borrowed = obj.borrow();
    // Module namespace exotic [[GetOwnProperty]]: an exported string key has
    // the immutable descriptor { [[Writable]]: true, [[Enumerable]]: true,
    // [[Configurable]]: false } (its value is the live indirect binding, which
    // `ValidateAndApplyPropertyDescriptor` never inspects for a no-change
    // define). A non-exported string key has no own property, so a define is
    // rejected (the namespace is non-extensible). Symbol keys fall through to
    // the ordinary `symbol_properties` table (e.g. `Symbol.toStringTag`).
    if let (Some(namespace), PropertyKey::String(name)) = (&borrowed.module_namespace, key) {
        if namespace.contains_key(name.as_str()) {
            return Some(PropertyDescriptor::Data {
                value: Value::undefined(),
                attr: Attribute {
                    writable: true,
                    enumerable: true,
                    configurable: false,
                },
            });
        }
        return None;
    }
    match key {
        PropertyKey::String(name) => {
            let descriptor = borrowed.properties.get(name).cloned()?;
            // Arguments Exotic [[GetOwnProperty]]: a live mapped index's
            // [[Value]] is the shared parameter cell's CURRENT value, not the
            // call-entry snapshot. ValidateAndApplyPropertyDescriptor reads
            // `current` through this path, so a `defineProperty(arguments, i,
            // {value: v})`-style no-change check against a non-writable property
            // must compare against the live value.
            if let Some(args) = &borrowed.arguments {
                if let Some(index) = crate::interp::array_index(name) {
                    if args.mapped
                        && index < args.parameter_cells.len()
                        && args.parameter_cells[index].is_some()
                        && !args.deleted.get(index).copied().unwrap_or(true)
                    {
                        if let PropertyDescriptor::Data { attr, .. } = &descriptor {
                            let live = args.parameter_cells[index]
                                .as_ref()
                                .and_then(|c| c.get().ok())
                                .unwrap_or_else(|| Value::undefined());
                            return Some(PropertyDescriptor::Data {
                                value: live,
                                attr: *attr,
                            });
                        }
                    }
                }
            }
            Some(descriptor)
        }
        PropertyKey::Symbol(symbol) => borrowed.symbol_properties.get(&symbol.id).cloned(),
    }
}

/// Write (insert/replace) an own property descriptor for `key` on `obj`, keeping
/// `property_order` / `symbol_order` consistent with `OrdinaryOwnPropertyKeys`.
fn write_own_descriptor(obj: &JsObject, key: &PropertyKey, descriptor: PropertyDescriptor) {
    // A module namespace exotic object's own properties are immutable: its
    // exported bindings and `Symbol.toStringTag` never change.
    // `validate_and_apply_property_descriptor` still validates a descriptor
    // against the current one, but applying it here is a no-op.
    if obj.borrow().module_namespace.is_some() {
        let _ = (key, descriptor);
        return;
    }
    let mut borrowed = obj.borrow_mut();
    match key {
        PropertyKey::String(name) => borrowed.insert_string_property(name.clone(), descriptor),
        PropertyKey::Symbol(symbol) => borrowed.insert_symbol_property(symbol.id, descriptor),
    }
}

/// Merge a requested `descriptor` over the `current` property. ECMA-262
/// ValidateAndApplyPropertyDescriptor step 9-12: unspecified fields inherit
/// from the current property, and a specified field replaces it. Presence is
/// threaded from the raw descriptor object so an absent field (e.g. `writable`
/// in `defineProperty(o, "x", {configurable:false})`) leaves the current value
/// untouched instead of materializing to `false`.
fn merge_descriptors(
    current: PropertyDescriptor,
    descriptor: PropertyDescriptor,
    presence: Presence,
) -> PropertyDescriptor {
    // Spec step 9-12 field inheritance:
    //   If Desc.[[Configurable]] is absent → keep current's.
    //   If Desc.[[Enumerable]]  is absent → keep current's.
    //   If Desc is a data descriptor: absent [[Value]] → current value;
    //       absent [[Writable]] → current writable.
    //   If Desc is an accessor descriptor: absent get/set → current get/set.
    let current_attr = current.attr();
    let new_attr = descriptor.attr();
    let attr = Attribute {
        writable: if presence.writable {
            new_attr.writable
        } else {
            current_attr.writable
        },
        enumerable: if presence.enumerable {
            new_attr.enumerable
        } else {
            current_attr.enumerable
        },
        configurable: if presence.configurable {
            new_attr.configurable
        } else {
            current_attr.configurable
        },
    };
    let desc_is_accessor = presence.get || presence.set;
    let desc_is_data = presence.value || presence.writable;
    if desc_is_accessor {
        let (new_get, new_set) = match descriptor {
            PropertyDescriptor::Accessor { get, set, .. } => (get, set),
            _ => (None, None),
        };
        let (cur_get, cur_set) = match current {
            PropertyDescriptor::Accessor { get, set, .. } => (get, set),
            _ => (None, None),
        };
        PropertyDescriptor::Accessor {
            get: if presence.get { new_get } else { cur_get },
            set: if presence.set { new_set } else { cur_set },
            attr,
        }
    } else if desc_is_data {
        let new_value = match &descriptor {
            PropertyDescriptor::Data { value, .. } => value.clone(),
            _ => Value::undefined(),
        };
        let value = if presence.value {
            new_value
        } else {
            match &current {
                PropertyDescriptor::Data { value, .. } => value.clone(),
                _ => Value::undefined(),
            }
        };
        PropertyDescriptor::Data { value, attr }
    } else {
        // A descriptor containing only [[Enumerable]] / [[Configurable]] is
        // generic. It updates attributes without changing the current
        // property's data/accessor category or its value/get/set fields.
        match current {
            PropertyDescriptor::Data { value, .. } => PropertyDescriptor::Data { value, attr },
            PropertyDescriptor::Accessor { get, set, .. } => {
                PropertyDescriptor::Accessor { get, set, attr }
            }
        }
    }
}

/// `SameValue` extended to `Option<Value>`: two `None`s are equal, a value vs
/// `None` is not, otherwise SameValue.
fn same_value_opt(a: &Option<Value>, b: &Option<Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => same_value(x, y),
        _ => false,
    }
}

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
