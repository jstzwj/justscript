# Release checks

## M37 coverage

The [M37 report](reports/m37.json) records the x86-64 Linux run, including
the source digest for this working tree, compiler versions and counts for
each profile. The M32 reference and the candidate ran the same upstream
checkout. The candidate used the upstream JavaScript assertion library.
The [performance report](execution-performance.md) covers a separate run.

| Workspace check | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Default features | 1,550 | 0 | 0 |
| All features | 1,730 | 0 | 0 |

Both invocations include the normally ignored disassembly probe with an
explicit input. The standalone mode check linked 232 separate programs
and compared completion or exception and observable state, including the
recursive `fib(30)` case. The [budget checks](execution-performance.md#what-changed)
compare 17,656 step limits on 45 scripts against M36.

| Upstream tree | Front-end passes | Parse negatives already checked | Runtime passes per backend |
| --- | ---: | ---: | ---: |
| Language | 44,478 | 8,252 | 36,226 |
| Built-ins | 47,031 | 384 | 46,647 |
| Annex B | 1,377 | 12 | 1,365 |
| ECMA-402 | 6,682 | 0 | 6,682 |
| Total | 99,568 | 8,648 | 90,920 |

The runtime columns apply independently to the interpreter, JIT and linked
AOT. The gate compares outcomes by path and variant. On the fixes revision
it rejects any failure, incomplete result or skip other than a parse negative.
For each native backend, 90,880 variants entered the requested root body.
Another 34 must fail resolution, two must fail global declaration
instantiation and four must fail evaluating dependencies. The gate checks
those errors and also rejects an unexpected root entry. VM helpers,
dynamically compiled code and nested calls can still execute in the VM.

On the [historical pin](../test262-revision.txt), the same build passed
99,565 front-end variants and 90,913 of 90,917 runtime variants in each
mode. Two upstream files account for four failing runtime variants. The
[Promise test](https://github.com/tc39/test262/blob/f2d1435644797268dca1f7988cad5a4e89ccd8d2/test/built-ins/Promise/allSettledKeyed/result-property-descriptors.js)
now saves property values before the configurability assertion deletes them.
The [TypedArray test](https://github.com/tc39/test262/blob/f2d1435644797268dca1f7988cad5a4e89ccd8d2/test/built-ins/TypedArray/prototype/slice/speciesctor-return-same-buffer-with-offset.js)
now excludes immutable buffers for a test that writes through the same buffer.
The newer checkout also includes three more language variants. Both checkouts
are unmodified. Compare versions of the engine on one checkout at a time.

### Additional checks

The [additional report](reports/m37-additional.json) keeps the original
pin results and the two other upstream test trees separate from the
release matrix. The following results use the fixes revision. The outcome
for every path and variant agrees across all three backends.

| Tree | Passed | Failed | Incomplete | Parse negatives |
| --- | ---: | ---: | ---: | ---: |
| `test/harness` | 232 | 0 | 0 | 0 |
| `test/staging` | 2,737 | 33 | 4 | 7 |

The 37 non-passing executions span 27 experimental files. The incomplete
ones involve class auto-accessors, generator syntax and a recursion limit.
Some expect implementation-specific behavior. In particular, the staging
expectation for the Annex B block function named `arguments` conflicts
with the main Annex B test. Keep both results visible. Reproduce these
checks against the same clean checkout with

```bash
cargo build --release --locked -p js-test262 --features jit,aot
for mode in interpret jit aot
do
  for tree in harness staging
  do
    target/release/js-test262 execute test262/test262 --dir "test/$tree" \
      --mode "$mode" --jobs 10 --json "target/$tree-$mode.json"
  done
done
```

### Coverage limits

The results describe this revision and platform. They cannot establish
complete ECMAScript or locale coverage. The ECMA-402 implementation uses
ICU4X and checked-in data generated from CLDR 48.1.0. We regenerated the
four data files and Unicode license with the
[generator](../scripts/generate-intl-data.py) and compared the bytes.
Date-time rendering uses the time-zone provider's offset for the requested
instant. Choosing a standard or daylight display name uses a comparison
with the offset 182 days away. That heuristic can give the wrong label
in regions with unusual or historical transitions.

## Earlier release reports

The [M36 report](reports/m36.json) covers x86-64 Linux. It records the source
digest, Git HEAD, compiler versions, build settings and per-profile results.
The reference is the [M32 interpreter](reports/m32.json) at
`59539979671a6726d74fc2a7e9467a3d038b408c`. [M33](reports/m33.json),
[M34](reports/m34.json) and [M35](reports/m35.json) used the same
reference. Source digests distinguish the four working trees. The
[performance comparison](jit-arrays.md) uses archived M34 and M35 binaries.
M32, [M31](reports/m31.json) and
[M30](reports/m30.json) used [M29](reports/m29.json) for comparison.
M29 used [M28](reports/m28.json), which
used [M19](reports/m19.json).
The M19 and [M18](reports/m18.json)
checks used M17 as their reference. Earlier [M17](reports/m17.json),
[M16](reports/m16.json) and [M15](reports/m15.json) checks used
the [M10 interpreter](reports/m10.json).
The [M9 report](reports/m9.json) used M8.
The [M8](reports/m8.json),
[M7](reports/m7.json) and [M6](reports/m6.json) reports used the M5
interpreter. The [M5 report](reports/m5.json) compared against M4.

## Reproduce the checks

Run from the workspace root with the repository's Rust toolchain, Git, Bash,
Python 3 and the host linker. The quick check includes linked comparisons
through `fib(10)` and needs no Test262 data. To include `fib(30)` without
running Test262, invoke `scripts/test-modes.py --fib30` separately.

```bash
scripts/check-release.py --quick
```

The full check also needs the M32 commit in the local Git history and a complete
Test262 checkout. To reproduce the full M37 matrix on Linux with `ld.lld`,
use an empty checkout location and run

```bash
git clone https://github.com/tc39/test262.git test262/test262
git -C test262/test262 checkout --detach "$(cat scripts/test262-fixes-revision.txt)"
scripts/check-release.py --parallel --aot-test262
```

Use `--test262 /path/to/test262` for an existing checkout. The AOT matrix
uses Linux file descriptors under `/proc/self/fd` to load freshly linked
ELF images. Omit `--aot-test262` to keep only standalone AOT comparisons.
Omit `--parallel` to run the candidate matrices sequentially and reduce
peak memory and disk use. The [benchmark driver tests](../scripts/test-bench-regressions.py)
run in both quick and full checks. Run [latency checks](performance-regressions.md)
separately on an idle CPU to avoid competition with the builds.

The script checks
the Git revision and local changes under `test` and `harness`. It builds the
reference in a temporary clone and runs the candidate in the working tree.
Each run gets a UTC directory under `target/acceptance` or the configured
`CARGO_TARGET_DIR/acceptance`. Keep its `report.json`, logs, per-variant JSON
and transition matrices together. On failure the command stops with a nonzero
exit status and retains the diagnostic logs. The checks do not tag or publish
packages.

## M36 execution coverage

| Check | Result |
| --- | --- |
| Default workspace | 1,437 passed, 0 failed, 1 ignored |
| All features | 1,606 passed, 0 failed, 1 ignored |
| CLI | Default, JIT, AOT and combined builds passed. Verified backend info, file evaluation, inline evaluation, REPL recovery and both IR examples. |
| JIT | The README example compiled `add` once and entered it twice. String addition used one VM slow path. The calling script entered native code once. Default-threshold checks exercised OSR, a [guarded array loop](jit-regions.md), a [second-tier branching loop](jit-traces.md), [optimized method calls](jit-values.md) with shape hits, frame elision and nested calls completed inside the native caller, [argument forwarding](jit-hot-paths.md) through a constructor, [inherited method lookup and two-target inlining](jit-object-access.md), [two array writes in a countdown loop](jit-arrays.md), and numeric deoptimization. Classic scripts report stage timings on stderr. |
| Linked AOT | The Rust host ran after the source file was removed. It returned 42 and preserved exception and budget diagnostics. |
| Three modes | 202 linked cases matched their expected completion or exception and the final global state in all three modes. |

The existing ignored test is `verify::disasm_probe::dump`.
[The linked driver](../scripts/test-modes.py) generates a distinct object
for each script and passes it to the Rust linker. The [mode tests](../crates/js-engine/tests/modes.rs)
run the same source in separate realms. Each supported JIT script must enter
native code exactly once with no whole-script fallback. The AOT host calls
`justscript_entry` through `Engine::run_linked_profiled`. The driver checks
compiled activations (physical entries plus inlined calls), property and
call-site cache activity and the optimization counters on both backends. A post-execution probe
reads the global counter in the same realm, even after an exception.

- The successful cases cover arithmetic, signed zero, NaN, overflow beyond
  i32, string conversion, a lone UTF-16 surrogate, BigInt, nullish coalescing,
  a short-circuited side effect and a loop. The numeric update case checks
  increment and decrement at both i32 limits, BigInt and postfix negative zero.
- Twelve [optimization cases](loop-optimizations.md) cover ascending and
  descending reductions, field updates, dense elements and holes, inlining,
  global reassignment, captured bindings, integer widening and overflow,
  BigInt and signed zero. They check both completions and path selection.
- Eight [call-site cases](native-calls.md) exercise fixed arguments,
  a receiver change, object coercion, two closure environments, two target
  bodies, a throw through `finally`, rest parameters and mapped `arguments`.
  Each test requires actual call cache hits and fills on both native backends.
  Only the fixed, coercion and two-target cases use compact numeric frames.
  Both arms of the two-target case must inline in each native backend.
  The object conversion executes once. The throw case runs all ten cleanups.
- Six [native register cases](native-registers.md) cover signed zero in
  products, masked shifts, unsigned widening, mixed arithmetic, nullish
  branches, BigInt, and a bitwise conversion that reenters JS exactly once.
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
### Long-running engines

The [integration tests](../crates/js-engine/tests/long_running.rs) exercise
automatic reclamation, idle realms, explicit host roots, source snapshot
release, escaped closures, generator state, module metadata, and exception
unwinding through recycled call storage. The native VM tests check the
individual instruction budgets of paired loads and guarded local updates.
See [memory and performance results](memory.md) for workloads and limitations.

### Literals, dynamic scope and resource disposal

The [linked driver](../scripts/test-modes.py) adds 32 scripts. Every case
checks the completion value or exception and the native entry counters.

| Stage | Cases | Checks |
| --- | ---: | --- |
| M11 | 7 | Fresh RegExp instances, escaped Unicode group names, UTF-16 offsets, callbacks, frozen template identity, invalid escapes and receivers |
| M12 | 15 | Direct and indirect eval, spread arguments, local binding updates, shadowing, private names, unscopables and call receivers |
| M13 | 10 | LIFO disposal, abrupt exits, generator close, async resumption and nested suppressed errors |

The [image tests](../crates/js-codegen/tests/aot.rs) reject malformed template
sites, invalid RegExp constant boundaries and mismatched eval snapshots.

### Module graphs

The [link test](../scripts/test-aot.sh) builds four JavaScript modules. It
checks the same result, 42, in the interpreter, JIT and linked AOT. This
covers a static cycle, two spellings of one dependency, a dynamic-only
dependency, live exports, identity of `import.meta` and top-level await.
The test verifies that the compiler refuses to overwrite a dependency.
After deleting all four sources, the linked host reports native counts
`[1, 1, 2, 1, 1]`. Each module body runs once and the exported function runs twice.

A second linked graph calls a named import from a loop. A live binding
changes after 25 of the 30 calls. The host reports 24 inlined calls,
takes the ordinary path at the polling boundary and returns 42 after both
source files have been deleted.

A separate local check combined `import.defer`, a rejected `import.source`
of a JavaScript module, a missing dynamic dependency, an `await using`
block and direct eval of a tagged template. The imported tag used a RegExp
with an escaped group name. All three modes returned 42. The AOT host ran
with both source files removed.

See [module boundaries](module-runtime.md#boundaries), the [opcode
classification](cranelift.md#opcode-coverage) and [M29 measurements](performance-regressions.md).

### Classes and construction

The [linked driver](../scripts/test-modes.py) adds 44 class and call
cases. The three modes agree on the following observations.

| Test group | Observations |
| --- | --- |
| Construction | `new.target` survived inheritance and arrow capture. A Proxy used as the new target observed a single prototype read. Ordinary class calls threw before constructor effects. |
| Derived receivers | Access before `super()` threw. Retrying after a base throw worked. Repeated construction ran the base twice and initialized derived fields once. |
| Class members | Computed names ran once per class. Static blocks, super accessors, private methods, fields, accessors and membership checks respected their receivers. Borrowing a static method across separate evaluations of the same class failed its private check. |
| Calls | Spread arguments preserved iterator order and method receivers. Bound, Proxy and Array subclass constructors produced the expected results. |
| Lifetime | Generator and async methods retained private state. A method on an escaped instance still reached a captured cell after the linked invocation ended and a later script forced GC. |
| Abrupt completion | A throwing field initializer skipped the constructor body. An uncaught constructor error preserved its `case.js:2:1` location in all modes. |
| Property cache | The inherited method and the field inside it each produced one miss, one fill and two hits. The constructor reused the shape transition for `this.x` primed by the interpreter. JIT and AOT each recorded four load hits, one store hit, three misses and two fills. |

The [engine tests](../crates/js-engine/tests/modes.rs) exercise 600 levels
of inheritance and 400 recursive field initializers. The [JIT suite](../crates/js-engine/tests/jit.rs)
checks 801 constructor entries from one compilation, the VM depth fault
and recovery, the last successful instruction budget, an interpreted
constructor between compiled callers and methods, and cache invalidation
after property deletion.

#### M10 Test262 with the JIT threshold set to one

A separate build of the runtime worker used `jit_threshold: 1` in
`test262_engine` for four directories under `test/language`. All 16,991
statuses matched the interpreter. Of these, 14,495 passed and 2,496
were skipped. These variants are already included in the full matrix.

| Directory | Passed | Skipped | Variants entering native code |
| --- | ---: | ---: | ---: |
| `expressions/class` | 6,823 | 1,204 | 6,818 |
| `statements/class` | 7,370 | 1,292 | 7,364 |
| `expressions/super` | 184 | 0 | 184 |
| `expressions/new` | 118 | 0 | 114 |

Native entry counts include the harness. The 15 passing cases with no
native entry consisted of nine module variants and six direct eval variants.
At the default threshold of 16, the same directories went from 3,221
variants with a native entry in M9 to 14,480 in M10. Total native entries
rose from 3,437 to 18,232. Selecting the first activation raised the latter
count to 124,162. The linked tests independently check individual bodies.

#### Instance lifetime stress check

A local optimized CLI and debug linked host ran the script below with
`JUSTSCRIPT_GC_AUDIT=strict` and `JUSTSCRIPT_GC_TRACE=1`. At JIT threshold
one, both constructors, both instance initializers and both methods each
entered native code 100,000 times. Linked AOT recorded the same counts.
Both recorded 99,999 load hits on `delta` after the first miss and fill.
Each mode returned 5,000,050,000 after one minor collection.

```js
class Base {
  #x;
  constructor(n){ this.#x=n }
  read(){ return this.#x }
}
class Derived extends Base {
  delta=1;
  read(){ return super.read()+this.delta }
}
let sum=0;
for(let i=0;i<100000;i++) sum+=new Derived(i).read();
sum
```

The strict GC audit reported three stack slots for one unmarked object
in the interpreter, two for one object in the JIT run and none in the
linked run. In debugger runs, the interpreter candidate had a `delta` key.
Hardware watchpoints showed that the first access to each reported slot
after collection overwrote the old pointer. The JIT slots had already
changed when the collector returned. This is consistent with stale
pointers in these runs. General root completeness remains unproven.

In a separate debug host, a `WeakRef` to an object stored in a private
field survived forced major collection while its instance was live.
The reference cleared after dropping the instance. An object passed
into a throwing initializer also became unreachable. These checks passed
in interpreter and JIT modes.

### Iterators and resumable functions

The [linked driver](../scripts/test-modes.py) includes 25 scripts from M9. Each checks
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
A resumed frame retains its original tier and instruction budget.
[Engine tests](../crates/js-engine/tests/modes.rs) settle
independent awaits in reverse order across scripts and GC, and exercise a
queued async-generator request. [AOT tests](../crates/js-codegen/tests/aot.rs)
reject inconsistent function kinds and invalid generator entry PCs.

#### Suspension lifetime stress check

An M9 local release CLI and the debug linked host ran the following script with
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
`64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1`. The table shows M36 results.
The interpreter and JIT agreed on every runtime status. The two front-end
profiles use the parser and early error checker.

| Profile and phase | Variants | Pass | Fail | Incomplete | Skip |
| --- | ---: | ---: | ---: | ---: | ---: |
| Language front-end | 44,475 | 44,475 | 0 | 0 | 0 |
| Language runtime | 44,475 | 36,122 | 0 | 0 | 8,353 |
| Built-ins runtime | 47,031 | 46,122 | 113 | 0 | 796 |
| Annex B front-end | 1,377 | 1,377 | 0 | 0 | 0 |
| Annex B runtime | 1,377 | 761 | 516 | 0 | 100 |
| Intl402 runtime | 6,682 | 3,334 | 2,998 | 0 | 350 |

[The comparison](../scripts/diff-profile.py) keys each row by normalized
path and variant. Both runtime backends agreed on all 99,565 variants.
Compared with M29, M30, M31, M32, M33, M34 and M35, all statuses across the four runtime profiles
and the two frontend groups were unchanged. Compared with M19,
42 Symbol variants and both variants of
`built-ins/String/symbol-string-coercion.js` moved from fail to pass.
All other statuses stayed the same in the runtime and front-end profiles.
Runtime totals were 86,339 passes, 3,627 failures, 9,599 skips and no
incomplete outcomes.
The release gate rejects any pass becoming a failure,
incomplete or skip, any lost or duplicated row, wrong revision, wrong
backend or missing profile coverage. This check measures regressions in the
[five separate profiles](test262-conformance.md).

Compared with [M10](reports/m10.json), ten previously incomplete
built-in variants pass. They cover escaped Unicode identifiers in named
capture groups and backreferences. The largest remaining built-in failure groups are
TypedArrayConstructors (26), Array (14) and Reflect (14). Annex B accounts for 426 language and 90
built-in failures in its own profile. The largest Intl402 failure groups are
Temporal (764), DateTimeFormat (454) and NumberFormat (408).

### Observed JIT activity

| Runtime profile | Executed variants | Variants entering native code | Native entries | Interpreted calls | Numeric slow paths | OSR entries | Deoptimizations |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Language | 36,122 | 36,086 | 838,186 | 153,285 | 4,231,549 | 0 | 35 |
| Built-ins | 46,235 | 46,235 | 7,071,534 | 543,140 | 30,144,943 | 14 | 68 |
| Annex B | 1,277 | 1,277 | 32,428 | 2,948 | 73,516 | 0 | 0 |
| Intl402 | 6,332 | 6,332 | 109,556 | 48,930 | 1,324,828 | 0 | 0 |
| Total | 89,966 | 89,930 | 8,051,704 | 748,303 | 35,774,836 | 14 | 103 |

With the default threshold of 16, 89,930 of the 89,966 executed
variants entered native code at least once, including harness scripts.
A variant can run both interpreted and compiled code. The Test262
worker supports interpreter and JIT execution. Linked scripts and the
module graph measure AOT coverage separately.

### Property probes in Test262

| Runtime profile | Variants with a hit | Load hits | Store hits | Dense hits | Misses | Fills |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Language | 234 | 533,711 | 229 | 533,357 | 2,953,407 | 18,985 |
| Built-ins | 1,284 | 6,651,209 | 61,026 | 5,742,553 | 38,616,460 | 18,364 |
| Annex B | 6 | 190 | 0 | 0 | 202,852 | 176 |
| Intl402 | 756 | 113,864 | 0 | 4,902 | 2,015,174 | 2,120 |
| Total | 2,280 | 7,298,974 | 61,255 | 6,280,812 | 43,787,893 | 39,645 |

The combined hit count was 7,360,229 (14.4% of probes).
Dense hits are included in load and store totals. Cold sites, accessors
and inherited properties can all contribute misses.

### Call sites in Test262

| Runtime profile | Variants with a hit | Hits | Misses | Fills | Compact numeric calls |
| --- | ---: | ---: | ---: | ---: | ---: |
| Language | 12 | 1,290 | 11,356 | 50 | 0 |
| Built-ins | 1,484 | 618,971 | 14,709 | 5,210 | 0 |
| Annex B | 2 | 29,862 | 527 | 6 | 0 |
| Intl402 | 640 | 46,126 | 1,456 | 1,264 | 0 |
| Total | 2,138 | 696,249 | 28,048 | 6,530 | 0 |

The JIT used cached targets 702,779 times, including the first invocation
of each newly installed target. Fills are a subset of misses. Calls excluded
before probing are absent from this table. [Call-site counters](cranelift.md#call-site-counters)
describe how inlined calls contribute to these totals.

### Optimizations in Test262

| Runtime profile | Inlined calls | Scalar iterations | Integer branches | Field updates | Element additions | Field additions | Allocations elided |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Language | 0 | 0 | 3,803 | 0 | 0 | 0 | 1 |
| Built-ins | 0 | 0 | 248,440 | 0 | 0 | 0 | 0 |
| Annex B | 0 | 0 | 80 | 0 | 0 | 0 | 0 |
| Intl402 | 0 | 0 | 4,436 | 0 | 0 | 0 | 0 |
| Total | 0 | 0 | 256,759 | 0 | 0 | 0 | 1 |

The default JIT threshold of 16 produced 702,779 direct transfers
and 0 inlined calls through the cache. See the [loop and call
measurements](loop-optimizations.md) for longer loops that repeatedly
exercise the guarded paths. Counts include harness code.
The Test262 worker does not collect the separate [loop](jit-traces.md) or [function](jit-functions.md) tier counters.
