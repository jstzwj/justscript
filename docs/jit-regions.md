# M30 guarded JIT loops

A hot loop can spend much of its time crossing the boundary between
generated code and the VM. In M29, a cached method call could enter
native code on almost every iteration and still build a new call frame
every time. M30 can prove a subset of these loops safe to run as a single
numeric calculation. The interpreter and linked AOT retained their existing
loop lowering in M30. Both native backends also benefited from faster frame
access. See [M37](execution-performance.md) for the current loop paths.

## Inspect a loop

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --jit-stats eval \
  'function f(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i&3];return s}f([0,1,2,3],300000)'
```

The result is `Integer(450000)`. With the default JIT threshold, the VM
starts in the interpreter, then enters compiled code at the loop header.
On the measured build, `f` reported `osr_entries=1`, `region_entries=1`
and `region_iterations=297951`. One entry covers the snapshot, the loop
and the commit. The final trip uses ordinary lowering to restore temporary
registers and the exit condition.

## How execution works

1. The [compiler](../crates/js-codegen/src/lower/emit/region.rs) examines
   up to 32 short backward jumps and admits up to eight loops per function.
   A loop has a checked i32 counter, an independent integer bound, one
   accumulator and a straight-line body. All temporary reads must be
   defined within the trip. The original scalar reduction remains available.
2. The [plan](../crates/js-codegen/src/region.rs) belongs to the compiled
   function. It only records bytecode locations, operand indices and guard
   kinds. Reusing machine code across executions retains no JS objects.
3. On entry, the [VM](../crates/js-vm/src/interp/native/region.rs) checks
   the live values and copies numeric inputs into scratch space. It accepts
   initialized, unshared locals, plain own data fields, or a dense numeric
   prefix addressed by an integer mask from 0 through 15. Each masked load
   indexes the bounded copy. Each scalar occupies one slot and each array
   occupies `mask + 1` consecutive slots. The combined limit is 16. A
   field update requires the same writable own property for both accesses.
4. An eligible call uses an installed call target and rechecks the actual
   function, module and realm. The compiler can inline one global numeric
   leaf or one zero-argument method returning an own data field of `this`.
   A method can reside on the receiver or its immediate prototype. Proxies,
   accessors, bound functions and captured receivers cannot use that path.
5. The generated loop carries the index and accumulator in SSA. It uses
   ordered floating-point operations and never dereferences JS heap objects.
   The [IR test](../crates/js-codegen/tests/lowering.rs) checks for a loop
   back to the same block without a call and for a remaining slow path.
6. The VM commits the accumulator and counter once. A loop containing calls
   charges the original callee instructions and both GC ticks per call.
   At the outermost dispatch, the batch ends before the next poll. An
   ordinary call can poll and a later batch must check all inputs again.
   One call-cache probe can account for multiple inlined activations.

The guard declines when fewer than 16 trips remain, the counter would
widen, an operation could call user code, or the budget cannot cover the
batch, another trip and the exit test. Normal lowering retains the original
instruction positions. On an ordinary guard miss the fused update can go
straight back to the body. A cold call target or nearby GC poll requests
another check at the next header.

## Ordinary native execution

The [native host](../crates/js-vm/src/interp/native.rs) can complete
constants, local and captured binding accesses, strict equality, boolean
negation and statement completion without calling the main bytecode
dispatcher. Writes use the same binding operations and GC barriers as the
interpreter. A rejected operation returns to the original instruction so
the VM can report an uninitialized binding or a strict assignment error.

For a local, captured value or `this` followed by a named property read,
the JIT can issue one `LoadNamed` request. The helper charges each PC
separately and changes the current PC before probing the property cache.
An accessor can reenter JS or throw at that second PC. The standalone
property instruction remains available to jumps and resumed frames.
The [tests](../crates/js-engine/tests/optimizations.rs) cover getter
reentry, method replacement, array holes, shared locals and snapshot bounds.

## Reproduce the comparison

Use the same Rust toolchain and release features for both builds. Run the
following commands at the repository root. Replace the CPU pair with
two available logical CPUs on the test machine. Omit `--node node` to
compare only JustScript builds.

```bash
set -euo pipefail
work=$(mktemp -d)
mkdir "$work/m29"
git archive 05d2355 | tar -xf - -C "$work/m29"
(cd "$work/m29" && CARGO_TARGET_DIR="$work/build" cargo build --locked \
  --release -p js-cli --features jit,aot)
cargo build --locked --release -p js-cli --features jit,aot
taskset -c 22,23 scripts/bench-regions.py --baseline "$work/build/release/justscript" \
  --candidate target/release/justscript --node node > "$work/warm.json"
```

The [driver](../scripts/bench-regions.py) runs each engine in a fresh
process per case and rotates the order across cases. Each process warms
up for at least one second and 20 calls. Seven batches of at least 180 ms
each use `Date.now()`. Each reported time is the median of the seven
per-call averages. Every invocation checks its result. A separate run on
the original script checks the counters. The CLI measurements in the
[M29 regression checks](performance-regressions.md) include startup,
compilation and shutdown.

## Correctness checks

The [release checks](release-checks.md) require a successful OSR entry and
a separate masked array loop that exercises the new path. The [raw
measurements](reports/m30-bench.json) also include these checks.

- Six scripts ran with every positive instruction limit through the first
  successful return. Across 3,051 limits, M29 and M30 with a JIT threshold
  of one agreed on process status, output and full diagnostics. The report
  includes each script, its maximum limit and a digest of all the outcomes.
- The numeric matrix checks 20 starting values, 20 operands, eight trip
  counts and six expressions with `Object.is`. The interpreter, JIT at
  thresholds 1 and 16, linked AOT and Node.js each passed 19,200 checks.
  The JIT counters confirm that all six expressions entered compiled loops.
- Sixty combinations of scalars, fields and masked loads tested snapshot
  layout and capacity with seven starting values and six bounds. All
  2,520 checks agreed across both JIT thresholds, the interpreter, M29 JIT
  and Node.js. Each threshold admitted 47 expressions. Thirteen exceeded
  the available slots and followed the ordinary path.

## M30 measurements

The [raw results](reports/m30-bench.json) record the source digest,
executable hashes, CPU affinity and batches. The machine was a shared
Linux x86-64 host with Xeon Gold 6226R processors. Both JustScript CLIs
used the release profile, JIT and AOT features, and the default JIT
threshold of 16. The comparison engine was Node.js 22.17.1 with V8 12.4.
Times below are milliseconds for one invocation in the first warmed run.
Savings compare M30 against a clean build of M29 at `05d2355`. Negative
savings indicate an increase. The last column is the reduction in user-mode
instructions across a whole process, including compilation. It uses the
median of five alternating runs with `perf stat -e instructions:u,cycles:u`.

| Workload | M29 ms | M30 ms | Time saved, run 1 | Time saved, run 2 | Instructions saved |
| --- | ---: | ---: | ---: | ---: | ---: |
| Numeric reduction | 0.4467 | 0.4478 | -0.25% | 0.00% | -0.01% |
| Field update | 33.0000 | 0.3364 | 98.98% | 98.98% | 93.82% |
| Masked array load | 20.6667 | 0.3371 | 98.37% | 98.36% | 89.39% |
| Fixed numeric call | 26.4286 | 3.6735 | 86.10% | 86.10% | 76.50% |
| Two call targets | 44.0000 | 43.8000 | 0.45% | 0.45% | 4.81% |
| Closures | 90.0000 | 79.6667 | 11.48% | 11.59% | 10.90% |
| Method returning a field | 44.0000 | 2.3205 | 94.73% | 94.63% | 87.78% |
| Recursion | 83.0000 | 82.6667 | 0.40% | 0.40% | -0.52% |
| Regular expression | 41.6000 | 42.0000 | -0.96% | 0.00% | 0.99% |

Across these nine microbenchmarks, the geometric mean speedups were
4.60× and 4.59×. The ratios of M30 time to Node.js time were 14.74× and
14.53×. Four workloads account for most of the improvement. The existing
numeric reduction already used a native loop, and none of the other four
workloads matched the new loop shapes.

### Startup and fallbacks

A separate run alternated 15 fresh processes per case and build. The
geometric mean speedup was 1.82×. Total latency fell 79.07% for the field
update, 70.12% for the array, 64.98% for the fixed call and 78.02% for the
method. Both rounds of the [regression checks](performance-regressions.md)
passed the existing 3% limit against the M19 and M28 references.

The numeric reduction took 6.38% longer than the rebuilt M29 CLI in the
15-process comparison and 3.70% longer in a 61-process repeat. A third
comparison rotated three binaries for 101 trials per case. Its raw
`startup_control_101` section labels the rebuilt M29 binary `baseline`,
the archived M29 binary `previous`, and M30 `candidate`.

| Whole process | M29 rebuilt | M29 archived | M30 |
| --- | ---: | ---: | ---: |
| Evaluate `42` | 5.0025 ms | 5.3519 ms | 5.2873 ms |
| Numeric reduction | 7.3820 ms | 7.7294 ms | 7.7036 ms |

The reduction costs an extra 0.32 ms against the rebuilt M29 binary. A
similar difference appears even for the constant expression. The cause
of this per-process variation remains unresolved. With byte-identical copies
on tmpfs, a further 101 trials on another CPU yielded 7.8578 ms for the
rebuilt M29 and 7.9234 ms for M30, a 0.83% difference. The warmed comparison
shows no material change to the reduction itself.

Seven more whole-process samples per build exercised fallback behavior.
The getter, array hole, frozen field and eight-trip method cases took
2.6%, 1.4%, 0.5% and 2.9% longer respectively. The captured accumulator,
nontrivial method and exhausted budget cases took 6.0%, 0.5% and 6.1% less
time. Return values and diagnostics matched for every case.

### V8 Benchmark Suite v7

The ten [suite workloads](../benchmarks/v8-v7) exercise more general VM
operations. Each ran in a separate process with the suite's setup, result
checks and teardown. Decrypt ran Encrypt once to prepare its input.
After an initial invocation, each process warmed up for at least two more
invocations and 300 ms. Seven batches of at least 180 ms provided a median
time per invocation. The second round exchanged the JustScript builds'
CPU sets. These are individual workload timings with equal weight.
The suite's official score uses a different protocol.

A separate `perf stat` run counted user-mode instructions for setup,
three invocations and teardown with JIT counters enabled. No workload
entered a guarded loop. The geometric mean instruction count fell 2.75%.
The time columns show savings relative to M29. Negative values indicate
longer execution in M30.

| Workload | Time saved, run 1 | Time saved, run 2 | Instructions saved |
| --- | ---: | ---: | ---: |
| Boyer | 3.15% | 1.99% | 3.23% |
| Decrypt | -4.79% | -0.45% | 0.08% |
| DeltaBlue | -0.87% | -0.87% | 2.21% |
| Earley | 5.34% | 0.99% | 0.41% |
| Encrypt | -8.33% | -0.52% | 1.15% |
| NavierStokes | 0.94% | 1.41% | 2.29% |
| RayTrace | 2.01% | 2.69% | 2.51% |
| RegExp | -3.98% | 0.69% | 0.38% |
| Richards | 3.55% | 4.59% | 6.14% |
| Splay | 4.17% | -1.74% | 8.79% |

The geometric mean time fell 0.21% and 0.89% across the two rounds.
M30 took 160.67× and 158.28× the time of Node.js, compared with 161.01×
and 159.71× for M29 in the same runs. Some workloads slowed down in
both rounds. DeltaBlue, Encrypt and Decrypt warrant further profiling.
The small changes and batch variability on a shared machine provide
little evidence for a general speedup beyond the targeted loops.
