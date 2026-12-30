# Test262 Conformance Matrix

The matrix reports parsing and Early Errors separately from execution.
Every runtime variant excluded as a parse negative must be checked by the
front end. Summing passes across both phases would double count scripts.

| Profile | Test tree | Phases reported |
| --- | --- | --- |
| `language-front-end` | `test/language` | parse and Early Errors |
| `language-runtime` | `test/language` | runtime |
| `built-ins-front-end` | `test/built-ins` | parse and Early Errors |
| `built-ins-runtime` | `test/built-ins` | runtime |
| `annexB` | `test/annexB` | front-end and runtime, separately |
| `intl402` | `test/intl402` | front-end and runtime, separately |

Use a complete Git checkout at `test262/test262` with clean `test` and
`harness` directories. The matrix accepts the [historical pin](../test262-revision.txt)
and the [M37 upstream revision](../scripts/test262-fixes-revision.txt).
It builds a release runner once per invocation. The
[release checks](release-checks.md) verify variant counts for the selected
revision and compare engines on the same checkout.

```bash
# One profile
scripts/test262-matrix.sh language-front-end

# Every profile, with the interpreter for the runtime phases
scripts/test262-matrix.sh all

# Four runtime reports, with JIT enabled in the workers
scripts/test262-matrix.sh runtime test262/test262 target/test262-jit jit

# Linked objects on Linux with ld.lld
scripts/test262-matrix.sh runtime test262/test262 target/test262-aot aot

# Compare the evaluated variants of one profile
scripts/diff-profile.py target/test262-results/language-runtime/runtime.json \
  target/test262-jit/language-runtime/runtime.json --show-flips 10
```

The `annexB` and `intl402` directories each keep `front-end.json` and `runtime.json` separate.
The other directories contain one report each. The CLI defaults to
`execute --mode interpret`. Build `js-test262` with `--features jit` for
`execute --mode jit`. The parent forwards the mode to each fresh worker,
including the scripts used to install harness helpers. The runtime JSON
records `backend`, and JIT workers report compilation attempts, native
entries, interpreted calls, numeric slow paths,
[property cache activity](cranelift.md#property-inline-caches),
[call-site counters](cranelift.md#call-site-counters) and
[loop optimizations](cranelift.md#loop-optimizations) per variant. A variant
can contain both native and interpreted calls. A missing worker counter
record for a judged JIT outcome makes that variant incomplete.

The [AOT worker](../crates/js-test262/src/aot.rs) compiles the test to a
relocatable object, links with `ld.lld`, loads the sealed ELF image and
calls its exported entry. Link and load errors fail the run. The gate
checks the requested root body separately from helpers and dependencies.
Dynamic source such as `eval` can still run in the VM. See
[M37 execution coverage](release-checks.md#m37-coverage) for the cases
that must throw before the root runs.

The historical snapshots below describe earlier revisions. Use the
[M37 report](reports/m37.json) for current totals and status checksums.
The [M36](reports/m36.json), [M35](reports/m35.json), [M34](reports/m34.json), [M33](reports/m33.json), [M32](reports/m32.json), [M31](reports/m31.json), [M30](reports/m30.json), [M29](reports/m29.json), [M28](reports/m28.json), [M19](reports/m19.json), [M18](reports/m18.json), [M17](reports/m17.json), [M16](reports/m16.json) and [M15](reports/m15.json)
results cover the historical pin.
Compared with [M10](reports/m10.json), ten previously incomplete built-in
variants now pass after decoding Unicode escapes in RegExp group names.
The [M9](reports/m9.json), [M8](reports/m8.json), [M7](reports/m7.json), [M6](reports/m6.json)
and [M5](reports/m5.json) reports retain earlier results.

## Historical Front-End Snapshot

Snapshot taken 2026-08-14 at HEAD `9e35541`. Pinned Test262 revision:
`64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1`.

| Profile | Files/variants | Pass | Fail | Incomplete | Skip |
| --- | ---: | ---: | ---: | ---: | ---: |
| `language-front-end` | 23,711 / 44,475 | 44,475 | 0 | 0 | 0 |
| `annexB` front-end | 1,086 / 1,377 | 1,166 | 211 | 0 | 0 |

## Historical Built-ins Runtime Snapshot

This run used the pinned `test/built-ins` runtime profile. The report path was
`target/test262-results/built-ins-runtime/runtime.json`.

| Profile | Files / variants | Executed | Pass | Fail | Incomplete | Skip |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `built-ins-runtime` | 23,668 / 47,031 | 42,415 | 39,602 | 2,801 | 12 | 4,616 |

The pass rate over executed variants is 93.4%. The 10B
object/proxy/array/string/regexp/temporal work raised built-ins from ~6.6k to
~35.8k pass; the Object.assign observable-internal-method refactor (`2aa9fb0`)
added +1,970 fail→pass with zero regressions; the first built-ins workflow
(`Object.prototype.toString` slot-driven builtin tag + `Promise` `@@toStringTag`
+ `%AsyncFunctionPrototype%`/`%AsyncFunction%` + the generator-family
constructor `[[Prototype]]` fix → `%Function%`) added +192 fail→pass with zero
regressions; the second built-ins workflow implemented the missing Promise
statics (`Promise.allSettled` / `race` / `any` / `try`), rewrote `PromiseResolve`
to honor its constructor, and added the harness `Test262Error.thrower`,
adding +578 fail→pass with zero regressions (Promise dir pass 484→1052).
The largest remaining clusters are missing globals (Atomics /
DisposableStack / AsyncDisposableStack / ShadowRealm, ~952 variants, 0 pass),
`Number.prototype.toString` NaN/Infinity handling (~136) and
`Object.prototype.toString` proxy unwrap (fixed, now only async-from-sync
iteration edge cases remain). The 12 `INCOMPLETE` are all regexp-named-group
Unicode-escape-in-name gaps (pre-existing, not regressions). Analysis and
buckets are kept in `docs/built-ins-runtime-baseline.md`.

## Historical Language Runtime Snapshot

This run used the pinned `test/language` runtime profile. The report path was
`target/test262-results/language-runtime/runtime.json`.

| Profile | Files / variants | Executed | Pass | Fail | Incomplete | Skip |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `language-runtime` | 23,711 / 44,475 | 36,114 | 36,114 | 0 | 0 | 8,361 |

The pass rate over executed variants is 100.0%. This is not combined with the
front-end, built-ins, Annex B, or ECMA-402 profiles. The 8,361 skipped variants
are parse-phase negatives (8,252) plus a long tail of unsupported harness
includes (`fnGlobalObject.js` / `tcoHelper.js` / `proxyTrapsHelper.js` /
`wellKnownIntrinsicObjects.js`) and the `import-bytes` proposal
feature-gate; every executed variant passes.

Round 7A (2026-08-04) closed the **computed-property-name-from-await** cluster
(9/9): `{ [await 9]: 9 }` object literals and `class C { [await 9]() {...} }`
declarations at module top level, where the `await` suspends mid-computed-key
evaluation. Root cause: `try`/`catch`/`finally` bodies were compiled without
the block `in_block` flag, so a `let`/`const`/`class` declared inside them did
NOT `RenewLocal` — the module environment's already-initialized hoisted cell
was re-initialized by `InitLocal`, raising "assignment to immutable binding".
`compile_try` now sets `in_block` around the try/catch/finally bodies and
`Decl::Class` renews its binding when `in_block > 0` (mirroring `store_binding_ident`).

Round 7B (2026-08-04) implemented **Explicit Resource Management** (`using` /
`await using`) — `test/language/statements/using` + `await-using`. Frozen
bytecode contracts: `EnterDisposableScope` / `AddDisposableResource`
(operand 0=sync, 1=async) / `DisposeResources`; frame `disposable_scopes`
stack + `PendingControl`. A statement list containing a `using` declaration is
compiled as a finally-protected region so `return`/`throw`/`break` all run
disposal. `add_disposable_resource` implements GetDisposeMethod (async
`@@asyncDispose` with fallback `@@dispose`; sync null/undefined records nothing;
async null records a method-less record for `Await(undefined)` at scope exit).
`dispose_scope` disposes LIFO (async resources suspend via the shared
continuation, replayed on resume); `%SuppressedError%` aggregates a disposer
error over a pending throw. Parser fix: top-level `using`/`await using` now
hoist to `ProgramItem::Decl` so the module binder sees the binding. Harness:
`asyncHelpers.js` runs as a preamble for async tests, and `$DONE`/`assert` are
mirrored onto the global object (`globalThis.$DONE` resolves) — this unlocked
~110 previously-skipped async tests. Net vs 7A: **+155 PASS** (26,727 → 26,882),
**0 PASS→FAIL regression** (vs `runtime.6a1-final.json`), but FAIL 5,199 → 5,265
and 2 INCOMPLETE appear purely from newly-executed async/using tests (known
gaps: async-disposer rejection propagation to catch, import-defer TLA +
asyncTest, block-scope flattening, for-of head using per-iteration dispose).
`using` 80/9, `await-using` 96/21, async-generator 489/13, arguments 430/430
preserved, workspace green.

**Round 7B.1 (2026-08-04)** — 修正 7B 的阻塞项（`using`/`await using`）。Frozen
persistent continuation: `DisposeContinuation { remaining, accumulated, pending,
fallthrough, awaiting }` carried inside `AsyncContinuation::dispose` and
`CallFrame::dispose_continuation`, so an async disposer suspension survives
multiple awaits without losing the not-yet-released resources. (a) **async
disposer sync-throw keeps disposing**: the async branch now aggregates a
synchronously-thrown disposer error into the `%SuppressedError%` chain and
`continue`s (the old `?` early-returned and dropped earlier resources). (b)
**`await using` → sync `@@dispose` fallback no longer awaits the return value**:
GetDisposeMethod requires the sync disposer be called but its Promise never
awaited; a sync throw becomes a rejected Promise. Implemented as an internal
native `SYNC_DISPOSE_FALLBACK` wrapper. (c) **`for (using/await using x of ...)`
per-iteration scope**: each iteration enters its own finally-protected
disposable scope, disposed on fall-through / `continue` / `break` / `return` /
`throw`, with resource disposal **before** the outer `IteratorClose`. (d)
**break/continue unwind disposable scopes**: `emit_dispose_unwind` emits inline
`TryEnd` + `DisposeResources` for each scope crossed (innermost first), fixing
nested `while { using x; break; }` stack overflow. (e) **`%SuppressedError%`
intrinsic fixed**: `name`/`message` moved to the prototype (writable/
non-enumerable/configurable), instance own `error`/`suppressed` are non-enumerable,
`message` own only when a non-undefined arg is given. (f) **module harness**:
`asyncHelpers.js` etc. are now prepended to the *entry module*'s source (not just
script preambles) via `with_entry_prefix`, and an unreadable harness include is a
hard INCOMPLETE. Net vs 7B (`runtime.7b.json`): **26,882 → 26,896 PASS, 5,265 →
5,251 FAIL**; 16 FAIL→PASS (for-of iteration disposal, for-head throw disposal,
async-disposer error propagation, suppressed-error aggregation,
throws-error-as-is) and 2 PASS→FAIL — `syntax/await-using-outer-inner-using-bindings`
— which is a **pre-existing C-for shadowing defect** (the function's `LocalsTable`
interns a name to ONE slot, so `for (const x = …)` shadows `{ const x = … }` by
`RenewLocal` clobbering the outer cell; pure `const` shadowing fails the same way
and Round 6A1 already had 32 such `block-scope/leave/for-loop-block-let-...`
failures). The 7B "PASS" was an asyncTest harness artefact; 7B.1's harness fix
exposed the real (pre-existing) failure → carried to **7B.2 (real block-scope
Environment Record)**. `await-using` 110/7, `using` 80/9, async-generator
489/13, arguments 430/430, dstr replay 6,900/6,900, workspace green. Not
committed (WIP).

**Round 7B.1.1 (2026-08-04)** — closed the four 7B.1 acceptance blockers,
**zero PASS→FAIL**. (1) **P0 explicit `return` no longer swallowed by
disposal**: `dispose_scope` consumed `frame.completion` but kept only the
`Throw` arm, silently dropping a `Completion::Return` so `function f() { {
using x = …; return 42; } return 7; }` returned `7`. Now a `Return` completion
crossing a disposable scope is preserved for the trailing `FinallyEnd` to
complete (both at fresh entry and across an async-disposer suspension), so the
return value survives — and a `return` crossing a `using` scope plus an outer
ordinary `try/finally` runs both cleanups. (2) **P0 module top-level async
disposal loses its continuation**: the module branch pushed the remainder back
onto the scope and returned `Step::Suspend` without saving the aggregation
chain/pending completion or rewinding the pc, so on resume the remaining
resources were never disposed. The module path now stashes a
`DisposeContinuation` on the frame and rewinds the pc exactly like the async-
function path, and `resume_module_in_graph` routes a fulfilled async-disposer
result as a no-push (observed for abruptness only) and a rejection as a
pending `Throw` (aggregated into `%SuppressedError%` rather than unwinding) —
so multiple top-level `await using` resources all dispose and two rejections
aggregate. (3) **`using`/`await using` are immutable**: modeled as
`BindingKind::Const` (was `Let`), so `using i = null; i = …` throws `TypeError`
(ECMA-262: a `using` binding cannot be reassigned). (4) **`for (using of …)`
parser disambiguation** (Explicit Resource Management PR #166): in a for-of
head, bare `using` immediately followed by `of` (an expression start) parses
as the legacy identifier loop variable, NOT a declaration — `await using of`
stays a declaration, and C-style `for (using of = …; ;)`/`for (using of;;)`
keep `of` as the binding. **Deferred**: real block-scope shadowing (the save/
restore `alloc_fresh` attempt fixed `outer-inner`/`using.js` shadowing but
broke forward-capturing TDZ closures — the closure grabbed the hoisting
pre-pass slot while the declarator minted a fresh one — so it was reverted;
the proper block-aware slot pre-pass is the 7B.2 task), and the spec-faithful
module-harness pre-execution as Scripts (blocked on engine global-property
semantics for script-top-level declarations). Net vs 7B.1: **10 FAIL→PASS,
zero PASS→FAIL** (global 26,896 → 26,906 PASS, 5,251 → 5,241 FAIL). The two
`statements/{using,await-using}` directories settle at **using 86/3/0** and
**await-using 114/3/0** (the 6 residual fails are all block-scope shadowing —
`outer-inner-using-bindings` ×2 each, `using.js`/`await-using.js` module ×1
each — carried to 7B.2). Coordinator regression tests added
(`explicit_return_*`, `disposer_throw_supersedes_pending_return`,
`return_crossing_using_*`, `module_top_level_*`, `using_binding_is_immutable`).
Workspace green, not committed (WIP).

**Round 7B.1.2 (2026-08-05)** — one P0 follow-up caught in review: the
**empty** disposable-scope branch of `dispose_scope` still took
`frame.completion` and only matched `Throw`, so `function f() { { using x =
null; return 42; } return 7; }` returned `7` (a sync `using` of `null`/
`undefined` records no resource, so the scope is empty). 7B.1.1 had fixed the
non-empty and resumed branches but missed this one. Now the empty-scope
branch preserves a pending `Return` on the frame for `FinallyEnd` (and still
surfaces a pending `Throw`), so an empty `using`/`await using` scope no longer
swallows an explicit `return` (incl. across the `Await(undefined)` of an empty
`await using`, and across an outer ordinary `try/finally`). Four regression
tests added (`empty_using_scope_preserves_explicit_return`,
`multiple_null_using_resources_preserve_return`,
`empty_await_using_scope_preserves_return`,
`empty_using_scope_return_crosses_outer_finally`). No test262 transition
(no `using` test exercises the empty-scope + `return` combo), so directory
counts unchanged: using 86/3/0, await-using 114/3/0. Workspace green, WIP.

**Round 7B.2 Task A (2026-08-05)** — the **block-aware slot pre-allocation**
that 7B.1 deferred. `CompilerCtx.scopes` is now a unified chain of FUNCTION
frames (`is_function=true`, holding `var`/parameter/hoisted-function + the
function's top-level lexical bindings) and BLOCK frames (`is_function=false`,
holding a block/loop/for-head/catch's direct `let`/`const`/`using`/`await
using`/class bindings). Two pre-passes replaced the flattened
`collect_bindings`: `collect_hoisted` recurses through blocks/loops/try for
`var`+function names (and into `export`/named-default declarations) while
`collect_scope_lexical` gathers one level of lexical names. Function entry
hoists then pre-allocates the function's lexical bindings into its frame;
`enter_block_in_func` pre-allocates the block's lexical bindings into the new
block frame BEFORE the body compiles, so a forward-capturing closure (textually
before its `using`/`let` declarator) and the declarator share ONE slot — the
TDZ-closure constraint that broke the earlier save/restore `alloc_fresh`
attempt. `declare_lexical_with_kind` REUSES a pre-allocated slot in the current
frame or mints a fresh `LocalTable::alloc_fresh` slot (shadowing an outer
same-name binding, which keeps its own slot and stays visible once the block
exits). `declare_local` (var/param/hoisted) now targets the nearest FUNCTION
frame; `declare_pattern_names_kind` routes lexical leaves through
`declare_lexical_with_kind` (fixing `for (using x of [x])` TDZ — the head's `x`
is now block-scoped and in the TDZ when the iterator expression runs).
`resolve_var`/`resolve_upvalue_in` walk the unified chain innermost-first,
capturing block bindings cross-function as `is_local=true` (block slots are
frame-locals of the parent function). `VarRef::Local` carries the scope index
so `uses_dynamic_name` exempts block-frame lexical bindings from `with`-scope
lookup (they're lexically bound and shadow `with`) — this fixed a
`with`+try/catch regression where a catch param `e` resolved through the wrong
slot via `function.locals.get(name)` (which returns the last same-name slot).
The module environment (`fresh_module_environment`) now builds its cells from
the compiler's per-slot `kinds()` (like `build_locals`) instead of the
name-keyed `uninitialized_slots`/`immutable_slots` sets, which could not
disambiguate two same-name slots in different scopes; the module-function
initializer link routes through `initialize` for lexical (`*default*` anonymous
default function/class) vs `set` for hoisted named-function slots. Net:
**115 FAIL→PASS, 0 PASS→FAIL** (global 26,906 → 27,021 PASS, 5,241 → 5,126
FAIL, 2 → 2 incomplete). The two `statements/{using,await-using}` directories
settle at **using 89/0/0** and **await-using 117/0/0** (the 6 residual
block-scope-shadowing fails eliminated: `outer-inner-using-bindings` ×2 each,
`{using,await-using}.js` module ×1 each, `for-of/head-{using,await-using}-
bound-names-fordecl-tdz` ×2 each). The coordinator
`block_let_shadowing_keeps_outer_value` assertion was updated `2 → 1` (the
nested `let` no longer clobbers the outer binding per spec). Workspace green,
not committed (WIP).

**Round 7B.2 Task A.1 (2026-08-05)** — review-caught correctness fixes to the
Task A cell model (counts unchanged, invariant restored). (1) **Forward-closure
stale-cell P0**: Task A emitted `RenewLocal` at DECLARATION time, so a closure
created textually before its `let`/`using` declarator captured the slot's
pre-renew cell while the declarator swapped in a fresh one (`f = () => x; let x
= 2;` then `f()` threw `ReferenceError`). The cell-renew model is now
**entry-renew + InitLocal-only declarations**: the lexical pre-scan returns
`(name, BindingKind)`; `enter_block_in_func` mints fresh TDZ cells for ALL of
the scope's lexical slots up front (one `RenewLocal` per slot at scope entry),
and the declaration site emits only `InitLocal` (writes the value into the
existing cell). Function-top-level lexical needs no renew (its `build_locals`
cell is stable across the single function entry). `for-in`/`for-of` renew the
head's lexical slot before each iteration's binding init; C-style `for` keeps
its `CreatePerIterationEnvironment` copy triple at the back-edge. (2) **`switch`
CaseBlock scope P0**: the `Stmt::Switch` arm compiled cases directly with no
shared CaseBlock environment, so `case 0: let x = 2` collided with an outer
`let x` (`TypeError: assignment to immutable binding`). Now the discriminant is
evaluated in the OUTER env and stashed, then a shared CaseBlock scope is entered
(all case clauses' direct lexical declarations pre-allocated + entry-renewed)
before case expressions/bodies run. (3) **`with` shadows enclosing block
bindings** (a Task A regression): `uses_dynamic_name` blanket-exempted
block-frame lexical bindings from `with`-scope lookup, so `{ let x = 1; with
({x:2}) { x } }` returned 1 not 2. `Scope` gained an `is_with` marker;
`Stmt::With` pushes a `with` marker frame, and a `Local` reference is dynamic
iff a `with` marker sits strictly between the binding's scope and the current
top (upvalue/global references are dynamic whenever any `with` is active). The
three repros now return 2 / 1 / 2. Net vs Task A: **12 FAIL→PASS, 0 PASS→FAIL**
(global 27,021 → 27,033 PASS, 5,126 → 5,114 FAIL); using 89/0/0 and await-using
117/0/0 **held**. Workspace green, not committed (WIP). (Known gap, deferred:
strict/module block-level function declarations are still hoisted to function
scope — an ES/Annex B semantics item, not in A.1 scope.)

Round 6 raised the pass count to 26,718 / 5,208 (0 incomplete). Round 6A closed
the **Arguments exotic object** to 430/430 (mapped + unmapped, real
`%ThrowTypeError%` accessors on unmapped `callee`, canonical `array_index()`
rejecting `"00"`, `arguments_object_slot` so a parameter named `arguments` does
not suppress the implicit object). Round 6B rebuilt the **async-generator
yield/yield\*** state machine around an explicit
`AsyncGeneratorState { active_request, queue, await_site }`: the active request
is never dequeued before it settles, an awaited value only completes the active
request's IteratorResult (the body resumes on the next consumer request), a
rejection is injected as a Throw at the original `yield` expression (catchable,
or rejects the request if uncaught), `yield*` forwards values verbatim, and all
awaits go through the Promise microtask queue. async-generator went 411→489
pass. Round 6B.2 removed the last synchronous await inside the state machine:
an already-settled delegate promise's `done`/`value` accessors fire in a
microtask, never in the caller's call stack, and an async-from-sync value /
`.return()` result resumes through a job. The 13 remaining failures are
separate subsystems (default-param TDZ, `unscopables`, `for await`, the
`%AsyncIteratorPrototype%`/generator-prototype chain, eval var scope). Zero
regressions against the 6a1 baseline (+1171 fail→pass since then).

The destructuring rework raised this from the 16,966 / 53.1% baseline by **+5,709** fail→pass transitions (Round 2) plus the Round-3 and Round-4 shared-root-cause fixes, with `INCOMPLETE` held at 0. Round 3 closed the intrinsic / exception / generator root causes (3 prior regressions recovered); Round 4 closed the remaining four: the **Arguments exotic object** (mapped + unmapped, `callee`, `length`, `@@iterator` via `%ArrayPrototype%`), **function-frame TDZ** for `let`/`const` (`Cell` split into `initialize` / `set_mutable`, per-slot `BindingKind`, `InitLocal`/`InitUpvalue` opcodes), **completion-aware control flow** (`Completion::{Normal,Return,Throw}`, `return` runs `finally`, generator `.return()` runs the active finally, `IteratorClose` suppresses only on throw), and **`OrdinaryHasInstance`** (prototype-chain walk replacing the `constructor_chain` identity table). A final evaluation-order fix in `lower_array_pattern` — the destructuring target’s Reference is prepared *before* `IteratorStep`, per ECMA-262 13.15.5.5 — closed the last 76. The dedicated `test/language/**/dstr/**` replay set is now **6,900 / 0 / 0**, meeting the acceptance target.

The pass rate is lower than the previously reported 64.8% because that figure
was inflated by a Test262 async-protocol bug: `$DONE(value)` recorded only a
boolean and then threw inside a Promise reaction, where the throw was swallowed,
so any async test that signalled failure via `$DONE(error)` was misclassified
as `PASS`. Per `test262/INTERPRETING.md` an async failure signal must be judged
a failure, so the realm now retains the `$DONE` argument and the runner fails
when it is present. Correcting this reclassified **3797 variants** from a
false `PASS` to an honest `FAIL` — these are genuine async failures (async
generators, async functions, async destructuring, top-level-await rejection
propagation) that the engine does not yet fully implement and that were
previously hidden. None of the 3797 is caused by the prototype-chain or
dynamic-import work below; they are the necessary consequence of fixing the
async taxonomy. A runner regression test pins `$DONE(new Test262Error())` as a
mandatory `FAIL`.

The remaining work that finished the original 41:

Sixteen computed-class-key variants pass because nullish coalescing (`??`)
lowers to real short-circuit control flow that leaves exactly one completion
value on both branches; eight parenthesized update targets (`(x)++`, `++(x)`,
…) recursively unwrap `Expr::Paren` before dispatch; four
duplicate-sloppy-parameter variants reserve a positional frame slot per formal
parameter and map each binding name to the last positional slot, so the body
observes the final argument. The module host keys `RuntimeModule.dependencies`
and the graph cache by a typed `RequestEntry { specifier, phase, attributes }`
together with a `ModuleIdentity { canonical_url, module_type }`, so import
attributes are part of request identity: the same URL imported once as
JavaScript and once with `{ type: "text" }` yields two distinct Module Records.
JSON and text modules are synthetic default-export records. Per
`ParseJSONModule`, a JSON module's default export is produced by the engine's
intrinsic JSON parser at host load time (`js_vm::builtins::parse_json_intrinsic`)
— never by a realm-global `JSON.parse(...)` property access that a dependency
could have mutated before the module evaluates. The parsed value is injected
into the `*default*` local cell at load time and the synthetic module's bytecode
is never evaluated (it has no user code). The realm's own `%ArrayPrototype%` /
`%ObjectPrototype%` are linked onto arrays/objects in the result (preserving
`__proto__`, duplicate-key, array and whitespace semantics), and text is never
parsed as JavaScript. Dynamic `import(specifier, { with: { type } })` preserves
the phase and the literal attributes in the bytecode
(`DynamicModuleRequest`), and the `DynamicImport` opcode carries the **request
index** (not the specifier), so two imports of the same specifier with different
attributes resolve to distinct Module Records — the full ModuleRequest
(specifier + phase + attributes) is the identity, per TC39 Module Requests. The
options expression is still evaluated for side effects in source order.
Source-phase imports (`import source x from "m"`) bind a local immutable cell
directly to the target module's `module_source_cell`; re-exports and namespace
access resolve to one shared ModuleSource exposed as
`$262.AbstractModuleSource`, and the Test262-only `<module source>` virtual
specifier is resolved by a host loader wrapper in `js-test262`, never by the
generic filesystem loader.

The last of the original 41, `import/import-attributes/json-value-array.js`,
passes because the realm mints per-realm `%ObjectPrototype%` and
`%ArrayPrototype%` (in the reserved `realm.object_proto` / `realm.array_proto`
fields) and `Object.prototype` / `Array.prototype` resolve to those same
objects. `%ArrayPrototype%`'s own `[[Prototype]]` is `%ObjectPrototype%`
(`Object.getPrototypeOf(Array.prototype) === Object.prototype`, per
sec-properties-of-the-array-prototype-object). `Object()` and `new Object()`
produce ordinary objects linked to `%ObjectPrototype%`; the Object constructor
is `is_construct`-aware (the `NativeFn::call` trait carries the flag) so a
constructor call keeps the instance the construct path prepared rather than
minting a new one, which preserves subclassing (`class C extends Object {}`).

The VM intrinsics (`install_globals`, `globalThis`, the per-realm intrinsic
prototypes, and the `Array.prototype` wiring) run **once per realm** — guarded
by `realm.intrinsics_initialized` — not once per interpreter. A realm is
long-lived and shared across every interpreter an engine creates (`Engine::run`
/ `run_module` make a fresh interpreter per call), so re-bootstrapping per
execute would both mint fresh prototypes each call (breaking
`getPrototypeOf(objFromRun1) === Array.prototype` in run 2) and overwrite user
modifications to built-ins between runs.

`Array.prototype` is wired as a real property on the Array constructor at realm
bootstrap (mirroring `Object.prototype`), so the ordinary property walk finds
it. Ordinary array/object construction — array literals, `ObjectData` allocation,
`JSON.parse` results, `Array(...)`, and the `Object.keys` /
`Array.prototype.map` / `String.prototype.split` / `Promise.all` / `RegExp.exec`
result arrays — links `[[Prototype]]` to the realm prototypes via the current
interpreter's `array_prototype()` / `object_prototype()` accessors (read
straight from the realm). There is deliberately **no thread-local** prototype: a
process-wide thread-local would let a second interpreter on the same thread
overwrite the first's prototypes, breaking realm isolation, so the prototypes
are threaded explicitly through every creation path. Instance methods still
resolve through the builtin-method fallback (the prototypes themselves carry no
shadowing methods). As a side effect of the bytecode frame and control-flow
repairs, 54 previously-failing variants now pass; one flaky `for-in`
enumeration-order test moved pass→fail by non-deterministic key iteration,
which is pre-existing and
unrelated.

Logical assignment now lowers to short-circuit control flow while retaining a
single prepared Reference, and all truthiness consumers share one `ToBoolean`
implementation. Labelled statements carry explicit break/continue targets;
sloppy `with` uses object Environment Records with Proxy `has`,
`@@unscopables`, closure capture, and global object-record fallback.
Tagged-template sites have a per-Realm TemplateMap and frozen cooked/raw
arrays, while `import.meta` is cached per Module Record. Dynamic argument-list
bytecode drives IteratorRecord for ordinary, method, super, and constructor
calls. Async functions now suspend full frames into Promise reactions, and
async generators serialize concurrent requests through their request queue.

## Destructuring runtime

Binding and assignment patterns share **one recursive compiler walker**
(`lower_pattern` with a `PatternMode::{InitializeBinding, PutValue}` switch),
so parameters, `var`/`let`/`const`, `catch`, assignment expressions, classic
`for`, `for-in`/`for-of` heads, and ordinary/generator/async-generator/object/
class methods and constructors all lower through the same recursion. Only leaf
storage differs (binding writes the existing cell with TDZ/immutability rules;
assignment PutValues a prepared Reference, including member / private / super
targets evaluated once, in source order).

Array patterns consume a real **Iterator Record**, never an integer index. Five
opcodes back this: `GetIterator` (observable `Symbol.iterator` lookup, so
overrides are honoured and the unconditional array/string fast path is gone),
`IterStep` (IteratorStep — `[[Done]]` becomes authoritative and no `next` runs
after exhaustion; an abrupt `next` marks `[[Done]]` so the enclosing cleanup is
a no-op, matching the pinned Test262 "close-skip" semantics), `IterValue`
(observable Get on the live result only — elisions step but never read value),
`IterCollect` (IteratorToList into a fresh current-realm Array for rest), and
`IterClose` (completion-aware IteratorClose — when the frame is unwinding, any
error from retrieving or calling `return` is suppressed so the original
completion wins). Object patterns emit `RequireObjectCoercible` at every
(nested) entry, so `{a:{b}} = {a:null}` or `[{x}] = [null]` raise TypeError
rather than silently binding `undefined`. Object rest and object spread share
one `CopyDataProperties` runtime helper with an explicit SameValue exclusion
list (own enumerable string **and Symbol** keys, accessor/Proxy-observable, in
specification order; result is a fresh current-realm ordinary object).

Iterator cleanup is wired through the existing `TryBegin`/`TryEnd`/`FinallyEnd`
machinery rather than a per-frame cleanup stack: an array pattern and a for-of
body each register a **finally** handler that closes the iterator on an abrupt
throw (with the precedence above), while `continue`/normal completion `TryEnd`
without closing and `break` closes via an explicit break stub that pops the
handler first. `return` from a for-of body is a known remaining gap (it does
not yet close the iterator).

The second rework round made the property pipeline spec-shaped.
`IterValue` now carries the iterator record — `[iterRecord, result] → [value]`
— so a `value`-getter abrupt completion marks `[[Done]]` (preventing a spurious
later `return()`). `CopyDataProperties` is an `Interpreter` method that routes
through the internal method pipeline — `[[OwnPropertyKeys]]`, `[[GetOwnProperty]]`,
`[[Get]]` and `CreateDataProperty` — so accessor getters and Proxy
`ownKeys` / `getOwnPropertyDescriptor` / `get` traps fire, in specification key
order. `Object.defineProperty` / `Reflect.defineProperty` run a full
`ValidateAndApplyPropertyDescriptor` (the legacy reject-on-`current==None` bug
that blocked `obj-ptrn-empty` and getter-abrupt cases is fixed), and `ToObject`
boxes primitives (Number/String/Boolean/Symbol/BigInt wrappers). Array and
String `@@iterator` builtins are installed, the unconditional array/string
indexing fast path is gone (deleting `Array.prototype[Symbol.iterator]` makes
arrays non-iterable), and a primitive string iterates by code unit. Arrays'
`length` is non-enumerable / non-configurable in every array-creation path, so
object spread of an array copies only its indexed entries. A `get_property_value`
proto-chain fallback to `%ObjectPrototype%` lets primitive wrappers resolve
inherited symbol-keyed properties.

### Language Runtime Module Subset

The focused `test/language/module-code` runtime run is tracked as a diagnostic
subset of `language-runtime`, not as a sixth profile and not as the complete
language-runtime result.

| Files / variants | Executed | Pass | Fail | Incomplete | Skip |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 599 / 602 | 407 | 406 | 1 | 0 | 195 |

This snapshot includes real filesystem `_FIXTURE.js` loading, resolution
negatives, isolated realms, Promise jobs and async `$DONE`. The 99.8% rate over
executed cases must not be reported as the language-runtime or project-wide
Test262 pass rate. The three source-phase import/re-export tests pass: the
`import source` syntax is parsed with the correct phase, the source binding
links to the target module's `module_source_cell`, and the namespace re-export
resolves to the shared ModuleSource. The single failing case is
`top-level-await/dynamic-import-rejection.js`, an async test that was a false
`PASS` under the old `$DONE` bug (its rejection-propagation assertions do not
hold); it is now correctly classified as `FAIL` by the async-protocol fix.

Module environments now allocate direct mutable/immutable TDZ cells before
linking, replace import slots with initialized immutable indirect cells, and
instantiate hoisted functions only after those imports are linked. Unresolvable
references use GetValue semantics while `typeof` retains its specified special
case. Default exports use the synthetic `*default*` binding and NamedEvaluation
for anonymous function, generator, arrow, and class definitions.

Class execution now gives each evaluation a fresh private brand, propagates
private environments through element initializer and method closures, installs
base and derived instance elements at their construction boundaries, and
rejects duplicate private method/accessor installation. Static fields,
methods, accessors and blocks execute with the constructor as `this`; ordinary
property writes invoke accessor descriptors, and anonymous field definitions
receive their field names.

The focused `test/language/statements/class/elements` runtime subset currently
reports 1,534 files / 3,054 variants, with all 1,068 executed variants passing,
0 fail, 0 incomplete, and 1,986 skipped. Class methods and accessors carry an
explicit `[[HomeObject]]`; field arrows share the lexical `this` binding and
super environment. Computed keys run `ToPropertyKey`, including
`@@toPrimitive`, exactly once during definition. Public and private element
installation respects extensibility and descriptor invariants, while Proxy
ordinary operations remain distinct from private brand checks.

Direct eval retains its lexical/private/class execution context without leaking
a completed class's private environment. Generator suspension now preserves
that private-environment stack together with locals, handlers, and the shared
Iterator Record. Destructuring assignment and `for-in`/`for-of` assignment
targets use a common Reference preparation and PutValue path. BigInt literals
enter the constant pool as exact arbitrary-precision values rather than through
`f64`.

The standards-based front-end repairs have removed all false accepts from the
current `test/language` corpus. Block and Module Early Errors now compare the
specification's `LexicallyDeclaredNames`, `VarDeclaredNames`, `ExportedNames`,
and `ExportedBindings` collections. The module work removed 32 false accepts
and also fixed 6 valid combined-import forms that the prior AST could not
represent.
Import attributes and arbitrary module namespace names are now represented by
structured `ModuleRequest` and `ModuleExportName` nodes. This removed the 33
targeted failures plus 5 `import bytes` front-end failures; the complete
`test/language/module-code` directory is now 602 / 602.
Identifier tokenization now uses generated Unicode 17.0.0 `ID_Start` and
`ID_Continue` tables, including the `Other_ID_Start` and `Other_ID_Continue`
characters required by those properties. The generator pins both the Unicode
data URL and its SHA-256 digest. Sloppy-script `static` bindings are accepted,
while modules, classes and directive-induced strict mode retain their Early
Errors. The identifier and future-reserved-word directories are now 535 / 535
and 85 / 85 respectively.
Static deferred namespace imports now retain `defer` as the phase of their
structured `ModuleRequest`; ordinary imports and exports retain the evaluation
phase. Contextual-terminal lookahead preserves `import defer from "module"` as
an ordinary default import and rejects escaped or non-namespace deferred forms.
The complete `test/language/import/import-defer` front-end directory is now
107 / 107.

There are no failures in the pinned `language-front-end` profile. This result
only covers parsing and Early Errors: deferred module evaluation, namespace
trigger behaviour and the module loader remain runtime work and are not implied
by this front-end snapshot.

## Interpretation Rules

- A front-end pass means the parser and Early Error checker accepted or
  rejected the source in the required phase. It says nothing about execution.
- A runtime pass means the test actually executed in a fresh realm and met its
  expected completion. Skips and engine-incomplete outcomes are never passes.
- Unsupported Test262 harness includes remain skips until they are executed in
  order in the test realm.
- ECMA-402 is an explicit optional profile for this engine. Its result is never
  folded into ECMA-262 language conformance.
- Staging/proposal tests are not included in these five profiles. They will get
  a separate report after the relevant proposal/version policy is pinned.
