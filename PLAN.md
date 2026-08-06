# JustScript: spec-complete destructuring runtime

## Mission

Replace the current partial destructuring implementation with one shared,
specification-driven runtime model for binding initialization and assignment.
The immediate target is the 6,900 failing Test262 `test/language/**/dstr/**`
variants in the pinned `language-runtime` profile.

This plan is intended for Claude Code + GLM5.2. The coordinator should launch
three subagents after completing the short interface-freeze phase below.
Subagents share one worktree, so file ownership is mandatory.

Do not optimize for a directory-specific pass count. Implement the ECMA-262
algorithms once and route every syntactic context through them.

## Starting point

Start from commit:

```text
9327476 feat: eliminate the remaining language-runtime incomplete outcomes
```

The worktree should be clean before implementation begins. Do not reset,
checkout, revert, or discard changes that appear after agents start; those
changes belong to another agent unless ownership has explicitly transferred.

Pinned Test262 revision:

```text
64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1
```

Current `language-runtime` baseline:

| Outcome | Count |
|---|---:|
| PASS | 16,966 |
| FAIL | 14,960 |
| INCOMPLETE | 0 |
| SKIP | 12,549 |
| Executed | 31,926 |

Current destructuring failure set:

| Surface | Failing variants |
|---|---:|
| all paths containing `/dstr/` | 6,900 |
| synchronous `Test262Error` | 5,136 |
| synchronous `TypeError` | 612 |
| async `$DONE(Test262Error)` | 1,152 |

Directory distribution:

| Directory | Failing variants |
|---|---:|
| `statements/class/dstr` | 1,760 |
| `expressions/class/dstr` | 1,760 |
| `expressions/object/dstr` | 580 |
| `statements/for-of/dstr` | 460 |
| `expressions/async-generator/dstr` | 408 |
| `statements/for/dstr` | 270 |
| generator expression/statement dstr | 408 |
| `expressions/assignment/dstr` | 190 |
| ordinary/arrow function dstr | 516 |
| async-generator statement dstr | 204 |
| variable/let/const/try dstr | 344 |

Preserve the current report before overwriting it:

```bash
cp target/test262-results/language-runtime/runtime.json \
  target/test262-results/language-runtime/runtime.pre-destructuring.json

jq -r '.results[] |
  select(.outcome.status == "fail" and (.path | contains("/dstr/"))) |
  [.path, .variant, .outcome.reason] | @tsv' \
  target/test262-results/language-runtime/runtime.pre-destructuring.json \
  > /tmp/justscript-dstr-original.tsv

test "$(wc -l < /tmp/justscript-dstr-original.tsv)" -eq 6900
```

The file in `/tmp` is the immutable replay set for this task. A new full run
may move unrelated tests, but acceptance is evaluated against these exact
6,900 variants.

## Why the current design fails

The relevant partial implementations are in:

- `crates/js-bytecode/src/compiler.rs:2279` (`bind_pattern`)
- `crates/js-bytecode/src/compiler.rs:2561` (`assign_pattern`)
- `crates/js-bytecode/src/compiler.rs:2641` (`bind_array_rest`)
- `crates/js-vm/src/interp.rs:1064` (`GetIterator` / `IterNext`)
- `crates/js-runtime/src/value.rs:362` (`IteratorRecord`)

Known architectural defects:

1. Binding patterns index array-like objects instead of using the iterator
   protocol. This bypasses generators, custom iterators, overridden
   `Array.prototype[Symbol.iterator]`, iterator getters, and abrupt completions.
2. Binding and assignment patterns use separate lowering functions, so fixes
   do not propagate uniformly to parameters, declarations, catch, loops,
   methods, generators, and assignment expressions.
3. Array rest currently produces an empty array instead of consuming the
   remaining iterator values.
4. Object rest currently binds/copies the entire source and does not exclude
   previously selected keys.
5. `IterNext` does not fully implement IteratorStep/IteratorComplete/
   IteratorValue and does not consistently update `IteratorRecord.[[Done]]`.
6. Abrupt completion and IteratorClose precedence are incomplete.
7. The array/string intrinsic fast path is selected by value shape before
   observing `@@iterator`; therefore user overrides are invisible.
8. Assignment leaves, binding leaves, default initializers, anonymous function
   name inference, computed keys, member References, and rest targets do not
   share one evaluation-order model.
9. Object rest lacks the full OwnPropertyKeys/GetOwnProperty/enumerability/Get/
   CreateDataProperty pipeline, including Symbol keys and Proxy behavior.

Do not patch these one test template at a time.

## Specification authority

Use the current ECMA-262 algorithms at <https://tc39.es/ecma262/> as the design
authority. At minimum map the implementation to:

- BindingInitialization and InitializeBoundName
- IteratorBindingInitialization
- DestructuringAssignmentEvaluation
- IteratorDestructuringAssignmentEvaluation
- KeyedDestructuringAssignmentEvaluation
- GetIterator / GetIteratorFromMethod
- IteratorNext / IteratorComplete / IteratorValue / IteratorStep
- IteratorClose and IfAbruptCloseIterator
- IteratorToList
- RequireObjectCoercible and ToPropertyKey
- CopyDataProperties
- CreateDataProperty
- FunctionDeclarationInstantiation
- ForIn/OfHeadEvaluation and ForIn/OfBodyEvaluation
- NamedEvaluation for anonymous default initializers

Key semantic constraints:

- Array patterns always consume an Iterator Record. Array indexing is not an
  acceptable shortcut.
- Elisions perform IteratorStep but do not perform IteratorValue.
- A missing/exhausted element initializes to `undefined` without calling
  `next` again after `[[Done]]` becomes true.
- A default initializer runs only when the extracted value is `undefined`.
- Anonymous function/class/arrow/generator defaults receive the inferred
  binding name where NamedEvaluation is required.
- Array rest consumes the iterator to completion and creates a fresh Array in
  the current realm.
- Normal completion of a non-exhausted array pattern closes the iterator.
- Abrupt completion closes the iterator when required, with the exact
  completion precedence defined by IteratorClose. In particular, an existing
  throw is not replaced by an error from `return`.
- Iterator `next`, `done`, `value`, and `return` accesses must use ordinary
  property semantics, including accessors and Proxy traps.
- Iterator results and `return()` results must be objects where required.
- Object patterns reject `null` and `undefined` before property access.
- Computed property keys are evaluated once, converted with ToPropertyKey once,
  and added to the rest exclusion list even when repeated.
- Object rest copies only enumerable own properties not in the exclusion list;
  it includes Symbol keys and observes OwnPropertyKeys/GetOwnProperty/Get in
  specification order.
- Assignment patterns evaluate and retain the target Reference at the point
  required by the grammar, then PutValue after obtaining/defaulting the value.
- Binding initialization uses the already-created binding cell and preserves
  TDZ/immutability rules; assignment uses PutValue and strict reference rules.
- Loop exits (`break`, `continue` to an outer loop, `return`, `throw`) close the
  active iterator exactly when the specification requires it.

Test262 execution rules remain authoritative: each test uses a fresh realm,
and async failure through `$DONE(error)` must remain a real FAIL rather than
being reclassified or swallowed.

## Target architecture

### 1. One compiler pattern walker

Replace the independent `bind_pattern` and `assign_pattern` recursion with one
structural walker and an explicit mode, for example:

```rust
enum PatternMode {
    InitializeBinding,
    PutValue,
}

struct PatternContext {
    mode: PatternMode,
    // Environment/reference details already represented by compiler scopes.
}
```

The exact names are flexible. The invariant is not: arrays, objects, defaults,
rest, and nested patterns must have one recursive implementation. Only leaf
storage differs between binding initialization and assignment.

All of these call sites must use it:

- formal parameters for ordinary, arrow, async, generator, async-generator,
  object methods, class methods, private methods, getters/setters and
  constructors;
- `var`, `let`, and `const` declarations;
- catch parameters;
- assignment expressions;
- classic `for` initializers;
- `for-in`/`for-of` loop heads;
- generator and async-generator method parameters.

Do not duplicate a class-method-specific or async-specific pattern walker.

### 2. Persistent IteratorRecord semantics in the VM

Keep a single runtime `IteratorRecord` representation shared with `yield*`,
but make its operations explicit and correct. The VM API/opcodes must support:

- obtaining a sync iterator after observable `@@iterator` lookup;
- stepping and updating `[[Done]]`;
- extracting `done` and `value` through checked property access;
- collecting the remainder into a realm Array;
- closing with a supplied normal/throw completion;
- preventing any further `next` calls once done;
- preserving iterator state across nested calls and exception unwinding.

The implementation may add opcodes such as iterator-step-value,
iterator-to-array, and iterator-close, or may use a compact internal helper
contract. Do not encode the algorithm as long ad hoc compiler sequences that
manually fetch `"done"`/`"value"` in multiple places.

Remove the unconditional array/string shape fast path. A fast path is allowed
only after proving the resolved iterator method is the realm intrinsic; the
first implementation should prefer correctness and use the ordinary method
lookup.

### 3. Object rest as a runtime operation

Provide one VM/runtime helper for CopyDataProperties with an explicit exclusion
list of already evaluated Property Keys. It must not be a compiler loop over a
Rust `HashMap`.

The operation must:

1. create a fresh ordinary object with the current realm's Object prototype;
2. obtain own string and Symbol keys using the source's ordinary/exotic
   internal behavior;
3. compare keys against exclusions with SameValue semantics;
4. fetch the current own descriptor and test `[[Enumerable]]`;
5. perform Get, invoking accessors/Proxy traps;
6. create a data property on the target;
7. preserve abrupt completion.

Refactor the existing object-spread `CopyDataProperties` opcode to call the
same helper with an empty exclusion list. Object spread and object rest must
not diverge semantically.

### 4. Completion and IteratorClose integration

Do not model close behavior with a boolean emitted only on the happy path.
IteratorClose must participate in exception and control-flow unwinding.

Use the engine's existing handler/completion machinery where possible. Add a
small iterator-cleanup stack to `CallFrame` only if normal bytecode handlers
cannot express all of:

- initializer/property getter throws;
- target Reference evaluation throws;
- PutValue throws;
- `break`, outer `continue`, and `return` from a loop body;
- iterator `return` getter/call throws;
- original throw completion precedence.

Any new frame state must also be preserved in generator/async continuation
snapshots. Add verifier invariants for every new opcode and frame index.

## Mandatory execution order

### Phase 0: coordinator freezes interfaces

The coordinator performs this phase alone before launching implementation
agents.

1. Confirm HEAD is `9327476` or a direct descendant and the worktree is clean.
2. Preserve the baseline and generate `/tmp/justscript-dstr-original.tsv`.
3. Read the specification algorithms listed above.
4. Write a short internal contract for the required bytecode stack effects and
   runtime helper signatures.
5. Add opcode enum/operand metadata and empty VM/compiler match arms only if
   needed to freeze names and stack contracts. The workspace must compile at
   the end of this phase.
6. Commit nothing. Tell all agents the exact frozen interfaces before they
   edit files.

After Phase 0, launch the following three subagents concurrently.

## Parallel agents

### Agent A: IteratorRecord VM and completion semantics

Exclusive ownership:

- `crates/js-vm/src/interp.rs`
- `crates/js-runtime/src/value.rs`
- `crates/js-vm/src/frame.rs`, if cleanup state is required
- VM-focused tests that do not overlap Agent C's files

Read-only dependencies:

- `crates/js-bytecode/src/opcode.rs`
- `crates/js-bytecode/src/compiler.rs`
- `crates/js-vm/src/builtins.rs`

Tasks:

1. Implement the frozen iterator opcode/helper contract.
2. Make `IteratorRecord.done` authoritative and update it on exhaustion and the
   specified abrupt paths.
3. Implement checked IteratorNext/IteratorComplete/IteratorValue behavior.
4. Implement iterator-to-realm-array for rest.
5. Implement IteratorClose with exact completion precedence and callable/
   object validation for `return`.
6. Remove or guard the array/string shortcut so observable `@@iterator`
   overrides work.
7. Integrate iterator cleanup with throw/return/break/continue and generator
   frame snapshots as required by the frozen contract.
8. Reuse these primitives from `yield*` where doing so removes duplicated
   behavior without destabilizing already passing yield-star tests.

Required VM tests:

- custom iterator next-call count and done stickiness;
- non-object iterator and non-object iterator result;
- throwing `next`, `done`, and `value` getters;
- `return` absent, null, non-callable, throwing getter, throwing call, and
  non-object result;
- original throw wins over an IteratorClose failure where specified;
- normal early completion invokes `return` exactly once;
- iterator-to-array preserves values and realm Array prototype;
- overridden array iterator is observed;
- generator/async continuation preserves active iterator cleanup state.

Agent A must not edit compiler lowering or builtins/object helper files.

### Agent B: unified compiler pattern lowering

Exclusive ownership:

- `crates/js-bytecode/src/compiler.rs`
- `crates/js-bytecode/src/local.rs`, only if binding allocation changes
- `crates/js-bytecode/tests/destructuring.rs` and other bytecode-only tests

Read-only dependencies:

- frozen opcodes and their stack contracts
- VM implementation owned by Agent A
- object-rest helper contract owned by Agent C

Tasks:

1. Replace `bind_pattern`, `assign_pattern`, and `bind_array_rest` with one
   recursive pattern walker plus mode-specific leaf storage.
2. Route every call site listed in Target Architecture through the shared
   walker.
3. Emit Iterator Record operations for every array pattern, including nested
   patterns, holes, exhausted iterators and rest.
4. Emit one close scope for array patterns and for-of bodies; do not emit close
   only on the normal path.
5. Preserve evaluation order for computed keys, target References, property
   reads, default initializers and PutValue.
6. Apply NamedEvaluation for anonymous default initializers.
7. Build and pass the evaluated exclusion-key list to object-rest runtime
   lowering.
8. Preserve duplicate sloppy parameter slot behavior fixed in commit
   `9327476`; do not regress `param_count <= slot_count`.
9. Keep bytecode verification strict and add operand/stack tests for all new
   pattern shapes.

Required compiler/runtime-facing tests:

- binding and assignment forms for empty, elision, nested and rest arrays;
- defaults skipped/run exactly once;
- member/private/super assignment targets evaluated once in correct order;
- computed object keys evaluated once and excluded from rest;
- function, arrow, generator, async-generator, object method, class method,
  constructor, setter, catch and declaration entry paths use the same lowering;
- invalid/nullish object pattern throws instead of silently binding undefined;
- no placeholder empty rest result remains in compiler output.

Agent B must not edit VM dispatch, runtime object representation, or builtins.

### Agent C: CopyDataProperties and object-rest semantics

Exclusive ownership:

- `crates/js-vm/src/builtins.rs`
- `crates/js-runtime/src/object/mod.rs`
- `crates/js-runtime/src/object/property.rs`
- `crates/js-engine/tests/destructuring.rs` (new integration suite)

Read-only dependencies:

- `crates/js-vm/src/interp.rs`
- compiler lowering and frozen opcode/helper API

Tasks:

1. Implement the shared CopyDataProperties helper with an explicit exclusion
   list.
2. Make existing object spread call the same helper with no exclusions.
3. Support own enumerable string and Symbol keys, accessors, descriptors and
   Proxy-visible operations in specification order.
4. Ensure the target is a fresh current-realm ordinary object and copied
   properties are normal data properties.
5. Ensure repeated/computed exclusion keys behave by property-key identity,
   not source spelling.
6. Add an integration test matrix covering object binding rest, object
   assignment rest, object spread parity, symbols, accessors, Proxy traps,
   non-enumerable properties, duplicate/computed keys and abrupt completion.
7. Add cross-realm prototype assertions for rest objects.

Agent C must not edit compiler.rs, opcode.rs, or interp.rs. If the frozen helper
contract proves insufficient, stop and report the exact signature change to
the coordinator; do not edit another agent's files.

## Coordinator integration phase

Stop all agents before editing their files. Then:

1. Review every diff against the specification algorithms, not just tests.
2. Resolve API mismatches centrally; do not retain duplicate iterator or
   CopyDataProperties implementations to avoid a merge conflict.
3. Search for and remove all placeholder behavior:

   ```bash
   rg -n 'bind_array_rest|copy whole object|typed empty result|no iterator-to-list|not yet wired' \
     crates/js-bytecode crates/js-vm
   ```

4. Search all pattern call sites and verify they use the shared walker.
5. Add any missing verifier stack/operand checks.
6. Run formatting and focused crate tests.
7. Build `js-test262` once, then replay the original 6,900 variants.
8. Cluster remaining failures. Do not start broad unrelated async or built-in
   work in this task, but do fix async/generator plumbing when the failing test
   is executing the shared destructuring algorithm incorrectly.
9. Run the full language-runtime profile and compare every transition.
10. Update `docs/test262-conformance.md` with exact counts and residual roots.

## Focused test commands

```bash
cargo fmt --all
cargo check --workspace --all-targets

cargo test -p js-runtime
cargo test -p js-bytecode
cargo test -p js-vm
cargo test -p js-engine --test milestone2
cargo test -p js-engine --test modules
cargo test -p js-engine --test destructuring
cargo test -p js-test262

cargo build -p js-test262
```

Replay one variant:

```bash
target/debug/js-test262 execute-one \
  /data2/wangjun/github/justscript/test262/test262 \
  test/language/expressions/arrow-function/dstr/ary-ptrn-elision.js \
  sloppy
```

Replay the immutable original set in fresh processes:

```bash
while IFS=$'\t' read -r abs_path variant old_reason; do
  rel_path=${abs_path#*/test262/test262/}
  target/debug/js-test262 execute-one \
    /data2/wangjun/github/justscript/test262/test262 \
    "$rel_path" "$variant"
done < /tmp/justscript-dstr-original.tsv
```

The replay script must count PASS/FAIL/INCOMPLETE and retain per-variant output.
Do not accept a sample from each directory as evidence for the full set.

Full regression:

```bash
cargo test --workspace

scripts/test262-matrix.sh language-runtime \
  test262/test262 target/test262-results

git diff --check
git status --short
```

## Required repository regressions

At minimum, repository-owned tests must pin:

### Iterator acquisition and stepping

- overridden `Array.prototype[Symbol.iterator]` is observed;
- custom iterable getter/method/next call counts and receiver values;
- iterator method, iterator object and iterator result validation;
- `done` and `value` accessor order and abrupt completion;
- no `next` call after done;
- elision steps without reading value.

### Array patterns

- empty pattern closes a non-exhausted iterator;
- nested patterns consume in correct order;
- exhausted elements receive undefined;
- array rest consumes all remaining values into a current-realm array;
- defaults run only for undefined and receive inferred function/class names;
- initializer, target and PutValue throws close the iterator correctly;
- return getter/call validation and error precedence;
- assignment expression preserves the RHS completion value.

### Object patterns/rest

- null/undefined source throws TypeError;
- computed key conversion/evaluation occurs once;
- string and Symbol exclusions;
- duplicate exclusion keys;
- non-enumerable and inherited properties are not copied;
- getters and Proxy traps run in specification order;
- copied properties are ordinary writable/enumerable/configurable data
  properties;
- object spread and object rest share CopyDataProperties semantics;
- fresh result object has the current realm's Object prototype.

### Context matrix

- ordinary/arrow function parameters;
- generator and async-generator parameters;
- object and class methods, static/private methods, constructors, accessors;
- `var`/`let`/`const` declarations;
- catch bindings;
- destructuring assignments including member/private/super targets;
- classic `for` and `for-of` heads;
- break/continue/return/throw iterator closing.

## Acceptance gates

All gates are mandatory unless a residual limitation is proven to be outside
destructuring and explicitly accepted by the reviewer.

1. `cargo fmt --all`, `cargo check --workspace --all-targets`,
   `cargo test --workspace`, and `git diff --check` pass.
2. Global `language-runtime` remains `INCOMPLETE = 0`.
3. No previously passing variant may regress, except a pre-existing flaky test
   demonstrated by repeated fresh-process runs and documented separately.
4. The immutable original set is replayed in full.
5. Target result: `6900 PASS / 0 FAIL / 0 INCOMPLETE` for the original set.
6. If an original async variant still fails, the handoff must prove that its
   destructuring assertions and iterator side effects are correct and identify
   the independent Promise/async continuation failure. Do not classify it as
   done merely because it is async.
7. There is one shared recursive pattern lowering implementation; no separate
   array-index binding shortcut remains.
8. No rest placeholder remains; array and object rest contain the required
   values.
9. IteratorClose is tested on normal and abrupt exits with exact error
   precedence.
10. Object spread and object rest use one CopyDataProperties implementation.
11. The bytecode verifier remains enabled and strict.
12. Do not add filename/path-specific conditions, harness exceptions, new
    skips, or taxonomy changes to manufacture a pass.

## Non-goals for this batch

Do not expand into these unrelated clusters unless required to execute an
original destructuring variant correctly:

- the remaining broad `for-await-of` cluster outside `/dstr/`;
- general dynamic-import host semantics;
- complete built-ins-runtime conformance;
- Annex B or Intl402;
- JIT/AOT execution;
- general GC/WeakRef/agent work.

The next planned batch after this one is async iteration:
`for-await-of`, AsyncFromSyncIterator, async generator continuations and
AsyncIteratorClose.

## Git and worktree rules

- Do not commit. The reviewer will inspect and commit after acceptance.
- Do not run `git reset`, `git checkout --`, `git restore`, or broad cleanup.
- Do not overwrite another agent's files.
- Do not edit the pinned Test262 checkout.
- Generated reports under `target/` are evidence, not source files.
- Preserve unrelated user changes if any appear.
- Keep changes scoped to the files and semantics in this plan.

## Final handoff report

The coordinator must provide:

1. exact files changed by each agent and confirmation that ownership was
   respected;
2. design summary mapping bytecode/runtime operations to the ECMA-262
   algorithms;
3. focused repository test results;
4. exact replay totals for all original 6,900 variants, plus the path/reason of
   every non-PASS outcome;
5. full language-runtime counts and a transition matrix against
   `runtime.pre-destructuring.json`;
6. explanation and repeated-run evidence for any pass-to-fail movement;
7. remaining language-runtime failures grouped by semantic root cause;
8. `cargo test --workspace`, `cargo check --workspace --all-targets`,
   `cargo fmt --all`, and `git diff --check` results;
9. any deliberate limitation, with a specification-level explanation;
10. confirmation that no commits, resets, reverts, skips, path-specific hacks,
    or Test262 checkout edits were made.
