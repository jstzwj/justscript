# Built-ins Runtime Baseline — 2026-08-13

First complete `built-ins-runtime` Test262 profile baseline.

Report: `target/test262-results/built-ins-runtime/runtime.json`
Pinned Test262: `64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1`

| Files / variants | Executed | Pass | Fail | Incomplete | Skip |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 23,668 / 47,031 | 42,301 | 38,516 | 3,785 | 0 | 4,730 |

Pass rate over executed: **91.1%** (38,516 / 42,301). INCOMPLETE is 0.

## How this compares

- Stage 9A (codex session): 6,085 pass / 23,870 fail / 300 incomplete
- Stage 10A.6: 6,622 pass / 23,337 fail / 296 incomplete
- Stage 10B (pre-baseline, `built-ins-current` 08-13 13:44): 35,776 pass / 6,525 fail
- Baseline (with Object.assign refactor committed, `2aa9fb0`): 37,746 pass / 4,555 fail
- **Workflow 1**: 37,938 pass / 4,363 fail (+192 fail→pass, 0 regressions)
- **Workflow 2** (this doc): 38,516 pass / 3,785 fail (+578 fail→pass, 0 regressions)

The object/proxy/array/string/regexp/temporal work landed during 10B raised built-ins
from ~6.6k to ~35.8k pass. The Object.assign observable-internal-method refactor
committed at `2aa9fb0` added +1,970 fail→pass with zero regressions. The first
built-ins workflow added +192 fail→pass with zero regressions:
`Object.prototype.toString` slot-driven builtin tag, `Promise` `@@toStringTag`,
`%AsyncFunctionPrototype%`/`%AsyncFunction%`, and the generator-family
constructor `[[Prototype]]` fix (→ `%Function%`).

## Workflow 1 details (2026-08-13)

- **Object.prototype.toString** rewritten to derive `builtinTag` from internal
  slots ONLY (Array/Arguments/[[Call]]/Error/[[NumberData]]/[[StringData]]/
  [[BooleanData]]/[[DateValue]]/RegExp); every other tag comes from the
  observable `@@toStringTag` Get, non-String → "Object". toString dir 54→82 pass
  (82/82, 0 fail). Error instances all classify as "[object Error]" regardless
  of subtype (TypeError/RangeError/... share [[ErrorData]] — §20.1.3.6 step 8),
  matching V8.
- **`%PromisePrototype%[@@toStringTag]`** = "Promise" data property
  (non-writable, non-enumerable, configurable).
- **`%AsyncFunctionPrototype%`** ordinary object (proto `%FunctionPrototype%`,
  own `@@toStringTag` = "AsyncFunction"), reachable via
  `async function(){}.constructor`; `%AsyncFunction%` is NOT a global
  (§ is-not-a-global). AsyncFunction dir 16→34 pass.
- **Generator/AsyncFunction/AsyncGeneratorFunction ctors** now have
  `[[Prototype]]` = `%Function%` (was wrongly `%FunctionPrototype%`).
- **Cross-realm GetPrototypeFromConstructor** for `%AsyncFunction%`:
  `function_realm_async_function_prototype` resolves the realm of the newTarget
  so `Reflect.construct(AsyncFunction, [], newTarget)` with a non-object
  `newTarget.prototype` falls back to the newTarget realm's
  `%AsyncFunction.prototype%`. `construct_builtin` now dispatches
  `ASYNC_FUNCTION_CTOR` so the dynamic function is created through
  `GetPrototypeFromConstructor` rather than the ordinary-object fallback path.
- Regressions locked in `crates/js-engine/tests/async_function.rs` (4 tests)
  and `object_prototype.rs` (3 tests).

## Workflow 2 details (2026-08-13)

Implement the four missing Promise static methods. All through native-id
dispatch in `builtins.rs` + shared mutating state in `js-runtime`:

- **`Promise.allSettled`** (`perform_promise_all_settled`): per-element
  fulfill/reject element functions; allSettled rejects immediately on iterator
  abort (`IteratorClose`), fulfills only after every element settled. 172/172.
- **`Promise.race`**: first-settle wins; reject-then-fulfill races honor the
  first settle. Uses the shared `promise_all` runtime state. 162/162.
- **`Promise.any`** (`perform_promise_any` + `PromiseAnyState`): empty iterator →
  `AggregateError` with prototype wired to the correct realm
  (`active_error_prototype("AggregateError")`, was null). New
  `PROMISE_ANY_RESOLVE_ELEMENT` native element wraps the capability resolve and
  forwards a thrown error to the capability reject. 178/178.
- **`Promise.try`** (`perform_promise_try`): builds a capability, calls the
  callback with `...args` forwarded, resolves/rejects the capability. 24/24.
- **`PromiseResolve` rewritten to honor `this`**: previously ignored the
  constructor (always `%Promise%`). Now `PromiseResolve(this, x)` — returns `x`
  unchanged when `x`'s `constructor === this`, else builds a fresh capability
  from `this`. Fixed `Promise.any.call(P, [1])` call-count tests (P invoked 6×
  not 4×). New `promise_resolved` keeps `PromiseResolve(%Promise%, x)`.
- **Harness `Test262Error.thrower`**: static `thrower()` installed on
  `Test262Error` (46 tests depend on it) — `TEST262_ERROR_THROWER` native
  throws a fresh `Test262Error`.
- **GetCapabilitiesExecutor called-twice check**: now "any non-undefined
  resolve/reject already stored" (was "any key present"), so
  `executor(undefined, undefined)` is legal.
- **Element functions** (`all`/`allSettled`/`any`) get explicit
  `proto = Function.prototype` (native `JsFunction::new` defaulted to null).
- **Iterator abort fixes**: `iterator_complete`'s `done` getter throwing, and
  `iterator_value` throwing, now both mark the iterator `[[Done]]` before
  rejecting — no re-entrant `return()` on the already-aborted iterator.

Directory results: any 178/178, race 162/162, all 190/190, allSettled 172/172,
try 24/24 — all 100%. Full built-ins profile 38,516/3,785 (+578 fail→pass vs
Workflow 1). Promise directory pass 484→1052, fail 862→294.

## Failure buckets (3,785 total)

## Failure buckets (4,555 total)

Standard (should implement): ~3,558. Pure-proposal (staging): ~997.

| Bucket | Fails | Status |
| --- | ---: | --- |
| Array.prototype methods | 525 | standard |
| Atomics global | 434 | **global not installed** |
| Set.prototype methods | 326 | standard + set-methods(302 proposal) |
| Math standard methods | 244 | standard |
| AsyncDisposableStack global | 208 | **global not installed** |
| DisposableStack global | 186 | **global not installed** |
| await-dictionary Promise (allKeyed) | 174 | proposal |
| Array.fromAsync | 168 | proposal |
| JSON stringify/parse/rawJSON | 162 | standard |
| Number.prototype | 152 | toString(136) + toExponential(16) |
| Object.prototype | 126 | toString(34) + __define/get__ (68) |
| ShadowRealm global | 124 | **global not installed** |
| Promise prototype then/finally/catch | 110 | standard |
| Map.prototype | 81 | standard |
| global number funcs | 80 | parseInt/parseFloat/isFinite/isNaN |
| Uint8Array.prototype | 76 | standard |
| Error | 66 | standard |
| ... (smaller buckets) | | |

## Highest-leverage root causes

1. **Missing globals (952 variants)**: Atomics(434), DisposableStack(186),
   AsyncDisposableStack(208), ShadowRealm(124) — all **0 pass**, all fail.
   These are stage-4 standard features. explicit-resource-management already has
   213 language-side passes (using/await using), so only the builtin objects are
   missing. Atomics needs the full SharedArrayBuffer/DataView atomic op set.
2. **Number.prototype.toString (136)**: `num_to_string` mishandles NaN/±Infinity
   in radix != 10 (NaN→"0", Infinity→long "1" string, -Infinity→"-"). These must
   return "NaN"/"Infinity"/"-Infinity" verbatim in any radix.
3. **Object.prototype.toString (34)**: proxy-array/function tests fail —
   `Object.prototype.toString` does not recurse through proxy target for the
   builtin tag (`IsArray`/`IsCallable` must unwrap proxies).
4. **Pure proposals (997)**: set-methods, upsert, change-array-by-copy,
   Array.fromAsync, uint8array-base64/hex, Math.sumPrecise, await-dictionary.
   Engine already partially implements several (WeakMap.getOrInsert 43 pass,
   TypedArray.with 42 pass, Set methods ~10 pass each). Decide: continue
   implementing vs skip-list.

(Promise any/allSettled/race/try — formerly ~496 variants, the #2 root cause —
implemented in Workflow 2 and now fully passing.)

## Next-work priorities (by leverage × effort)

1. Install the four missing globals (Atomics, DisposableStack,
   AsyncDisposableStack, ShadowRealm) — **~952 variants**.
2. Fix Number.prototype.toString NaN/Infinity — **~136 variants** (small fix).
3. Fix Object.prototype.toString proxy unwrap — **~34 variants** (small fix).
4. Continue proposal methods already partially implemented.
5. Promise prototype then/finally/catch (~110) — standard, the largest
   remaining Promise-family bucket.

The strict acceptance gate is zero PASS→FAIL and zero PASS→INCOMPLETE between
profile runs (verified with `scripts/diff-profile.py`).
