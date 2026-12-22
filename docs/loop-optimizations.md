# M19 loop optimization, type specialization and inlining

The [M18 measurements](native-calls.md) showed slower numeric and array
loops in the interpreter of the combined JIT and AOT build, and a slower
field loop in the JIT. We reran M17, M18 and M19 together to check those
three regressions against both earlier versions. The [raw data](reports/m19-bench.json)
include executable hashes, sources, individual samples and counters.
See the [release checks](release-checks.md) for correctness results.

In the combined build, the interpreter spent 18.3% less time on Numeric
and 9.6% less on Array than M18. The JIT spent 25.8% less on Fields.
All three medians also improved over M17. The first-call JIT took 1.6%
longer than M18 on recursion and 0.3% longer on RegExp. Some call
workloads in the default interpreter build took up to 2.1% longer.

## What changed

- The interpreter groups adjacent local loads, comparisons and branches,
  integer updates and numeric additions followed by a local store. It
  keeps the original instructions available for shared cells, uninitialized
  bindings, coercions, polling and short budgets.
- JIT and linked AOT specialize loop arithmetic when both operands are
  i32. Addition and subtraction widen on overflow. An integer field update
  needs warmed caches for a writable own slot on the same object. An array
  addition needs an existing dense element, integer operands and a writable
  local. Holes and accessors keep ordinary lookup and conversion.
- A simple counted loop such as `for (let i=0;i<n;i++) s+=i` can run with
  an i32 counter and f64 accumulator after the first iteration. The compiler
  recognizes one 13-instruction pattern, including decreasing counters,
  inclusive bounds and arithmetic with a constant or invariant local.
  It preserves the order of floating-point operations. A captured accumulator,
  changing bound or counter that would widen rules out this path.
- A loop calling a known function can execute its Number expression inline.
  Each call rechecks the actual callable and warmed cache entry after
  evaluating arguments. Eligible bodies return within eight instructions,
  have at most four parameters and eight registers, and use only parameters,
  numeric constants and pure arithmetic. The compiler limits expansion to
  eight bodies per caller. A conditional can supply two known functions
  directly or through a local variable. Each arm needs a separate successful
  guard. Methods, unknown targets, observable coercions, captured reads
  and recursive bodies retain ordinary call handling.

The [lowering and guards](cranelift.md#loop-optimizations) apply to both
native backends. M19 used `justscript_runtime_v6`. Rebuild objects and hosts
for [runtime v7](aot.md#runtime-contract) when moving to M28. The serialized bytecode
version remains 20.

## Measurements

Each [CLI workload](../scripts/bench-backends.py) ran in a new release
process on x86-64 Linux, including startup, parsing, compilation and
execution. We checked the result of every process and collected statistics
in separate runs. The M17 and M18 executable hashes match the
[M18 data](reports/m18-bench.json). Each comparison used one logical CPU,
one untimed run per executable and 15 timed rounds, rotating and reversing
the order to distribute start positions. The tables show medians and
changes in elapsed time for M19 relative to each earlier build.
Negative percentages mean shorter times. This was a shared host.

### JIT with threshold 1

| Workload | M17 (ms) | M18 (ms) | M19 (ms) | vs M18 | vs M17 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Numeric | 25.02 | 24.41 | 7.29 | −70.1% | −70.8% |
| Fields | 53.64 | 57.05 | 42.35 | −25.8% | −21.1% |
| Array | 33.06 | 33.46 | 30.11 | −10.0% | −8.9% |
| Fixed target | 92.28 | 53.90 | 40.64 | −24.6% | −56.0% |
| Two targets | 110.12 | 67.76 | 53.65 | −20.8% | −51.3% |
| Closures | 100.03 | 96.50 | 92.78 | −3.9% | −7.2% |
| Method | 68.32 | 60.53 | 59.37 | −1.9% | −13.1% |
| Recursive | 111.96 | 94.29 | 95.80 | +1.6% | −14.4% |
| RegExp | 93.77 | 95.42 | 95.71 | +0.3% | +2.1% |

The numeric case executed 399,999 of 400,000 iterations in the scalar
loop. Fields and Array each fused 299,999 operations in 300,000 iterations.
In the fixed case, 193,748 of 200,000 calls to `add` ran inline. The
remaining 6,252 entered the compiled body, including the initial calls
and calls near GC polling points. The first M19 build missed the two-target
case because the loop forwarded the callable through a local. Its median
was 69.60 ms against 67.63 ms on M18 (+2.9%). Following that local back to
the conditional lets the compiler emit guarded code for each arm. In the
final build, 193,746 of 200,000 calls at this site ran inline.

### Interpreter with JIT and AOT enabled

| Workload | M17 (ms) | M18 (ms) | M19 (ms) | vs M18 | vs M17 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Numeric | 35.91 | 40.34 | 32.95 | −18.3% | −8.2% |
| Fields | 51.56 | 54.09 | 50.28 | −7.1% | −2.5% |
| Array | 48.66 | 52.38 | 47.35 | −9.6% | −2.7% |
| Fixed target | 81.33 | 82.70 | 82.03 | −0.8% | +0.9% |
| Two targets | 106.73 | 108.38 | 107.13 | −1.1% | +0.4% |
| Closures | 96.44 | 94.50 | 94.15 | −0.4% | −2.4% |
| Method | 52.19 | 52.13 | 51.81 | −0.6% | −0.7% |
| Recursive | 100.09 | 100.38 | 101.86 | +1.5% | +1.8% |
| RegExp | 88.83 | 89.85 | 89.79 | −0.1% | +1.1% |

### Default interpreter build

| Workload | M17 (ms) | M18 (ms) | M19 (ms) | vs M18 | vs M17 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Numeric | 36.77 | 36.66 | 31.78 | −13.3% | −13.6% |
| Fields | 50.07 | 49.52 | 47.63 | −3.8% | −4.9% |
| Array | 50.08 | 49.31 | 45.90 | −6.9% | −8.4% |
| Fixed target | 81.12 | 76.69 | 77.82 | +1.5% | −4.1% |
| Two targets | 106.88 | 101.38 | 103.54 | +2.1% | −3.1% |
| Closures | 111.08 | 104.44 | 106.35 | +1.8% | −4.3% |
| Method | 62.63 | 60.02 | 60.11 | +0.1% | −4.0% |
| Recursive | 100.48 | 96.67 | 98.69 | +2.1% | −1.8% |
| RegExp | 90.80 | 93.10 | 90.27 | −3.0% | −0.6% |

### Default JIT threshold

The [repeated driver](native-calls.md) calls `f(1000)` 200 times, or 100
times for Method. The first 15 invocations run in the interpreter. The
fixed case recorded 179,264 inlined calls. The two-target case recorded
179,262 inlined calls.

| Workload | M18 (ms) | M19 (ms) | vs M18 |
| --- | ---: | ---: | ---: |
| Fixed target | 60.84 | 48.49 | −20.3% |
| Two targets | 147.01 | 143.15 | −2.6% |
| Closures | 130.81 | 123.07 | −5.9% |
| Method | 59.91 | 58.91 | −1.7% |

The two-target and closure measurements varied considerably. We repeated
all four cases on a different logical CPU with the same binaries and 15
more rounds. Two targets went from 74.76 to 62.13 ms (−16.9%), closures
from 95.93 to 95.72 ms (−0.2%), fixed targets from 61.80 to 48.17 ms
(−22.0%) and methods from 61.63 to 60.79 ms (−1.4%). Both sets of samples
are in `warm` and `warm_repeat`. The size of the benefit at the default
threshold depends on the workload and measurement conditions.

### Linked AOT

| Workload | M17 (ms) | M18 (ms) | M19 (ms) | vs M18 | vs M17 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 400,000 calls | 189.60 | 103.48 | 73.43 | −29.0% | −61.3% |
| Mixed | 266.70 | 227.02 | 194.85 | −14.2% | −26.9% |

The [call workload](native-calls.md#linked-aot) combines fixed and
alternating targets. The linked caller executed 387,497 calls inline.
The [mixed workload](performance.md#linked-aot) checks numeric, field,
array, method and recursive cases. Its physical entry counts and property
and call cache counts matched M18. Both hosts returned `Integer(42)`.
Timings include image restoration and exclude compilation and linking.
The focused object grew from 15,320 to 16,456 bytes and the mixed object
from 35,344 to 36,016 bytes.

## Memory

We repeated the [M18 temporary closure workload](native-calls.md#memory)
in one REPL per sample. Each row reports the median peak RSS of three
processes per build, in KiB.

| Mode | Submissions | M18 | M19 | Change |
| --- | ---: | ---: | ---: | ---: |
| Interpreter | 500 | 13,680 | 13,900 | +220 |
| Interpreter | 3,000 | 14,528 | 14,744 | +216 |
| JIT | 500 | 21,488 | 21,600 | +112 |
| JIT | 3,000 | 21,772 | 22,044 | +272 |

A separate JIT run sampled `/proc/PID/smaps_rollup` immediately after
reading each checkpoint result in the same process. At 8,000 submissions,
median resident memory was 21,536 KiB on M18 and 21,748 KiB on M19.
Snapshots vary with collection timing. These three samples per build
cannot establish a long-term memory bound.

## Correctness checks

The [engine tests](../crates/js-engine/tests/optimizations.rs) cover
coercion, receiver and descriptor changes, holes, captured bindings,
global rebinding during argument evaluation, exact budgets, widening and
signed zero. The [linked driver](../scripts/test-modes.py) adds 12 cases
that compare results and side effects in all three modes and check
selected JIT and AOT counters.

Node.js v18.7.0 generated expected values for 576 ordered pairs including
both zero signs, infinities, NaN, subnormals and integer boundaries. Each
pair tests eight expressions with fixed targets and four reductions of six
steps each. The interpreter, JIT with thresholds 1 and 16, and linked AOT
each passed all 6,912 comparisons using `Object.is`. The AOT run recorded
4,600 inlined calls and 11,520 scalar iterations. All four configurations
also passed the 4,608 M18 checks with rotating targets.

A third script alternated addition and division at a single site through
a local variable. Each mode passed 16 runs of 1,152 comparisons. With the
default JIT threshold, both arms had 557 inlined calls on the last run.
Separate tests change the two functions to a third body, a bound function
and a proxy while the loop is running.

For the combined reduction, field, array and call test, we tried every
step limit from 1 to 436, the first successful execution. We also checked
limits 1 through 300 on the linked call workload and 1 through 261
on a short alternating-target loop. At each of the 997
settings M19 JIT with thresholds 1 and 16 and linked AOT matched the
M18 first-call JIT exit code, output, source location and stack trace
after normalizing the source directory. The [data](reports/m19-bench.json)
include the three scripts, trace digests and top-frame counts.

## Reproduce

Use `BASE` for a saved M18 release CLI with JIT and AOT enabled.
The two-build driver alternates order. For the three-build comparison
above, run each case and mode with all three executables before starting
the next round. The JSON contains the exact scripts under `timings`,
`warm`, `focused` and `linked`.

```bash
cargo build --locked --release -p js-cli --features jit,aot
scripts/bench-backends.py --baseline "$BASE" --samples 15
cargo test --locked -p js-engine --features jit,aot --test optimizations
scripts/test-modes.py --fib30
```

To regenerate the fixed-target and reduction checks, run

```bash
node -e 'process.stdout.write(require("./docs/reports/m19-bench.json").matrix.generator)' \
  | node > target/matrix.js
target/release/justscript --mode interpret run target/matrix.js
target/release/justscript --mode jit --jit-threshold 1 --jit-stats run target/matrix.js
target/release/justscript --mode jit --jit-threshold 16 --jit-stats run target/matrix.js
target/release/justscript --mode aot run target/matrix.js -o target/matrix.o
scripts/link-aot.sh target/matrix.o target/matrix
target/matrix --stats
```

Replace `.matrix.generator` with `.oracle.generator` to repeat the
rotating-target checks. Use `.choice_numeric.generator` for the two-arm loop.
