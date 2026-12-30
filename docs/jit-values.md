# M33 optimized values and native calls

The [M34 follow-up](jit-hot-paths.md) rechecks the polymorphic slowdown
against both M32 and M33 and measures method forwarding and RegExp search.

The [function compiler](jit-functions.md) can now run a hot callee while
the caller stays on the native stack. Arithmetic flows through Cranelift
registers as 64-bit words. The public 16-byte VM `Value` on x86-64 and the
[linked AOT contract](aot.md) keep their previous layouts.

## Inspect a call

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --jit-stats eval \
  'function route(o,x){return o.add(x)*2}let o={n:2,add(x){return this.n+x}};
   let s=0;for(let i=0;i<500;i++)s+=route(o,i);s'
```

The measured build returned `Integer(251500)`. The `route` entry reported
144 calls completed inside the native caller, 144 elided frames, 144
nested inlines and 286 shape hits. The three call counts overlap.
`resident_calls` counts the transfer into `route`, while `function_inlines`
counts the embedded execution of `add`. The method lookup and the `n`
read each learn a slot before recording a hit.

## Values and lifetime

- The [word format](../crates/js-codegen/src/jit/function/word.rs) uses
  ordinary double bits for numeric computation. A reserved range of
  negative NaNs encodes singletons, a failed guard, spill indices and a
  tag for exact 32-bit integers received as host doubles. This last tag
  preserves the host distinction between a forwarded `Number(1.0)` and
  `Integer(1)`. Arithmetic results retain the existing integer conversion
  rule, including a bit comparison to keep negative zero.
- A NaN input in the reserved range travels in a spill slot. Arithmetic
  that would produce a reserved word exits through the original operation.
  The [emitter](../crates/js-codegen/src/jit/function/emit.rs) tests
  numeric truth with an ordered comparison against zero. Objects, strings,
  BigInts and other spilled inputs use VM truth conversion.
- Each invocation has 20 words for its result, receiver, up to six
  parameters and up to 12 outputs of a closed argument expression. The
  old function path initialized 88 full VM values. The new path still
  reserves space for 88 spills but initializes only those it uses.
  The acyclic plan permits at most one new spill per input and site.
  A checked index accesses the initialized prefix. No pointer bits are
  stored inside a number.
- The VM holds a native scope during execution. No helper may collect or
  reenter JavaScript while the spill slots are live. A successful call
  commits its staged writes, places the result in the rooted parent and
  can then return for a GC poll. No spill survives the invocation.

## Native calls

The first JIT threshold still defaults to 16 calls. At 320 native
entries an eligible body can be promoted to the function tier. Small
numeric leaves already handled by the compact frame or the first-tier
inliner skip duplicate compilation. The higher threshold reduces
compilation for short-lived functions. A call just above it can still
pay for compilation without enough subsequent calls to recover the cost.

A bit indexed by the low five bits of the caller PC enables a probe.
Two PCs or shared machine-code entries may share a bit. The
[host](../crates/js-vm/src/interp/native/direct.rs) checks the actual
function, module instance, realm, wrappers and dynamic environments.
Ordinary calls also need a matching installed target at the exact PC.
The callee borrows current arguments and captures. It runs through a
synchronous host helper, so this path still pays for guards, a host
callback and any needed conversions.

For `New`, a ready ordinary same-module constructor can use a freshly
allocated receiver. The host rereads the current own data property
`prototype` and requires an object. A returned object replaces the
receiver. An unsupported target, accessor, primitive prototype, superclass
or failed guard returns to normal construction. A speculative receiver
can become garbage on a miss.

The call was already charged at its PC. A successful transfer charges
the executed callee path, including inlined operations, and resumes at
the next PC. If the remaining budget cannot cover the plan or a poll
would be crossed, ordinary dispatch preserves diagnostics and safe
points. A late guard failure discards pending writes and retries with
the original arguments.

The first tier also passes register operands directly to
[property cache probes](../crates/js-vm/src/property_ic.rs). Named
reads check the live shape and data descriptor. Dense integer access
checks the array layout, bounds and holes. Stores use the GC write
barrier. Misses retain the full property path.

## Compilation cost

The VM reuses bytecode verification for the last immutable module
through a weak allocation identity. A new allocation or copy-on-write
mutation forces verification again. A large script entry with at least
512 bytecodes uses Cranelift's single-pass register allocator in the
first tier. This choice targets startup cost in large top-level scripts.
Ordinary functions, optimized code and AOT keep their allocator.

## Measurement method

```bash
scripts/bench-traces.py --cli target/release/justscript --group functions --require-resident
scripts/bench-traces.py --cli target/release/justscript --group v7 --require-traces --require-functions
scripts/bench-traces.py --node node --group v7
```

The [raw measurements](reports/m33-bench.json) compare the archived
[M32 binary](reports/m32-bench.json) with this release build on the
same Linux x86-64 host. The two rounds exchange CPU assignments between
JustScript binaries. Each process times seven batches of at least 180 ms
and reports the median milliseconds per call. The v7 warm-up requires
two invocations and 300 ms. The four function cases require 19 invocations
and one second. Ratios have equal weight in each group.

For a separate measure of work, append the following driver to each
source returned by `programs(group)` in [bench-traces.py](../scripts/bench-traces.py).
Run once with a limit of three and again with six.

```js
for (var loop = 0; loop < 3; loop++) __case.run(); __case.TearDown();42;
```

```bash
perf stat -e instructions:u -- target/release/justscript --mode jit \
  --max-steps 30000000000 --jit-stats run case.js
```

The three-call process includes startup, compilation, setup and teardown.
Subtracting its instruction count from the six-call process estimates
the cost of calls four through six. Later compilation and GC still count.
The coverage column subtracts setup-only counters from setup plus three
calls, both without teardown. This excludes the random input generation
in RegExp and the preparatory encryption in Decrypt.

## Results

Each percentage measures the reduction from M32. Negative entries
denote regressions. Resident calls count successful transfers after
setup in the three-call coverage probe.

### V8 Benchmark Suite v7

| Case | Time saved | Swapped | Three-call instructions saved | Calls 4–6 instructions saved | Resident calls |
| --- | ---: | ---: | ---: | ---: | ---: |
| Richards | 13.02% | 13.02% | 7.10% | 9.15% | 45,556 |
| DeltaBlue | 10.55% | 9.05% | 15.94% | 7.00% | 144,809 |
| RayTrace | 2.30% | 1.02% | 5.11% | 1.99% | 59,276 |
| NavierStokes | 4.96% | 3.49% | 2.68% | 3.42% | 0 |
| Splay | 4.68% | 4.21% | 0.72% | 1.56% | 4,032 |
| Earley | 3.56% | 8.04% | 78.87% | 9.03% | 25,873 |
| Boyer | 10.06% | 10.74% | 40.33% | 9.32% | 878,421 |
| RegExp | -0.57% | 1.16% | -0.61% | 0.00% | 0 |
| Encrypt | 8.52% | 7.50% | 25.54% | 6.35% | 1,577 |
| Decrypt | 9.14% | 9.59% | 8.48% | 5.48% | 3,646 |
| Geometric mean | 6.71% | 6.86% | 24.29% | 5.38% | — |

The 24.29% reduction for three calls exceeds the 15% instruction goal.
It includes a substantial reduction in compilation work. In five paired
runs of the same scripts with `--timings`, median JIT time fell from
3,039 to 311 ms for Earley and from 2,955 to 282 ms for Boyer. The
corresponding execution times were 187 and 186 ms for Earley and 2,852
and 2,581 ms for Boyer. These timings include setup in the JS program.

The two warmed rounds fell short of the 10% time goal. In particular,
RegExp still benefits only from optimized argument expressions in the
measured body. NavierStokes uses its optimized loop. Neither uses the
new call path after setup.

The reference used Node.js 22.17.1 with V8 12.4.254.21-node.27. Taking
the median of five Node process medians per workload and then the
geometric mean of the ten ratios gives the following elapsed-time
multiples. These measure this workload mix on one host.

| CPU assignment | M32 / V8 | M33 / V8 |
| --- | ---: | ---: |
| First | 125.74× | 117.31× |
| Swapped | 124.51× | 115.96× |

### Frequent function calls

| Case | Time saved | Swapped | Three-call instructions saved | Calls 4–6 instructions saved | Resident calls |
| --- | ---: | ---: | ---: | ---: | ---: |
| methods | 12.50% | 11.55% | 12.91% | 13.69% | 82,561 |
| layouts | 27.67% | 27.27% | 20.59% | 24.26% | 87,695 |
| construct | 30.76% | 30.00% | 25.31% | 27.16% | 87,695 |
| capture | 37.11% | 39.26% | 29.85% | 34.88% | 95,999 |
| Geometric mean | 27.55% | 27.68% | 22.41% | 25.38% | — |

Four additional paired rounds on one CPU alternated which binary ran
first. The median ratios per case give a 27.29% reduction overall.
The 30% elapsed-time goal remains open. Method dispatch showed the
smallest gain.

## Short programs and regressions

- At the default call threshold, 17 alternating fresh processes measured
  300 method calls at 9.55 ms on M32 and 8.81 ms on M33. At 300,000 calls
  the medians were 168.14 and 142.96 ms. At 42 calls time rose 1.96%.
  A 61-sample check on a different core also showed a gain at 300 and a
  loss at 42. The six-call difference method above applies only to the
  v7 and function groups.
- A separate instruction count for the short script rose 2.82% at 42
  calls, fell 14.06% at 300 and rose 0.71% at 360 and 0.41% at 500.
  Promotion still has a visible cost. At 300,000 calls the count fell
  12.97%.
- Both 15-sample [regression checks](performance-regressions.md) passed
  with the original M19 and M28 references. The nine [region
  microbenchmarks](jit-regions.md) used 3.70% and 4.34% less time on
  average than M32. With 12 checked calls in each process the instruction
  count fell 3.10% overall. It fell 2.05% for a fixed target and 22.78%
  for a closure, and rose 1.05% for recursion.

- Polymorphic calls took 7.14% and 7.66% longer than M32. Six additional
  same-core pairs all showed a slowdown, with a median of 7.14%.
  Instructions fell only 0.13% for this case. Instruction counts alone
  cannot explain the regression.

## Correctness and memory

- The [release checks](release-checks.md) cover workspace tests, 202 linked
  programs and Test262 status comparisons. All runtime status checksums
  agree with M32. The remaining 3,627 failures and 9,599 skips are
  included in the [report](reports/m33.json).
- Six programs ran with 2,894 step limits. The JIT matched M32 on exit
  code, stdout and stderr for method calls, constructors, capture updates,
  late coercion, argument expressions and UTF-16 access. Each program was
  sampled at every 37th limit starting at one and at all 141 limits
  ending with the first successful execution.
- In a separate 64-function test, 5,120 result rows matched Node.js in
  the interpreter, JIT at thresholds 1 and 16, and linked AOT. All 64
  functions ran optimized in both JIT configurations. Each had 420 warm
  calls followed by 80 inputs. Another 7,168 double bit patterns passed
  a truth test and a bitwise round trip in all three modes and Node.js.
- For the REPL test each submission used a fresh script identity at
  JIT threshold one. Each entry below is the median of three peak
  process RSS measurements in KiB. The shorter script stays below
  promotion. Hot scripts still retain compiled code. The high-water
  mark does not establish how much heap memory remains live.

| Calls per submission | Submissions | M32 | M33 |
| ---: | ---: | ---: | ---: |
| 200 | 128 | 21,416 | 19,708 |
| 200 | 512 | 29,276 | 26,324 |
| 600 | 128 | 21,372 | 21,436 |
| 600 | 512 | 29,200 | 29,752 |
