# M31 adaptive JIT

The first JIT tier still handles the existing bytecode paths, including
[scalar reductions](loop-optimizations.md) and [guarded loops](jit-regions.md).
For a numeric loop with internal branches or indexed reads, a second
compiler can keep several locals and temporary values in registers
across the branches. This avoids repeated calls to the VM in the loop.
In M31 this tier was specific to JIT execution and linked objects kept
the v8 runtime interface. [M37](execution-performance.md) shares numeric
loop lowering with the linked backend and adds plans for the interpreter.

## Inspect a branch

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function f(n){let s=0;for(let i=0;i<n;i++){if(i&1)s+=2;else s-=3}return s}f(100)'
```

The result is `Integer(-50)`. The first sample lets the ordinary JIT
execute a trip. The second sample triggers compilation. On this build
`f` reports `type_samples=2`, `trace_compilations=1`, `trace_entries=1`
and `trace_iterations=99`. A successful entry can also commit zero trips
if the first array access fails a guard.

## Selection and feedback

1. [First-tier lowering](../crates/js-codegen/src/lower/emit.rs) preserves
   the existing loop paths and inserts a profiling request at other
   [eligible headers](../crates/js-bytecode/src/trace.rs). A candidate has
   11–144 instructions, a unit counter update in the condition or
   before the back edge, an independent bound, forward branches inside
   the body and one back edge. Up to two [dense writes](jit-arrays.md)
   can dominate the back edge. Later reads must use other arrays.
   Calls, allocations, nested back edges and shared binding writes
   stay on the ordinary path.
2. [Runtime feedback](../crates/js-vm/src/jit/trace.rs) belongs to the
   engine, code identity, function and header PC. Each function keeps
   up to eight sites. A site tracks which of up to 32 bindings
   contain compact integers. The VM checks actual binding values,
   writability and array eligibility at each entry. The budget must
   cover four worst-case trips. Sampling starts when the distance to
   the bound is at least 12. An existing kernel is eligible at a
   distance of three. A local overwritten before any possible read
   needs an initialized, writable cell and can start with a nonnumeric
   value.
3. An [optimized Cranelift function](../crates/js-codegen/src/trace/mod.rs)
   uses i32 variables for the observed integer slots. Arithmetic retains
   JS Number ordering. Before assigning an i32 slot, the result must
   round-trip bit-for-bit, including the sign of zero. A widening
   invalidates the integer assumptions together. The next compilation
   uses f64 slots. Each site has at most two compilation attempts.
   Two other guard failures disable speculation at that site.
4. The [emitter](../crates/js-codegen/src/trace/emit.rs) uses
   Cranelift SSA variables for numeric locals and up to 24 temporary
   registers and saved keys, including their value kinds. The frontend builds block parameters at joins
   and loop back edges. Cranelift assigns machine registers and spills.
   This also carries the actual number of remaining steps along each
   branch. The ordinary entry retains its original bytecode PCs.

## Memory and deoptimization

The VM borrows up to four distinct dense arrays during the optimized
call. Read-only inputs can share one borrow. An alias involving an
output falls back. The code loads from the checked element slices only after checking the receiver identity, exact integral index,
bounds and primitive tag. A hole, string, object or invalid index exits
before coercion or prototype lookup. A numeric store targets an existing
numeric slot. Exclusive borrows use the normal generational write
barrier. Each borrow ends before returning to the VM. No array pointer
is retained by feedback or code, and the optimized body cannot call JS,
allocate or poll the GC.

The loop header defines the recovery state. A successful trip performs
its pending writes in source order at the back edge. Every exit uses
the header's versions of locals, registers, member keys, tags and
remaining budget. This keeps
completed stores visible and discards the partial trip. If the budget
cannot cover another full trip, ordinary JIT execution continues at the
header with the initial load already charged. For a speculative failure
the helper refunds that load, reports `Deopt` and the interpreter begins
at that header. A getter or a throwing conversion therefore runs once.
The frame still owns its caller, active handlers and GC roots.

The shared [property cache](cranelift.md#property-inline-caches) also
accepts dense elements of arrays with constructor metadata, reads the
live array length descriptor and reuses existing shape transitions when
adding own properties. The latter check walks up to four live prototypes
to avoid bypassing inherited descriptors and proxy traps. Shape transitions
contribute store hits. Dense accesses performed inside optimized code do
not issue individual IC probes.

## Reproduce the measurements

Run each build on the same host. Set `M30` to the archived combined
release binary identified by the [M30 report](reports/m30-bench.json).
The M30 and M31 working trees share the Git base `05d2355`. The
[release reports](release-checks.md) identify their sources by digest.

```bash
set -euo pipefail
cargo test --locked -p js-engine --features jit,aot --test jit_traces
cargo build --locked --release -p js-cli --features jit,aot
for group in v7 loops; do
  scripts/bench-traces.py --group "$group" --cli "$M30" > "$group-m30.json"
  scripts/bench-traces.py --group "$group" --cli target/release/justscript \
    --require-traces > "$group-m31.json"
  scripts/bench-traces.py --group "$group" --node node > "$group-v8.json"
done
```

The [driver](../scripts/bench-traces.py) runs each workload in a fresh
process. It invokes the setup and teardown of each [suite workload](../benchmarks/v8-v7).
Decrypt uses the preceding Encrypt result as input. After one timed call,
each process warms up for at least 300 ms and two more invocations. The
three additional numeric loops use one second and 19 more invocations.
Each reported time is the median per-invocation time of seven batches of
at least 180 ms. JIT counters cover the whole process. They vary with
the number of invocations that fit in a batch.

The [raw measurements](reports/m31-bench.json) include the executable
and script hashes, CPU assignments, timings and counters. Both builds
used the combined release profile with JIT and AOT enabled on Linux
x86-64, Intel Xeon Gold 6226R. The JIT threshold was 16 unless noted.
Node.js 22.17.1 supplied V8 12.4.254.21-node.27. Each workload has equal weight in the
geometric means of time ratios. Round two exchanged the JustScript
builds' CPU sets. The official V8 suite scoring protocol differs.

The separate instruction measurements used `perf stat -e instructions:u`
with `--jit-stats` and a 30 billion step limit. Each process ran setup,
three invocations and teardown. The counts include startup and compilation.
They measure work on the CPU and do not predict wall time exactly.

## V8 Benchmark Suite v7

Across the ten workloads M31 took **16.13% and 15.61% less time**
than M30. Removing NavierStokes leaves savings of 6.40% and 5.56%.
The two time columns use the warmed process medians. Negative savings
indicate a slowdown. The last two columns come from the fixed
three-invocation instruction runs.

| Workload | Time saved 1 | Time saved 2 | Instructions saved | M31 optimized trips |
| --- | ---: | ---: | ---: | ---: |
| Boyer | 10.62% | 11.26% | 7.31% | 0 |
| Decrypt | 18.11% | 7.94% | 15.56% | 19 |
| DeltaBlue | 3.85% | 3.45% | 3.51% | 0 |
| Earley | 9.07% | 8.29% | 0.79% | 0 |
| Encrypt | 7.35% | 6.46% | 5.63% | 0 |
| NavierStokes | 68.78% | 69.36% | 64.37% | 2,012,181 |
| RayTrace | 10.14% | 10.34% | 9.73% | 0 |
| RegExp | 1.29% | 2.41% | −0.003% | 0 |
| Richards | −2.65% | −2.65% | 0.21% | 0 |
| Splay | −2.17% | 1.64% | 2.18% | 0 |
| Geometric mean | 16.13% | 15.61% | 13.97% | |

### Comparison with V8

Node.js took 42.93% longer in the second round than in the first on this
shared machine. Three additional Node.js runs used another CPU, with
the same affinity for all three. Each repeat's geometric mean was
within 0.5% of the reference formed by taking each workload's median
across all five Node.js processes. The table shows both comparisons.

| Node.js reference | M30 / V8 | M31 / V8 |
| --- | ---: | ---: |
| Round 1, concurrent | 160.55× | 134.65× |
| Round 2, concurrent | 111.15× | 93.80× |
| Round 1, five-run reference | 159.01× | 133.36× |
| Round 2, five-run reference | 157.35× | 132.78× |

The common reference puts M31 at roughly **133 times V8's elapsed time**
on these ten workloads. The change from M30 is calculated directly from
the two JustScript medians for each case and is independent of V8 timing.

### Where the time changed

NavierStokes accounts for almost all optimized trips. Its IC misses
fell from 13,429,779 to 213,682. The new tier ran only 19 trips in
Decrypt before two speculative exits. Its dense element hits rose
from zero to 9,524,525. Eight workloads never entered the second tier.
They also use the first-tier property paths. For example, Boyer recorded
1,543,489 store hits, up from zero. These measurements combine the JIT
and property changes and cannot isolate their individual timing effects.

Richards remained slower in six further paired runs pinned to one CPU
with alternating build order. The median of its process medians went
from 37.7 ms to 38.3 ms (+1.59%). Its instruction count fell slightly.
The measurements do not establish a cause for the elapsed-time regression.

## Branches and arrays

Each loop runs for 60,000 trips per invocation. Speedups divide the M30
median by the M31 median. The V8 columns divide M31 time by Node.js time.

| Loop | Speedup 1 | Speedup 2 | M31 / V8 1 | M31 / V8 2 | Instructions saved |
| --- | ---: | ---: | ---: | ---: | ---: |
| Two accumulators with a branch | 5.68× | 5.79× | 11.37× | 11.22× | 65.49% |
| Indexed read and multiplication | 12.52× | 12.60× | 6.25× | 6.22× | 44.03% |
| Read one array and update another | 15.53× | 15.67× | 6.53× | 6.52× | 45.16% |
| Geometric mean | 10.34× | 10.45× | 7.74× | 7.69× | 52.69% |

The indexed sum reaches 3,599,940,000. The integer specialization
deoptimized once and the next compilation widened its slots. In the
three-invocation instruction sample, that workload committed 164,292
optimized trips. The branch and store workloads committed 177,695 and
177,951, respectively, with no speculative exits. These workloads were
chosen to exercise the new tier and are separate from the V8 suite.

For the [nine M30 microbenchmarks](../scripts/bench-regions.py), M31
took 1.01% more time in the first run and 0.65% less time after reversing
the build order. Recursion took 2.42% and 1.21% longer. Both runs of the
[M29 process latency checks](performance-regressions.md) passed the
3% regression limit against the established M19 and M28 references
with 15 samples per case per build.

## Compilation cost and memory

The short workload adds three on odd iterations and subtracts one on
even iterations. It runs once per process. These are medians of 17
alternating runs per build, including startup. Compilation medians come
from nine more runs per build with `--timings`.

| Threshold | Trips | M30 ms | M31 ms | Change | M30 JIT ms | M31 JIT ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 16 | 42 | 7.755 | 7.793 | +0.49% | 0.509 | 0.519 |
| 1 | 42 | 10.912 | 12.523 | +14.77% | 2.197 | 3.173 |
| 16 | 3,000 | 11.915 | 13.320 | +11.79% | 2.366 | 3.358 |
| 16 | 60,000 | 17.404 | 14.847 | −14.69% | 2.562 | 5.189 |
| 16 | 300,000 | 37.981 | 18.952 | −50.10% | 3.560 | 5.194 |

For 3,000 trips, the execution phase took about 2.4 ms on both builds.
Compiling a second version adds about 1 ms here. Long loops recover that
cost. These samples on a shared machine do not establish a universal
break-even point.

The [REPL driver](../scripts/bench-repl.py) ran the 42-trip loop in
one realm at threshold one, with a unique trailing comment per submission.
Each output had to be 42. Median peak RSS over three runs was 20,092 KiB
on M30 at both 512 and 2,048 submissions. M31 used 23,148 and 23,244 KiB.
That leaves a 3,152 KiB increase at 2,048 submissions. Peak RSS alone
cannot distinguish executable pages, compiler allocations and live JS data.

## Verification

The [engine tests](../crates/js-engine/tests/jit_traces.rs) exercise
branch joins, signed zero, integer widening, different array identities,
mid-loop coercion, inherited setters, strict execution limits and throws
through `finally`. The release gate also requires a second-tier entry on
a 60,000-trip branching loop and committed writes in a countdown
loop at the default call threshold. The measurements below and the
M31 comparisons above use the original M31 implementation.
See [M36](jit-arrays.md) for current array measurements.

- M30 and M31 ran 12 scripts at a JIT threshold of one with every positive
  step budget up to the first success. All 5,777 exit statuses, outputs
  and complete diagnostics matched. Interpreter-only execution samples
  the budget every 1,024 steps, so the automated position test uses
  a high JIT threshold to keep the reference function interpreted under
  exact native-mode charging.
- The matrix checks 20 starting values, 20 operands and nine bounds.
  It verifies 14,400 final result pairs and 91,200 individual array
  writes with `Object.is`. The earlier M30 matrix adds 19,200 checks.
  Each passed in M30 JIT, M31 interpreter, M31 JIT at thresholds 1 and
  16, linked M31 AOT and Node.js. The numeric matrix deliberately mixes
  empty and nonempty arrays. Guard failures eventually disable its store
  specialization. The separate store benchmark exercises the stable case.
- A seeded generator produced 96 functions with nested branches, mixed
  inputs and array holes. All 768 output rows agreed across M30 and
  all four M31 configurations above. At threshold one, all 96 functions
  ran optimized code, with 20,698 committed trips and 153 deoptimizations.
  At threshold 16 these short functions stayed cold. Numeric values were
  compared by their Float64 bits with NaNs canonicalized. One row differed
  from Node.js during string concatenation. Both JustScript versions
  print `758.6917114257813` for `String(758.69171142578125)`. Node.js
  prints `758.6917114257812`. The input and output digests are in the
  `mixed_inputs` section of the raw measurements.
