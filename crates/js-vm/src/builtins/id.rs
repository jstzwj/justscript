//! 781 个内建函数 ID 常量表（阶段 2 从原 builtins.rs 的 `pub mod id` 块机械搬出）。
//!
//! 调度机制不变：`Builtin` 持有 `id`，`call_fallback` 按 id 巨型 match 分派。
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
/// lives in ObjectData.iterator(), never in reflectable properties.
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
pub const REFLECT_GET_PROTO: u16 = 650;
pub const REFLECT_IS_EXTENSIBLE: u16 = 651;
/// `Object.hasOwn(O, P)` — the static operation is distinct from
/// `%ObjectPrototype%.hasOwnProperty`, because its object and key are its
/// first two arguments rather than its receiver and first argument.
pub const OBJECT_HAS_OWN_STATIC: u16 = 652;
/// `%AsyncFunction%` dynamic function constructor (`async function f(){}`
/// `.constructor`, also exposed as the global `AsyncFunction`).
pub const ASYNC_FUNCTION_CTOR: u16 = 653;
/// `Promise.allSettled` static — the all-settled combinator.
pub const PROMISE_ALL_SETTLED: u16 = 654;
/// `Promise.race` static — the race combinator.
pub const PROMISE_RACE: u16 = 655;
/// `Promise.any` static — the any combinator (AggregateError on all reject).
pub const PROMISE_ANY: u16 = 656;
/// `Promise.try` static.
pub const PROMISE_TRY: u16 = 657;
/// Internal `Promise.allSettled` resolve-element function (writes
/// `{status:"fulfilled", value}` into the shared values list).
pub const PROMISE_ALL_SETTLED_RESOLVE_ELEMENT: u16 = 658;
/// Internal `Promise.allSettled` reject-element function (writes
/// `{status:"rejected", reason}` into the shared values list).
pub const PROMISE_ALL_SETTLED_REJECT_ELEMENT: u16 = 659;
/// Internal `Promise.any` reject-element function (accumulates errors).
pub const PROMISE_ANY_REJECT_ELEMENT: u16 = 660;
/// Internal `Promise.any` resolve-element function: the first fulfillment
/// calls the capability resolve, and any abrupt completion from it is
/// forwarded to the capability reject (test262 capability-resolve-throws-reject).
pub const PROMISE_ANY_RESOLVE_ELEMENT: u16 = 661;
/// `Test262Error.thrower` — throws a fresh Test262Error (upstream `sta.js`).
pub const TEST262_ERROR_THROWER: u16 = 662;
/// `DisposableStack` constructor (Explicit Resource Management §27.3).
pub const DISPOSABLE_STACK_CTOR: u16 = 664;
/// `DisposableStack.prototype.use(value)`.
pub const DISPOSABLE_STACK_USE: u16 = 665;
/// `DisposableStack.prototype.adopt(value, onDispose)`.
pub const DISPOSABLE_STACK_ADOPT: u16 = 666;
/// `DisposableStack.prototype.defer(onDispose)`.
pub const DISPOSABLE_STACK_DEFER: u16 = 667;
/// `DisposableStack.prototype.move()`.
pub const DISPOSABLE_STACK_MOVE: u16 = 668;
/// `DisposableStack.prototype.dispose()` (also `[Symbol.dispose]`).
pub const DISPOSABLE_STACK_DISPOSE: u16 = 669;
/// Getter for `DisposableStack.prototype.disposed`.
pub const DISPOSABLE_STACK_DISPOSED_GET: u16 = 670;
/// Internal disposer closure for `adopt(value, onDispose)` — calls
/// `onDispose(value)` when the stack disposes.
pub const DISPOSABLE_STACK_ADOPT_DISPOSE: u16 = 671;
/// `AsyncDisposableStack` constructor (§27.4).
pub const ASYNC_DISPOSABLE_STACK_CTOR: u16 = 672;
/// `AsyncDisposableStack.prototype.use(value)`.
pub const ASYNC_DISPOSABLE_STACK_USE: u16 = 673;
/// `AsyncDisposableStack.prototype.adopt(value, onDispose)`.
pub const ASYNC_DISPOSABLE_STACK_ADOPT: u16 = 674;
/// `AsyncDisposableStack.prototype.defer(onDispose)`.
pub const ASYNC_DISPOSABLE_STACK_DEFER: u16 = 675;
/// `AsyncDisposableStack.prototype.move()`.
pub const ASYNC_DISPOSABLE_STACK_MOVE: u16 = 676;
/// `AsyncDisposableStack.prototype.disposeAsync()`.
pub const ASYNC_DISPOSABLE_STACK_DISPOSE_ASYNC: u16 = 677;
/// Getter for `AsyncDisposableStack.prototype.disposed`.
pub const ASYNC_DISPOSABLE_STACK_DISPOSED_GET: u16 = 678;
/// `ShadowRealm` constructor (§29.8).
pub const SHADOW_REALM_CTOR: u16 = 679;
/// `ShadowRealm.prototype.evaluate(source)`.
pub const SHADOW_REALM_EVALUATE: u16 = 680;
/// `ShadowRealm.prototype.importValue(specifier, exportName)`.
pub const SHADOW_REALM_IMPORT_VALUE: u16 = 681;
/// Internal `[[Call]]` of a WrappedFunction (cross-realm callable wrapper).
pub const WRAPPED_FUNCTION_CALL: u16 = 682;
/// Atomics namespace members.
pub const ATOMICS_ADD: u16 = 683;
pub const ATOMICS_AND: u16 = 684;
pub const ATOMICS_COMPARE_EXCHANGE: u16 = 685;
pub const ATOMICS_EXCHANGE: u16 = 686;
pub const ATOMICS_IS_LOCK_FREE: u16 = 687;
pub const ATOMICS_LOAD: u16 = 688;
pub const ATOMICS_NOTIFY: u16 = 689;
pub const ATOMICS_OR: u16 = 690;
pub const ATOMICS_PAUSE: u16 = 691;
pub const ATOMICS_STORE: u16 = 692;
pub const ATOMICS_SUB: u16 = 693;
pub const ATOMICS_WAIT: u16 = 694;
pub const ATOMICS_WAIT_ASYNC: u16 = 695;
pub const ATOMICS_XOR: u16 = 696;
/// Getter for `Symbol.prototype.description`.
pub const SYMBOL_PROTO_DESCRIPTION: u16 = 697;
/// Test262 host hook: detach the given ArrayBuffer's backing store
/// (DetachArrayBuffer), making subsequent accesses throw TypeError.
pub const TEST262_DETACH_ARRAY_BUFFER: u16 = 698;
/// Test262 host hook: run a full GC pass now (V8 `--expose-gc` analog,
/// surfaced as `$262.gc()` like V8's own test262 harness).
pub const TEST262_GC: u16 = 699;
// Array.prototype methods implemented as spec-generic array-like
// algorithms (ToObject + LengthOfArrayLike), installed as real
// `%ArrayPrototype%` properties.
pub const ARR_COPY_WITHIN: u16 = 700;
pub const ARR_FIND_INDEX: u16 = 701;
pub const ARR_FIND_LAST: u16 = 702;
pub const ARR_FIND_LAST_INDEX: u16 = 703;
pub const ARR_FLAT_MAP: u16 = 704;
pub const ARR_TO_REVERSED: u16 = 705;
pub const ARR_TO_SORTED: u16 = 706;
pub const ARR_TO_SPLICED: u16 = 707;
pub const ARR_WITH: u16 = 708;
// Annex B string builtins: the 13 HTML-tagging `String.prototype` methods
// (B.2.3) and the `escape`/`unescape` globals (B.2.1).
pub const STR_ANCHOR: u16 = 709;
pub const STR_BIG: u16 = 710;
pub const STR_BLINK: u16 = 711;
pub const STR_BOLD: u16 = 712;
pub const STR_FIXED: u16 = 713;
pub const STR_FONTCOLOR: u16 = 714;
pub const STR_FONTSIZE: u16 = 715;
pub const STR_ITALICS: u16 = 716;
pub const STR_LINK: u16 = 717;
pub const STR_SMALL: u16 = 718;
pub const STR_STRIKE: u16 = 719;
pub const STR_SUB: u16 = 720;
pub const STR_SUP: u16 = 721;
pub const GLOBAL_ESCAPE: u16 = 722;
pub const GLOBAL_UNESCAPE: u16 = 723;
// Annex B legacy RegExp statics (§22.2.10): one shared getter native that
// dispatches on the accessor's own name ("get $1" … "get rightContext"),
// plus the input setter.
pub const REGEXP_LEGACY_GETTER: u16 = 724;
pub const REGEXP_LEGACY_INPUT_SETTER: u16 = 725;
/// Annex B B.2.3.16 `String.prototype.substr`.
pub const STR_SUBSTR: u16 = 726;
// ES2025 built-in families: Array.of, the remaining Math statics,
// BigInt.asIntN/asUintN, Object.fromEntries / groupBy, String.raw,
// Map.getOrInsert(+Computed)/groupBy, Error.isError and the seven
// Set.prototype set-operation methods.
pub const ARRAY_OF: u16 = 727;
pub const MATH_CBRT: u16 = 728;
pub const MATH_CLZ32: u16 = 729;
pub const MATH_COSH: u16 = 730;
pub const MATH_EXPM1: u16 = 731;
pub const MATH_FROUND: u16 = 732;
pub const MATH_HYPOT: u16 = 733;
pub const MATH_IMUL: u16 = 734;
pub const MATH_LOG1P: u16 = 735;
pub const MATH_LOG2: u16 = 736;
pub const MATH_SINH: u16 = 737;
pub const MATH_TANH: u16 = 738;
pub const MATH_F16ROUND: u16 = 758;
pub const MATH_ACOSH: u16 = 759;
pub const MATH_ASINH: u16 = 739;
pub const MATH_ATANH: u16 = 740;
pub const MATH_SUM_PRECISE: u16 = 741;
pub const BIGINT_AS_INT_N: u16 = 742;
pub const BIGINT_AS_UINT_N: u16 = 743;
pub const OBJECT_FROM_ENTRIES: u16 = 744;
pub const STRING_RAW: u16 = 745;
pub const MAP_GET_OR_INSERT: u16 = 746;
pub const MAP_GET_OR_INSERT_COMPUTED: u16 = 747;
pub const MAP_GROUP_BY: u16 = 748;
pub const OBJECT_GROUP_BY: u16 = 749;
pub const ERROR_IS_ERROR: u16 = 750;
pub const SET_UNION: u16 = 751;
pub const SET_INTERSECTION: u16 = 752;
pub const SET_DIFFERENCE: u16 = 753;
pub const SET_SYMMETRIC_DIFFERENCE: u16 = 754;
pub const SET_IS_DISJOINT_FROM: u16 = 755;
pub const SET_IS_SUBSET_OF: u16 = 756;
pub const SET_IS_SUPERSET_OF: u16 = 757;
// ES2025 Uint8Array base64/hex conversions (uint8array-base64, Stage 4):
// `fromBase64`/`fromHex` are statics on the %Uint8Array% constructor, the
// other four live ONLY on %Uint8Array.prototype% (ValidateUint8Array
// rejects every other typed-array kind).
pub const U8_TO_BASE64: u16 = 760;
pub const U8_TO_HEX: u16 = 761;
pub const U8_SET_FROM_BASE64: u16 = 762;
pub const U8_SET_FROM_HEX: u16 = 763;
pub const U8_FROM_BASE64: u16 = 764;
pub const U8_FROM_HEX: u16 = 765;
// await-dictionary (Stage 3): Promise.allKeyed / Promise.allSettledKeyed
// and their shared PerformPromiseAllKeyed element functions.
pub const PROMISE_ALL_KEYED: u16 = 766;
pub const PROMISE_ALL_SETTLED_KEYED: u16 = 767;
pub const PROMISE_ALL_KEYED_FULFILLED: u16 = 768;
pub const PROMISE_ALL_KEYED_REJECTED: u16 = 769;
// Array.fromAsync (Stage 4) and its promise-resume continuation elements.
pub const ARRAY_FROM_ASYNC: u16 = 770;
pub const FROM_ASYNC_ON_FULFILLED: u16 = 771;
pub const FROM_ASYNC_ON_REJECTED: u16 = 772;
// ES2025 json-parse-with-source: JSON.rawJSON / JSON.isRawJSON.
pub const JSON_RAW_JSON: u16 = 773;
pub const JSON_IS_RAW_JSON: u16 = 774;
// Annex B (B.2.2): Object.prototype __defineGetter__/__defineSetter__.
pub const OBJECT_DEFINE_GETTER: u16 = 775;
pub const OBJECT_DEFINE_SETTER: u16 = 776;
/// `%FunctionPrototype%[@@hasInstance]%` — OrdinaryHasInstance exposed.
pub const FUNCTION_HAS_INSTANCE: u16 = 777;
/// `get`/`set Error.prototype.stack` (ES2025 error-stack-accessor).
pub const ERROR_STACK_GET: u16 = 778;
pub const ERROR_STACK_SET: u16 = 779;
/// `get [Symbol.species]` — shared by every species-bearing constructor.
pub const SPECIES_GETTER: u16 = 780;
/// `Number.isSafeInteger` (§21.1.2.4).
pub const NUM_IS_SAFE_INTEGER: u16 = 781;
/// `%AsyncIteratorPrototype%[Symbol.asyncDispose]` (§27.1.2.4).
pub const ASYNC_ITERATOR_ASYNC_DISPOSE: u16 = 782;
/// The unwrap closure of asyncDispose's PerformPromiseThen (returns undefined).
pub const ASYNC_DISPOSE_UNWRAP: u16 = 783;
/// AsyncGeneratorAwaitReturn's fulfilled handler: fulfills the request promise
/// (carried in `bound_object`) with `«value: v, done: true»`.
pub const ASYNC_GEN_AWAIT_RETURN_HANDLER: u16 = 784;
/// AsyncFromSyncIteratorContinuation's rejected handler: closes the underlying
/// sync iterator (carried in `bound_object`), then rethrows the reason so the
/// chained `then` rejects with it. NOTE: 784..=786 are the async-generator
/// trio's `natives[id]` slots (`native_id::ASYNC_GEN_*` sit at COUNT..COUNT+2);
/// this one lives AFTER them.
pub const ASYNC_FROM_SYNC_CLOSE_REJECT: u16 = 787;
pub const MODULE_SOURCE_TAG: u16 = 788;
pub const SHADOW_IMPORT_FULFILLED: u16 = 789;
pub const SHADOW_IMPORT_REJECTED: u16 = 790;
pub const TEST262_HTML_DDA: u16 = 791;
pub const REGEXP_COMPILE: u16 = 792;
pub const FLOAT16_ARRAY_CTOR: u16 = 793;
pub const AGENT_START: u16 = 794;
pub const AGENT_BROADCAST: u16 = 795;
pub const AGENT_RECEIVE: u16 = 796;
pub const AGENT_REPORT: u16 = 797;
pub const AGENT_GET_REPORT: u16 = 798;
pub const AGENT_LEAVING: u16 = 799;
pub const AGENT_NOW: u16 = 800;
pub const AGENT_SLEEP: u16 = 801;
pub const INTL_CANONICAL_LOCALES: u16 = 802;
pub const INTL_SUPPORTED_VALUES: u16 = 803;
pub const INTL_SUPPORTED_LOCALES: u16 = 804;
pub const INTL_LOCALE_CTOR: u16 = 805;
pub const INTL_SEGMENTER_CTOR: u16 = 806;
pub const INTL_LIST_CTOR: u16 = 807;
pub const INTL_COLLATOR_CTOR: u16 = 808;
pub const INTL_PLURAL_CTOR: u16 = 809;
pub const INTL_NUMBER_CTOR: u16 = 810;
pub const INTL_RELATIVE_CTOR: u16 = 811;
pub const INTL_DURATION_CTOR: u16 = 812;
pub const INTL_DISPLAY_CTOR: u16 = 813;
pub const INTL_DATE_CTOR: u16 = 814;
pub const INTL_LOCALE_BASENAME: u16 = 815;
pub const INTL_LOCALE_CALENDAR: u16 = 816;
pub const INTL_LOCALE_CASE_FIRST: u16 = 817;
pub const INTL_LOCALE_COLLATION: u16 = 818;
pub const INTL_LOCALE_FIRST_DAY: u16 = 819;
pub const INTL_LOCALE_HOUR_CYCLE: u16 = 820;
pub const INTL_LOCALE_LANGUAGE: u16 = 821;
pub const INTL_LOCALE_NUMBERING: u16 = 822;
pub const INTL_LOCALE_NUMERIC: u16 = 823;
pub const INTL_LOCALE_REGION: u16 = 824;
pub const INTL_LOCALE_SCRIPT: u16 = 825;
pub const INTL_LOCALE_VARIANTS: u16 = 826;
pub const INTL_LOCALE_CALENDARS: u16 = 827;
pub const INTL_LOCALE_COLLATIONS: u16 = 828;
pub const INTL_LOCALE_HOURS: u16 = 829;
pub const INTL_LOCALE_NUMBERS: u16 = 830;
pub const INTL_LOCALE_TEXT_INFO: u16 = 831;
pub const INTL_LOCALE_ZONES: u16 = 832;
pub const INTL_LOCALE_WEEK_INFO: u16 = 833;
pub const INTL_LOCALE_MAXIMIZE: u16 = 834;
pub const INTL_LOCALE_MINIMIZE: u16 = 835;
pub const INTL_LOCALE_STRING: u16 = 836;
pub const INTL_SEGMENTER_OPTIONS: u16 = 837;
pub const INTL_SEGMENTER_SEGMENT: u16 = 838;
pub const INTL_SEGMENTER_ITERATOR: u16 = 839;
pub const INTL_SEGMENTER_CONTAINING: u16 = 840;
pub const INTL_SEGMENTER_NEXT: u16 = 841;
pub const INTL_LIST_OPTIONS: u16 = 842;
pub const INTL_LIST_FORMAT: u16 = 843;
pub const INTL_LIST_PARTS: u16 = 844;
pub const INTL_COLLATOR_OPTIONS: u16 = 845;
pub const INTL_COLLATOR_COMPARE: u16 = 846;
pub const INTL_COLLATOR_BOUND: u16 = 847;
pub const INTL_COLLATOR_LOWER: u16 = 848;
pub const INTL_COLLATOR_UPPER: u16 = 849;
pub const INTL_PLURAL_OPTIONS: u16 = 850;
pub const INTL_PLURAL_SELECT: u16 = 851;
pub const INTL_PLURAL_RANGE: u16 = 852;
pub const INTL_NUMBER_OPTIONS: u16 = 853;
pub const INTL_NUMBER_FORMAT: u16 = 854;
pub const INTL_NUMBER_BOUND: u16 = 855;
pub const INTL_NUMBER_PARTS: u16 = 856;
pub const INTL_NUMBER_RANGE: u16 = 857;
pub const INTL_NUMBER_RANGE_PARTS: u16 = 858;
pub const INTL_NUMBER_LOCAL_NUMBER: u16 = 859;
pub const INTL_NUMBER_LOCAL_BIGINT: u16 = 860;
pub const INTL_RELATIVE_OPTIONS: u16 = 861;
pub const INTL_RELATIVE_FORMAT: u16 = 862;
pub const INTL_RELATIVE_PARTS: u16 = 863;
pub const INTL_DURATION_OPTIONS: u16 = 864;
pub const INTL_DURATION_FORMAT: u16 = 865;
pub const INTL_DURATION_PARTS: u16 = 866;
pub const INTL_DISPLAY_OPTIONS: u16 = 867;
pub const INTL_DISPLAY_OF: u16 = 868;
pub const INTL_DATE_OPTIONS: u16 = 869;
pub const INTL_DATE_FORMAT: u16 = 870;
pub const INTL_DATE_BOUND: u16 = 871;
pub const INTL_DATE_PARTS: u16 = 872;
pub const INTL_DATE_RANGE: u16 = 873;
pub const INTL_DATE_RANGE_PARTS: u16 = 874;
pub const INTL_LAST_CTOR: u16 = INTL_DATE_CTOR;
pub const INTL_LAST: u16 = INTL_DATE_RANGE_PARTS;
pub const COUNT: u16 = INTL_LAST + 1;
