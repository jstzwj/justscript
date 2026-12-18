# M9 release checks

M9 covers iterators, generators, async functions, suspension and resumption
on x86-64 Linux with Rust 1.102.0-nightly. The [M9 report](reports/m9.json)
records the candidate source digest, Git HEAD, tool versions, build
settings and per-profile results. The reference is the M8 interpreter at
`e627143c00be7a78178103cba8249177676e5530`. The candidate working tree
is identified by `source_sha256`. The [M8](reports/m8.json),
[M7](reports/m7.json) and [M6](reports/m6.json) reports used the M5
interpreter. The [M5 report](reports/m5.json) compared against M4.

## Reproduce the checks

Run from the workspace root with the repository's Rust toolchain, Git, Bash,
Python 3 and the host linker. The quick check includes 87 linked comparisons
through `fib(10)` and needs no Test262 data. To include `fib(30)` without
running Test262, invoke `scripts/test-modes.py --fib30` separately.

```bash
scripts/check-release.py --quick
```

The full check also needs the M8 commit in the local Git history and a complete
Test262 checkout. To set up an empty checkout location and run it, use

```bash
git clone https://github.com/tc39/test262.git test262/test262
git -C test262/test262 checkout --detach "$(cat test262-revision.txt)"
scripts/check-release.py
```

Use `--test262 /path/to/test262` for an existing checkout. The script checks
the Git revision and local changes under `test` and `harness`. It builds the
reference in a temporary clone and runs the candidate in the working tree.
Each run gets a UTC directory under `target/acceptance` or the configured
`CARGO_TARGET_DIR/acceptance`. Keep its `report.json`, logs, per-variant JSON
and transition matrices together. On failure the command stops with a nonzero
exit status and retains the diagnostic logs. The checks do not tag or publish
packages.

## Execution coverage

| Check | Result |
| --- | --- |
| Default workspace | 1,422 passed, 0 failed, 1 ignored |
| All features | 1,490 passed, 0 failed, 1 ignored |
| CLI | Default, JIT, AOT and combined builds passed. Verified backend info, file evaluation, inline evaluation, REPL recovery and both IR examples. |
| JIT | The README example compiled `add` once and entered it twice. String addition used one VM slow path. The calling script entered native code once. |
| Linked AOT | The Rust host ran after the source file was removed. It returned 42 and preserved exception and budget diagnostics. |
| Three modes | 88 linked cases matched their expected completion or exception and the final global state in all three modes. |

The existing ignored test is `verify::disasm_probe::dump`.
The following additional optimized test run passed 38 JIT tests, eight
engine mode tests and the isolated worker protocol test.

```bash
cargo test --locked --release -p js-engine -p js-test262 --all-features \
  --test modes --test jit --test runtime_modes
```

[The linked driver](../scripts/test-modes.py) generates a distinct object
for each script and passes it to the Rust linker. The [mode tests](../crates/js-engine/tests/modes.rs)
run the same source in separate realms. Each supported JIT script must enter
native code exactly once with no whole-script fallback. The AOT host calls
`justscript_entry` through `Engine::run_linked_profiled`. The driver checks
native entry and property cache counts by function for both backends. A post-execution probe
reads the global counter in the same realm, even after an exception.

- The successful cases cover arithmetic, signed zero, NaN, overflow beyond
  i32, string conversion, a lone UTF-16 surrogate, BigInt, nullish coalescing,
  a short-circuited side effect and a loop.
- Mixing BigInt and Number throws `TypeError` at `case.js:2:1` after one
  increment. Reading an uninitialized lexical binding throws `ReferenceError`
  at the same position with the prior assignment intact. Both checks compare
  the full rendered stack across all three executions.
- Function cases exercise declaration hoisting, missing and extra arguments,
  default arguments, dynamic targets, loop calls, a named function expression,
  a builtin and mutual recursion. A separate script supplies an interpreted
  function which calls back into the compiled script. Its callback remains
  callable after the linked host returns.
- A nested `TypeError` at `case.js:2:8` preserves the frames `inner`, `middle`
  and `<main>` in all three modes. The two-file interpreter and JIT test keeps
  the exception frame in `math.js:2:9` and caller in `caller.js:2:1`.
- A call with spread arguments, a regular expression literal and a direct eval in catch
  produce whole-script fallback in JIT and explicit compile errors in AOT.
  The tests check `CallWithArgumentList`, `NewRegex` and `GetName` independently. See
  [opcode coverage](cranelift.md#opcode-coverage) and
  [module support](module-runtime.md#boundaries).

### Iterators and resumable functions

The [linked driver](../scripts/test-modes.py) adds 25 scripts. Each checks
the script result, final global state and per-body native entry counts.
Async scripts distinguish the synchronous completion from effects observed
after the job queue drains. Both native backends also compare per-body
property cache statistics.

| Test group | Observations |
| --- | --- |
| Iteration | `for...of` closed a custom iterator exactly once on break. A throwing close preserved the original body throw. Destructuring skipped an element and collected the rest. |
| Generator calls | Default arguments ran at creation. Invalid destructuring threw synchronously. Both scripts left the generator body entry count at zero. |
| Generator requests | `.next(value)`, `.throw()`, `.return()` across a yielding finally and delegated `yield*` returned the expected values. |
| Promise jobs | Await preserved captured cells, the order of effects, rejections and a return pending through an async finally. |
| Async iteration | Checks included wrapped sync iterators, rejection cleanup, asynchronous close, delegation and two outstanding async-generator requests. |
| Native resumption | Three visits to the same load after yields or awaits gave one IC miss, one fill and two hits per script. Each body entered once. |
| Escaping state | A later script forced GC and resumed an escaped generator or settled a pending Promise. Both reached 42 after the linked invocation had ended. |

The [JIT tests](../crates/js-engine/tests/jit.rs) distinguish cold and hot
instances of one generator and check the last successful step budget.
An unsupported instruction after a suspension forces fallback before any
body effects. [Engine tests](../crates/js-engine/tests/modes.rs) settle
independent awaits in reverse order across scripts and GC, and exercise a
queued async-generator request. [AOT tests](../crates/js-codegen/tests/aot.rs)
reject inconsistent function kinds and invalid generator entry PCs.

#### Suspension lifetime stress check

A local release CLI and the debug linked host ran the following script with
`JUSTSCRIPT_GC_AUDIT=strict` and `JUSTSCRIPT_GC_TRACE=1`. The JIT threshold
was one. All modes returned `7200060001` after one minor collection. JIT
and linked AOT each counted one script and one generator activation,
239,998 load hits, 119,999 store hits, three misses and three fills.

```js
function* stream(n) {
    let box = {x:1};
    try {
        for (let i=0; i<n; ++i) {
            yield box.x;
            box.x++;
        }
    } finally {
        closed++;
    }
}
var closed=0, sum=0;
for (let n of stream(120000)) sum+=n;
sum+closed
```

In each release CLI run the strict audit found two stack slots pointing
to one unmarked `ObjectData`. In debugger runs of the same release binary,
the reported address in each process already contained that object type
when `start_module_in_graph` began, before the first generator activation.
The linked run reported none. Strict mode leaves these objects unmarked.

Another check suspended an async function on an unsettled Promise, allocated
120,000 objects in the next REPL entry and resolved the Promise in a third.
Both interpreter and JIT runs crossed a minor collection and returned 42.
A debug host used `WeakRef` and explicit major collections in both modes.
An object remained reachable while a suspended generator or a pending
Promise reaction needed it. After completion it became unreachable. The
same was true after dropping the last resolver of an unsettled Promise.
The debug audit also reported stack-only candidates. The observations
establish the tested lifetimes but leave general GC root completeness open.

### Closures and exception handling

The [linked driver](../scripts/test-modes.py) includes 21 scripts from M8.
Each uses independently specified results, side effects and native entry
counts. A resumed body must keep its original count, even when a
`continue` targets PC zero. Both compiled backends also agree on the
per-function property cache counts.

| Check | Observation |
| --- | --- |
| Escape and reuse | A counter starting at 39 returned 40 and 42. After the host returned and the engine requested GC, the retained closure returned 43 in the same realm. |
| Capture identity | Siblings shared a mutable cell. Separate calls to the factory and separate loop iterations retained their own cells. Two nested arrows read the original parameter. |
| Binding rules | Catch parameters and lexical `this` survived escape. A premature read raised `ReferenceError` and a write to a captured constant raised `TypeError`. |
| Nested handlers | A return crossed a catch-only handler and ran the outer finally. Inner catches and normal nested finalizers preserved pending completions. Returns, throws and labeled breaks could override them. |
| Unwind across frames | An uncaught `TypeError` kept its original location at `case.js:2:1` through an intervening finally with a caught throw. The cleanup ran both increments. |
| Resume in generated code | Three throws in a loop reached both catch and finally. There were four IC load hits, four store hits and five misses in each native backend. |

The [mode tests](../crates/js-engine/tests/modes.rs) also check original
and replacement stack traces across two files and saved values across
generator suspension in the VM. [VM tests](../crates/js-vm/src/interp/native/tests.rs)
check each step budget up to successful completion of a protected return.
[Image tests](../crates/js-codegen/tests/aot.rs) reject corrupted capture
indices, handler targets, catch registers and abrupt jump destinations.
Objects from M7 require recompilation for [format 20](aot.md#runtime-contract).

#### Closure lifetime stress check

An M8 local check ran the script below with a 30,000,000-step budget,
`JUSTSCRIPT_GC_AUDIT=strict` and `JUSTSCRIPT_GC_TRACE=1`. The release CLI
used the interpreter and first-call JIT. The linked AOT host used a debug
build. Each returned 239999 after six minor collections. JIT and AOT both
reported native entries `[1, 1, 120000, 1, 1, 120000]` in function index
order. Half of the closures reached their call site via a throw and catch.

```js
function make(seed) {
    let box = {x:seed};
    return {
        write(v){ box = {x:v} },
        read(){ return box.x }
    };
}
function exercise(n) {
    let keep = make(0), events = 0;
    for (let i = 0; i < n; i++) {
        let f = () => i;
        try {
            if (i % 2) throw f;
            keep.write(f());
        } catch(g) {
            keep.write(g());
        } finally {
            events++;
        }
    }
    return keep.read() + events;
}
exercise(120000)
```

The strict audit reported stack-only candidates during JIT and AOT
collections. It leaves such candidates unmarked. In a separate instrumented
build, the AOT candidates were one binding cell and four function objects
allocated about 129,000 allocations earlier. The instrumented JIT run
reported an object from startup. The candidate count varied with the build.
The loop returned the expected value in each run. These observations do
not rule out a missing root or establish that all stack words were stale.

A separate debug-engine check used a cycle from an object to a closure
capturing it. With only the closure and a weak reference externally
reachable, both the interpreter and JIT read 42 after a major collection.
After clearing the closure in a separate script and collecting again,
`WeakRef.deref()` returned `undefined` in both modes.

### Objects, arrays and property caches

Eighteen linked scripts cover named and computed keys, two object layouts
at one read site, object spread, accessors, method receivers, deletion,
prototype lookup, symbols, dense elements, holes, length changes, array
push, strict writes, null receivers, an allocation loop, a branch inside
an object literal and an array of 2,048 object literals. The driver
asserts the following counts on **both** native backends.

| Case | Load hits | Store hits | Dense hits within those hits | Misses | Fills |
| --- | ---: | ---: | ---: | ---: | ---: |
| Named reads and writes | 1 | 1 | 0 | 3 | 3 |
| Dense reads and writes | 1 | 1 | 2 | 4 | 4 |
| Alternating layouts | 2 | 0 | 0 | 2 | 2 |
| Alternating computed keys | 2 | 0 | 0 | 2 | 2 |
| 2,000 iterations allocating an object and array | 3,998 | 0 | 1,999 | 2 | 2 |

[JIT tests](../crates/js-engine/tests/jit.rs) also check bounded feedback,
reuse across engine runs, proxy and getter reentry, frozen writes, a
replaced prototype method, references kept alive across GC and the exact
step boundary for hits and misses. See the
[guard and counter definitions](cranelift.md#property-inline-caches).

#### Large literals

While testing M7, both variants of the Test262
[`stability-2048-elements.js` case](https://github.com/tc39/test262/blob/64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1/test/built-ins/Array/prototype/sort/stability-2048-elements.js)
timed out in a parallel run. In isolated release workers the strict and
sloppy variants took 38.1 and 35.6 seconds. After grouping straight-line
[literal construction](cranelift.md#literal-construction), the same
workers took 56 and 59 milliseconds. Each run still recorded 14,910 native
entries and 27,782 property load hits. The timeout remains 60 seconds.
These timings include compilation. The regression tests check IR size,
branch behavior, the failing PC at each budget boundary and the returned
values across all three modes.

#### Local timing sample from M7

One x86-64 Linux run used a release CLI, first-call JIT compilation and
`--max-steps 50000000`. Each row reports median wall time in milliseconds
over seven fresh processes after one warmup, rotating the three runs.
Each process includes startup and compilation. The control build used a
temporary source copy with `host.try_property(s.pc)` bypassed in the ABI
helper so every probe followed the generic VM path. This is a local
experiment and is outside the release gate.

| Receiver | Interpreter | JIT with generic property operations | JIT with IC |
| --- | ---: | ---: | ---: |
| `{x:0}` | 169.48 | 248.80 | 218.45 |
| `{a:1,b:2,c:3,d:4,e:5,f:6,g:7,h:8,x:0}` | 169.86 | 247.13 | 211.45 |
| `[0]` | 122.89 | 189.16 | 187.74 |

```js
function run(o) {
  let s = 0;
  for (let i = 0; i < 500000; i++) {
    o.x = o.x + 1;
    s += o.x;
  }
  return s;
}
run({x:0});
```

The array case uses `o[0]` for all three accesses. All runs returned
125000250000. Each cached run recorded 999,998 load hits, 499,999 store
hits and three misses. The IC reduced the median JIT time for named accesses
by 12% and 14%. The array difference was smaller than the variation across
runs. The interpreter was fastest on all three workloads.

#### Additional GC check from M7

With `JUSTSCRIPT_GC_AUDIT=strict` and `JUSTSCRIPT_GC_TRACE=1`, a local
release JIT build and a debug linked AOT host each completed three minor
collections and returned 539997. Each recorded 359,998 IC store hits,
including 179,999 dense stores, and nine misses. On the JIT's first collection
the optional conservative stack audit flagged two stack words pointing at
the same `ObjectData` outside the exact roots. M6 and the M7 interpreter
showed the same pattern. Strict mode leaves those candidates unmarked.

An instrumented build recorded the address of the temporary `prototype`
created by [`JsFunction::new_with_length`](../crates/js-runtime/src/value/mod.rs)
and [removed](../crates/js-vm/src/builtins/helpers.rs) during installation of
[`Temporal.Now.timeZoneId`](../crates/js-vm/src/builtins/temporal.rs), before
the test script ran. In both JIT and interpreter runs the first collection's
stack-only candidate matched that address. The next two collections had no
such candidates. The evidence points to a stale stack word from builtin
initialization. The linked debug host reported no stack-only candidates.

```js
var keep = {obj:null}, a = [null, null];
for (let i = 0; i < 180000; i++) {
  let child = {x:i};
  let pair = [child, i];
  keep.obj = child;
  a[0] = pair;
}
keep.obj.x + a[0][0].x + a[0][1];
```

### Recursive calls

`scripts/test-modes.py --fib30` compiles this script into a linked object
and invokes the same source in the interpreter and JIT.

```js
function fib(n) {
  if (n < 2) return n;
  return fib(n - 1) + fib(n - 2);
}
fib(30);
```

| Input | Completion in all three modes | JIT entries for fib | AOT entries for fib |
| --- | ---: | ---: | ---: |
| `fib(10)` | 55 | 177 | 177 |
| `fib(30)` | 832040 | 2,692,537 | 2,692,537 |

The JIT threshold is 1. Both the script and `fib` compile once. The
comparison allows 100,000,000 steps per run and builds the `fib(30)` host
in release mode. The normal 10,000,000-step default remains in place.
[The call path](cranelift.md#ordinary-calls-and-recursion) uses VM dispatch
between native bodies. These counts establish execution coverage. They
do not measure speed.

### Error categories

`Engine::run` returns `Result` and `Engine::execute` wraps the same failures in
`ExecutionOutcome::Failed`. A syntax error is `Compile`, an uncaught JS error
is `Exception`, and step exhaustion is `Fault`. A host resolution failure
is `Module` at the loader boundary. Selecting AOT for a value-returning API
produces a fault. Use the [object API](aot.md#rust-api) for compilation.

## Test262 regression results

The [fixed revision](../test262-revision.txt) is
`64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1`. The table shows M9 results.
The interpreter and JIT agreed on every runtime status. The two front-end
profiles use the parser and early error checker.

| Profile and phase | Variants | Pass | Fail | Incomplete | Skip |
| --- | ---: | ---: | ---: | ---: | ---: |
| Language front-end | 44,475 | 44,475 | 0 | 0 | 0 |
| Language runtime | 44,475 | 36,122 | 0 | 0 | 8,353 |
| Built-ins runtime | 47,031 | 46,068 | 157 | 10 | 796 |
| Annex B front-end | 1,377 | 1,377 | 0 | 0 | 0 |
| Annex B runtime | 1,377 | 761 | 516 | 0 | 100 |
| Intl402 runtime | 6,682 | 3,334 | 2,998 | 0 | 350 |

[The comparison](../scripts/diff-profile.py) keys each row by normalized
path and variant. Of 99,565 runtime variants, 99,563 matched the M8
baseline and two switched from fail to pass in both modes. Both front-end
profiles retained the baseline statuses. The release gate rejects any pass becoming a failure,
incomplete or skip, any lost or duplicated row, wrong revision, wrong
backend or missing profile coverage. This check measures regressions in the
[five separate profiles](test262-conformance.md).

M9 fixed the strict and sloppy variants of
[`ticks-with-sync-iter-resolved-promise-and-constructor-lookup.js`](https://github.com/tc39/test262/blob/64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1/test/language/statements/for-await-of/ticks-with-sync-iter-resolved-promise-and-constructor-lookup.js).
The sync iterator adapter now attaches both handlers in one
`PerformPromiseThen` operation. The extra microtask previously allowed a
third tick to run before the first loop iteration. In a separate run of
`test/language/statements/for-await-of` each mode passed all 2,253
executed variants, with 178 skipped.

All ten incomplete built-in variants report an invalid named capture group
in RegExp compilation. The largest built-in failure groups are Symbol (42)
and TypedArrayConstructors (26). Annex B accounts for 426 language and 90
built-in failures in its own profile. The largest Intl402 failure groups are
Temporal (764), DateTimeFormat (454) and NumberFormat (408).

### Observed JIT activity

| Runtime profile | Executed variants | Variants entering native code | Native entries | Interpreted calls | Numeric slow paths |
| --- | ---: | ---: | ---: | ---: | ---: |
| Language | 36,122 | 21,975 | 30,668 | 171,852 | 36,818 |
| Built-ins | 46,235 | 44,126 | 7,047,872 | 563,314 | 30,400,948 |
| Annex B | 1,277 | 1,053 | 31,447 | 3,172 | 71,554 |
| Intl402 | 6,332 | 6,240 | 106,746 | 51,712 | 1,324,812 |
| Total | 89,966 | 73,394 | 7,216,733 | 790,050 | 31,834,132 |

With the default threshold of 16, 73,394 of the 89,966 executed
variants entered native code at least once, up from 67,949 in M8.
Counts include harness scripts. One variant can run both interpreted
and compiled code. AOT coverage is measured separately by the linked
scripts. The full Test262 harness also uses modules and operations
outside the AOT subset.

### Property probes in Test262

| Runtime profile | Variants with a hit | Load hits | Store hits | Dense hits | Misses | Fills |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Language | 161 | 3,534 | 8 | 3,176 | 190,911 | 5,736 |
| Built-ins | 936 | 6,169,133 | 55,190 | 5,259,479 | 28,096,896 | 14,290 |
| Annex B | 6 | 190 | 0 | 0 | 200,517 | 94 |
| Intl402 | 754 | 113,780 | 0 | 4,902 | 2,014,538 | 2,102 |
| Total | 1,857 | 6,286,637 | 55,198 | 5,267,557 | 30,502,862 | 22,222 |

The combined hit count was 6,341,835 (17.2% of probes).
Dense hits are included in load and store totals. Cold sites, accessors
and inherited properties can all contribute misses.
