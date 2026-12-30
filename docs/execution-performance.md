# M37 execution performance

The interpreter, JIT and linked AOT are still far from V8 on the ten
v7 workloads. The largest gaps occur in object-heavy JavaScript. Results
for a small group of numeric, call and regular-expression microbenchmarks
do not predict the cost of those applications.

[Raw measurements](reports/m37-bench.json) · [Release checks](release-checks.md#m37-coverage)
· [Test262](test262-conformance.md) · [M36 baseline](jit-arrays.md)

## Warm execution time relative to V8

Each entry is the geometric mean of individual workload time ratios to
default Node.js. Smaller is faster. A ratio of 2 means twice the time.
The last column is Node.js with its JIT disabled, also divided by default
Node.js. For example, the interpreter still takes about 4.8 times as long
as JIT-disabled Node.js on v7.

| Group | Cases | Interpreter | JIT | Linked AOT | Node --jitless |
| --- | ---: | ---: | ---: | ---: | ---: |
| arrays | 3 | 4.95× | 3.20× | 3.46× | 31.11× |
| functions | 4 | 1.76× | 2.64× | 3.09× | 66.29× |
| loops | 3 | 3.19× | 2.79× | 2.22× | 23.30× |
| micro | 9 | 0.52× | 0.64× | 0.56× | 16.48× |
| objects | 3 | 2.41× | 2.86× | 3.08× | 40.17× |
| v7 | 10 | 62.41× | 45.97× | 50.15× | 13.04× |

![Warm v7 time ratios for the interpreter, JIT and linked AOT on a logarithmic scale](reports/m37-v7.svg)

All five engines ran the same script for each case. The full group of 32
ran three times in fresh processes on a shared dual-socket Intel Xeon Gold
6226R Linux machine. Node.js was v22.17.1 with V8 12.4.254.21-node.27.
A worker pinned each workload to one logical CPU, rotated the initial
engine order by case and reversed it on successive runs. The release check
ran concurrently on a disjoint set of CPUs. Host load and clock frequency
varied, so avoid treating small differences as stable wins.

The [driver](../scripts/bench-modes.py) times one first call, warms up
for at least 300 ms and two calls on v7 or 1,000 ms and 19 calls on
the smaller cases, then times seven batches of at least 180 ms each.
Divide each batch's elapsed milliseconds by its call count, take the
median of the seven, then take the median across three processes for
each engine and case. The timed loop includes the clock check. Warm times
exclude process startup, initial setup, AOT compilation and linking.
The JSON also records wall time, first call, warm-up, every batch,
script hashes and the separate AOT build costs. Late JIT compilation,
deoptimization and collection inside a timed batch count toward it.
The v7 results use the suite's setup, run and teardown functions.
They are times per invocation, independent of the historical suite score.

## What changed

- The [interpreter](../crates/js-vm/src/interp/numeric.rs) caches loop plans
  derived from verified bytecode. It can dispatch an operation across up to
  [32 elements](../crates/js-vm/src/interp/numeric/strips.rs) at a time,
  handle short tails and follow [numeric branches](../crates/js-vm/src/interp/numeric/flow.rs).
  It preserves the order of accumulator updates. This path runs without Cranelift.
- [JIT and AOT loop lowering](../crates/js-codegen/src/trace/mod.rs)
  share guards, exact step accounting and live register analysis at resume
  points. The object file carries loop entry addresses. The
  [runtime ABI](aot.md#runtime-contract) gives generated code temporary
  access to unshared local slots. Shared bindings stay under VM control.
- [Guarded reductions](../crates/js-vm/src/interp/fold.rs) validate
  current functions, prototypes, field descriptors and captures before
  eliding calls or short-lived objects. [Simple constructors](../crates/js-vm/src/interp/new_call.rs)
  recheck live arguments before allocation. Numeric recursion computes
  the [step cost](../crates/js-vm/src/interp/recursion.rs) in advance
  and evaluates the arithmetic in source order.
- [Short native methods](../crates/js-vm/src/interp/native/direct/method.rs)
  can reuse a warmed target for one directly returned read-only call.
  A miss discards speculative results. Changed getters, replacement
  built-ins, coercion and unsupported receiver layouts use ordinary execution.
- [RegExp filtering](../crates/js-vm/src/regex/filter.rs) rejects inputs
  missing a mandatory literal. Captures and assertions still require
  matching. Property and call caches keep the general path available
  for changes of receiver, prototype, realm or target.

The array cross-check in the JSON contains the source and output hashes.
All 9,728 lines agreed with Node.js in the interpreter, JIT at thresholds
1 and 16, and linked AOT. Across 45 scripts, 17,656 paired
step limits against M36 produced the same exit codes and standard output.
At a budget of 8,940 the closure test reported a different source column
in JIT and AOT. The parser now records the opening parenthesis of the
arrow function at column 63 in place of a dummy span at column 1.
Both versions succeed at 8,945. The raw report retains both diagnostics.
Another 2,443 comparisons on six of these scripts checked
step limits, completion values and diagnostics against a development build
before the live-register and compact nested call changes. Those checks
used the same budgets for both builds, including just below and at the
first successful step count. The linked compatibility probe ran objects
referencing runtime v8, v9 and v10 on the v10 host.

## Peak memory on repeated submissions

The [REPL driver](../scripts/bench-repl.py) submits a fresh closure to
one realm at a time and checks every result. With 1,000 and 8,000
submissions respectively, median peak RSS over three processes was
14,444 and 14,456 KiB for the interpreter, and 22,680 KiB at both counts
for first-call JIT. At 8,000 submissions that is 384 KiB more than M36
for the interpreter and 1,236 KiB more for JIT. This is a cost of the
current build. Two peak measurements cannot establish a long-term memory
bound. The [raw samples](reports/m37-bench.json) include the M36 reference.

```bash
python3 scripts/bench-repl.py --baseline /path/to/m36/justscript --candidate target/release/justscript \
  --counts 1000 8000 --samples 3 --closures
```

## Changes from M36

The reference CLI matches the SHA-256 recorded for the
[M36 binary](reports/m36-bench.json). Each case used the same CPU and
source in both versions for a given measurement. We ran three paired
rounds, in M36 then M37 order, reversed in round two. Each cell uses the
median of three M37/M36 ratios, minus one. The last row uses the geometric
mean of workload ratios before subtraction. Negative values mean less work
or less time.

The first three columns compare warmed milliseconds. The last three
compare retired user-mode instructions for four calls in a fresh process
including startup, setup, any JIT compilation and teardown. The AOT worker
was already compiled and linked. These fixed-work counts cannot directly
predict steady-state throughput.

| v7 | Time, interp. | Time, JIT | Time, AOT | Instructions, interp. | Instructions, JIT | Instructions, AOT |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Boyer | -51.9% | -46.2% | -56.4% | -48.3% | -31.9% | -47.0% |
| Decrypt | -71.7% | -8.6% | -60.3% | -73.0% | -22.0% | -69.8% |
| DeltaBlue | -40.2% | -11.8% | -46.1% | -40.0% | -5.3% | -32.9% |
| Earley | -25.6% | +1.3% | -27.6% | -27.0% | -0.8% | -25.7% |
| Encrypt | -72.4% | -30.3% | -57.3% | -73.8% | -6.2% | -70.2% |
| NavierStokes | -89.1% | -66.3% | -92.2% | -86.3% | -27.5% | -89.5% |
| RayTrace | -38.1% | -28.9% | -65.3% | -49.0% | -18.8% | -57.5% |
| RegExp | -77.2% | -66.0% | -70.6% | -72.6% | -63.0% | -71.4% |
| Richards | -31.8% | -29.8% | -31.2% | -36.4% | -7.0% | -26.2% |
| Splay | -26.6% | -39.3% | -4.1% | -27.2% | -18.6% | -22.0% |
| Geometric mean | -59.2% | -36.5% | -58.5% | -58.8% | -22.6% | -57.9% |

All 30 fixed-work instruction counts fell. Earley JIT was the only positive
warm-time median in the main comparison (+1.3%). A separate nine-pair
check pinned to logical CPU 2 measured 60.33 ms for M36 and 53.25 ms
for M37, with a median paired change of −11.25%. Five more pairs of
32 calls on logical CPU 3 used 9.25% fewer instructions. The slowdown
did not repeat consistently. The host was shared in both checks. The
main table retains the original observation.

## Native calls into the VM

A diagnostic build of the same source counted helper requests separately
from execution time. For each workload we subtracted a process with
`--calls 0` from one with `--calls 3`, then divided the difference by
three. This estimates requests per invocation over the first three calls,
including early specialization. Setup can differ between runs, especially
for workloads that mutate the heap. These counts come from separate
processes from the cycle samples below.

| Workload | JIT requests | AOT requests | Two most frequent opcodes at JIT frame execution | JIT step dispatches |
| --- | ---: | ---: | --- | ---: |
| Boyer | 4,351,388 | 4,557,871 | GetGlobal 1,314,610, Instanceof 491,489 | 11,323 |
| Decrypt | 1,520,539 | 1,822,741 | GetGlobal 72,308, PrepareMemberRef 48,526 | 3,586 |
| DeltaBlue | 146,013 | 444,039 | LdaConst 10,308, GetNamedProp 9,262 | 4,119 |
| Earley | 190,805 | 198,645 | LdaUpvalue 47,015, GetGlobal 31,610 | 13,388 |
| Encrypt | 41,619 | 74,040 | GetGlobal 3,789, PrepareMemberRef 1,597 | 2,546 |
| NavierStokes | 287,262 | 293,752 | LdaUpvalue 126,400, GetProp 14 | 5,490 |
| RayTrace | 1,166,009 | 1,222,622 | GetNamedProp 141,393, GetGlobal 102,150 | 39,222 |
| RegExp | 317,493 | 485,234 | GetNamedProp 88,292, LdaUpvalue 43,000 | 17,234 |
| Richards | 298,476 | 373,462 | LdaConst 44,022, LdaThis 38,383 | 437 |
| Splay | 68,871 | 73,209 | LdaConst 47,740, DefineDataProperty 10,080 | 5,229 |

The diagnostic build increments one counter by request before
[ABI dispatch](../crates/js-codegen/src/abi.rs), one by opcode before
[FrameHost::execute](../crates/js-vm/src/interp/native.rs) tests
`frame_operation` for a stored module, and one at each
[interpreter step fetch](../crates/js-vm/src/interp/dispatch.rs).
The raw JSON stores both input hashes, both sets of counters and the
separate diagnostic binary hashes under `opcode_counts`. There is no
counter instrumentation in the timed binaries.

These columns have different scopes. For example, a property helper can
route an operation to the frame. A frame can finish a load without a
full interpreter step. Steps can also come from a nested interpreted
call. One count cannot be subtracted from another to compute a miss
rate. In Boyer, frequent global reads make binding validation worth
measuring even with few full steps. In RayTrace, about 36,543 of
39,222 JIT step dispatches per call were indexed writes (`SetProp`).
For RegExp, about 13,610 of 17,234 were literal construction (`NewRegex`).
Any reuse must preserve the distinct identity and `lastIndex` of each
JavaScript RegExp object.

## Sampled bottlenecks and next work

The profiler sampled user cycles every 140,000 events over a separate
12-call process for each workload and mode. The report retains the top 20
symbols by self time. These percentages include startup and JIT compilation.
Generated code may lack symbol names. Percentages in different processes
cannot be added together.

| Workload and mode | Sampled self time | Next experiment |
| --- | --- | --- |
| Boyer JIT | 10.64% interpreter step, 6.15% frame execution helper, 5.38% property lookup | Count calls back into the VM by opcode. Test guarded global reads and ordinary object checks first. |
| DeltaBlue JIT | 7.78% interpreter step, 5.90% optimized function helper | Keep receiver and local values across adjacent guarded operations. Recheck prototype invalidation. |
| Richards JIT | 9.48% interpreter step, 8.47% named lookup | Measure stable property loads and method calls per task dispatch. |
| RayTrace AOT | 10.17% interpreter step, 7.64% property cache access | Pass a guarded receiver between the lookup and the next call. Test mutation during argument evaluation. |
| Earley JIT | 6.02% interpreter step, 5.85% Cranelift verifier | Separate code generation time from closure creation and dispatch. |
| RegExp JIT | 9.21% regex tape execution, 5.41% character tests, 4.87% lazy-state insertion | Profile character classes and state transitions with full capture, replacement and Unicode tests. |
| Encrypt JIT | 12.61% Cranelift verifier, 10.01% dominator computation | Measure compile cost against call count before widening trace admission. Retain verification. |
| Decrypt JIT | 9.26% numeric control flow, 6.80% interpreter step | Track exits and re-entry in numeric loops with branches. |
| NavierStokes interpreter | 38.67% batched numeric loop, 31.60% dispatch | Identify remaining scalar blocks and loop tails. |
| Splay JIT | 10.76% object tracing, 6.22% marking visitor | Measure live graph size and collection frequency before changing memory policy. |

## Reproduction

Use the repository toolchain and a host C linker. The commands below use
Linux, lld, Node.js and access to user-space perf events. Run from the
workspace root. Choose available CPU numbers on a different machine or
omit the CPU list for sequential execution.

```bash
cargo build --release --locked -p js-cli --features jit,aot --bin justscript --example bench_host
python3 scripts/bench-modes.py --ldflags=-fuse-ld=lld \
  --groups v7 micro arrays loops objects functions --modes interpret jit aot node jitless \
  --cpus {16..30} --runs 3 > warm.json
python3 scripts/bench-modes.py --ldflags=-fuse-ld=lld --groups v7 --modes interpret jit aot \
  --cpus {16..25} --calls 12 --profile > profile.json
python3 scripts/bench-modes.py --ldflags=-fuse-ld=lld --groups v7 --modes interpret jit aot \
  --cpus {16..25} --calls 4 --stat > fixed.json
```

For paired runs pass `--cli` and `--host` for the matching binaries
of each version. Keep the same mode list and CPU assignment. The warm
pairs used `--groups v7 --modes interpret jit aot --cpus {0..9}` with
one run per invocation. Repeat with the order above. For a narrower
profile add `--only DeltaBlue Richards`. Record the group and order when
comparing results. Use [the release gate](release-checks.md) for correctness
and the [latency driver](performance-regressions.md) for cold CLI regressions.

## Warm milliseconds per invocation

| Group | Workload | Interpreter | JIT | Linked AOT | Node | Node --jitless |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| arrays | compound | 0.4891 | 0.2903 | 0.3863 | 0.0932 | 3.0167 |
| arrays | countdown | 0.7792 | 0.3774 | 0.4536 | 0.1403 | 4.2558 |
| arrays | paired | 0.4688 | 0.4412 | 0.3504 | 0.1129 | 3.4615 |
| functions | capture | 0.0728 | 0.1190 | 0.2123 | 0.1185 | 3.6000 |
| functions | construct | 0.1644 | 0.3766 | 0.2980 | 0.0598 | 7.2963 |
| functions | layouts | 0.2507 | 0.1860 | 0.2510 | 0.1127 | 4.5750 |
| functions | methods | 0.1510 | 0.2734 | 0.2671 | 0.0584 | 7.5000 |
| loops | branch | 0.3949 | 0.4147 | 0.2456 | 0.1347 | 2.2346 |
| loops | dense | 0.5902 | 0.3805 | 0.4018 | 0.2118 | 5.0270 |
| loops | store | 0.7692 | 0.7660 | 0.6124 | 0.1942 | 6.2414 |
| micro | array | 0.4932 | 0.6689 | 0.7043 | 0.9836 | 15.3333 |
| micro | closure | 0.8333 | 1.3431 | 0.8411 | 3.6000 | 17.6364 |
| micro | fields | 0.7431 | 0.7725 | 0.3863 | 0.8035 | 15.7500 |
| micro | fixed | 0.3838 | 0.3327 | 0.4227 | 0.4534 | 18.0000 |
| micro | method | 0.1982 | 0.1965 | 0.2334 | 0.2262 | 12.7333 |
| micro | numeric | 1.0714 | 0.8981 | 0.6923 | 0.7407 | 22.7778 |
| micro | polymorphic | 1.0601 | 0.9326 | 0.9538 | 0.8219 | 22.4444 |
| micro | recursive | 0.9626 | 1.0588 | 0.7593 | 2.4324 | 23.2500 |
| micro | regexp | 0.1247 | 0.4467 | 0.4839 | 2.4737 | 8.2727 |
| objects | dispatch | 0.2339 | 0.3327 | 0.3261 | 0.0583 | 5.3235 |
| objects | inherited | 0.1678 | 0.2521 | 0.1701 | 0.0692 | 1.6364 |
| objects | twoMethods | 0.3854 | 0.3007 | 0.5678 | 0.2676 | 8.0435 |
| v7 | Boyer | 1553.0000 | 984.0000 | 1067.0000 | 9.1500 | 115.5000 |
| v7 | Decrypt | 441.0000 | 235.0000 | 324.0000 | 8.3043 | 269.0000 |
| v7 | DeltaBlue | 113.5000 | 78.6667 | 99.0000 | 0.2939 | 12.6667 |
| v7 | Earley | 105.5000 | 136.5000 | 86.6667 | 0.7660 | 7.2800 |
| v7 | Encrypt | 17.6364 | 9.1905 | 15.9167 | 0.4820 | 15.5000 |
| v7 | NavierStokes | 152.0000 | 46.7500 | 48.0000 | 12.2941 | 280.0000 |
| v7 | RayTrace | 418.0000 | 352.0000 | 303.0000 | 3.7200 | 63.2500 |
| v7 | RegExp | 646.0000 | 705.0000 | 703.0000 | 32.3333 | 86.6667 |
| v7 | Richards | 66.3333 | 68.0000 | 65.6667 | 0.4380 | 6.2414 |
| v7 | Splay | 30.1667 | 31.0000 | 42.0000 | 2.4800 | 4.4200 |
