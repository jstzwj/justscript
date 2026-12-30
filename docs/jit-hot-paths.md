# M34 hot calls and RegExp search

M34 addresses the [M33 polymorphic slowdown](jit-values.md) and two
expensive operations in the v7 suite. The JIT can forward arguments through
an ordinary method wrapper. All modes share an ordered RegExp search.
The [benchmark report](reports/m34-bench.json) includes the input digests,
individual measurements, counters and additional same-core runs.

## Conditional calls

```js
function up(n) { return n + 1 }
function down(n) { return n - 1 }
function mix(n) {
    let sum = 0;
    for (let i = 0; i < n; i++) {
        let f = i & 1 ? up : down;
        sum = f(sum);
    }
    return sum;
}
mix(20000);
```

The [first-tier compiler](../crates/js-codegen/src/lower/emit/inline.rs)
can emit both short numeric bodies. Previously the second arm needed
another guard and another set of argument loads. Now the two branches
share those reads and a single request to the VM. The
[guard](../crates/js-vm/src/interp/native/direct.rs) checks the function
actually in the call register after argument evaluation. It validates the
code and warmed target, charges the selected body and returns the arm and
poll flag. Only unboxed numbers cross the guard. The result and next PC
are visible before a deferred GC poll. A miss executes the original call.

For this loop, the JIT can also test an integer bitwise result directly,
renew a loop binding without a full interpreter step and group a binding
write with the next two local reads. Captured bindings still get fresh
cells. A conversion that might run JavaScript takes the ordinary VM path.
The [bytecode predicates](../crates/js-bytecode/src/fusion.rs) keep
bitwise truth tests out of optimizations that require an ordered bound.

The polymorphic case in [bench-regions.py](../scripts/bench-regions.py)
ran six times per build, once in each ordering of the archived M32 and
M33 binaries and the M34 candidate on one core. M34 won all six rounds.
The median reduction in elapsed time per pair was **14.22% versus M33**
and **12.11% versus M32**. M33 was 2.45% slower than M32 in this run.
The [original comparison](reports/m33-bench.json) measured 7.14%.
Twelve checked calls including compilation used 10.94% fewer user
instructions than M33.

## Forwarding a method call

```js
function Point() { this.init.apply(this, arguments) }
Point.prototype.init = function (x, y) { this.x = x; this.y = y };
let total = 0;
for (let i = 0; i < 2000; ++i) total += new Point(i, 7).y;
total;
```

The [forwarding plan](../crates/js-vm/src/jit/function/forward.rs)
recognizes an ordinary function whose only action is this call, optionally
returning its result. It needs simple parameters and a direct call with
enough stack, step and polling capacity. It reads the live method from an
own data property or the immediate ordinary prototype. The method must
belong to the same code and realm and inherit the original unshadowed
`Function.prototype.apply`. The method runs with the actual closure's
captures and a borrowed argument slice. It must already have optimized
code that can finish without calling back into JavaScript.

This skips the wrapper frame, arguments object and builtin invocation.
The wrapper costs seven bytecodes when returning the value and eight
when discarding it, in addition to the child. The VM accounts for the
builtin and inner call and return polling ticks. Guard failures leave
the original path available. Success has no fallible work after the
child commits. Constructors still use the current prototype and respect
explicit object returns.

Run the example with `--mode jit --jit-stats`. A successful wrapper
increments `forwarded_calls` and `frame_elisions` on the wrapper.
It can also increment `resident_calls`. The optimized child counts its
own `function_entries` and frame elisions. Adding these counters would
double count transfers. After subtracting setup, three RayTrace calls
recorded **149,899 forwarded calls**, 209,160 resident calls and
359,084 frame elisions. Eight function bailouts still occurred.

## Ordered RegExp search

In a whole-process cycle profile of M33, `run_from_tape` and `add_lazy`
accounted for 32.37% and 20.21% of self samples. Trying each possible
start independently repeated work on the same suffix. The
[matcher](../crates/js-vm/src/regex/vm.rs) now adds later starts at
lower priority in one ordered Pike simulation. A thread carries its
start offset. At each input position only the first thread at a program
counter needs to continue. A match removes lower-priority alternatives,
while earlier threads can still complete a preferred or longer match.
A required first character can be tested before inserting a thread.

For eligible patterns this bounds search work by the input length times
the program size. Capture recovery still replays the chosen start and
checks the interval, with a full capture VM as fallback. Backreferences
and lookarounds retain the backtracking engine. Both engines restrict
sticky searches to a single origin, avoiding repeated suffix scans in
`split`. The per-thread decoded tape cache also checks the GC reclamation
counter before reusing a buffer identity.

RegExp recorded 158,940 optimized argument evaluations and zero optimized
function entries after setup. The speedup comes primarily from the shared
matcher. In a separate three-call process, execution time excluding
compilation fell 74.14% in the interpreter and 75.78% in JIT mode.
RayTrace fell 40.98% in JIT mode and took 1.47% longer in the interpreter.
These are single observations for attribution.

## Reproduction

```bash
cargo build --locked --release -p js-cli --features jit,aot
scripts/bench-traces.py --cli target/release/justscript --group functions --require-resident
scripts/bench-traces.py --cli target/release/justscript --group v7 --require-traces --require-functions
scripts/bench-traces.py --node node --group v7
scripts/bench-regions.py --baseline "$M33" --candidate target/release/justscript --node node
```

Use the archived M33 executable for `M33`. Both source snapshots have the
same Git HEAD. The source and executable hashes in the reports distinguish
them. The [M33 measurement method](jit-values.md#measurement-method)
defines warm-up, seven timed batches, setup subtraction and the fixed-work
`perf stat` commands. The three-call count includes startup and compilation.
Subtracting that count from a separate six-call process estimates the work
of calls four through six. Positive percentages below mean a reduction
from M33. A negative value means more time or instructions.

## Timings and instruction counts

These are the original two rounds on the shared x86-64 Linux host.
The second round swaps the CPU sets for the two JustScript builds.
Resident calls are the difference between setup plus three calls and
setup alone, without teardown.

| Case | Time saved | Swapped | Three-call instructions saved | Calls 4–6 instructions saved | Resident calls |
| --- | ---: | ---: | ---: | ---: | ---: |
| Richards | 36.18% | 0.52% | -0.09% | -0.15% | 45,556 |
| DeltaBlue | 13.08% | 0.55% | -0.28% | -0.36% | 144,809 |
| RayTrace | 39.50% | 44.15% | 37.40% | 41.68% | 209,160 |
| NavierStokes | 10.15% | 3.89% | 0.56% | 0.76% | 0 |
| Splay | 3.47% | 2.51% | 0.16% | 0.12% | 4,032 |
| Earley | -1.73% | -1.10% | 0.21% | 0.13% | 25,873 |
| Boyer | -1.22% | -1.46% | -0.08% | -0.10% | 878,421 |
| RegExp | 76.69% | 76.14% | 80.81% | 83.43% | 0 |
| Encrypt | 6.25% | 3.23% | 0.55% | 1.29% | 1,577 |
| Decrypt | 7.00% | 5.75% | 1.29% | 1.42% | 3,646 |
| Geometric mean | 24.41% | 19.41% | 19.29% | 21.09% | — |

### Same-core comparison

Some cases changed markedly when the binaries exchanged cores.
The `same_core` section in the [report](reports/m34-bench.json)
repeats each workload in the order M33, M34, M34, M33 with a fixed CPU
per case. The v7 geometric mean fell 15.06% and 18.60% in those pairs,
or **16.85%** combined. The same comparison gives **76.42%** less time
for RegExp and **41.12%** less for RayTrace. These two improvements
also appear in the instruction counts. Timing all ten workloads gives
each an equal weight, independent of the length of a single invocation.

For the two original rounds, taking each workload's median from five
Node.js 22.17.1 processes gives M34 / V8 elapsed time ratios of
114.05 and 109.74, compared with 150.87 and 136.16 for M33.
Using three additional Node processes in the same-core experiment gives
99.11 for M34 and 119.19 for M33. The reference V8 version is
`12.4.254.21-node.27`. These are ratios for this suite on this host.
They include the effects of scheduling and GC.

A slow Decrypt observation (599 ms against 349 ms) in the first
same-core pair affected its group average. All pairs remain in the
report. The `sensitivity` section repeats five variable or slower cases
four more times with alternating order. Median time saved was 5.31%
for Decrypt, approximately zero for Boyer, −0.27% for Richards, −1.31%
for Earley and −2.49% for DeltaBlue. The last case was slower in all
four pairs. Its property handling and dispatch costs warrant closer study.

### Other calls and memory

| Case | Time saved | Swapped | Three-call instructions saved | Calls 4–6 instructions saved | Resident calls |
| --- | ---: | ---: | ---: | ---: | ---: |
| methods | 1.63% | 49.28% | -0.65% | -0.75% | 82,561 |
| layouts | -92.70% | 47.85% | -1.42% | -1.65% | 87,695 |
| construct | -72.03% | 44.85% | 1.62% | 1.78% | 87,695 |
| capture | -90.94% | 48.76% | -1.08% | -1.33% | 95,999 |
| Geometric mean | -57.97% | 47.71% | -0.38% | -0.48% | — |

The function group reversed direction with the core swap. For example,
`layouts` ran in 7.15 ms on one core and 13.57 ms on the other even
with the same M33 binary. Four additional alternating same-core pairs
reduced time by 2.28% using the median ratio per case. A separate
same-core repeat reduced it by 2.01% and 2.00%. Fixed-work instructions
increased slightly. There is little evidence of a broad function speedup.

The nine region microbenchmarks saved 2.16% and 2.91% in two orders.
At 512 distinct REPL submissions, median peak RSS increased from
43,928 to 44,120 KiB with 200 calls per script and from 39,904 to
40,108 KiB with 600 calls. Short fresh processes were sensitive to
CPU choice. At 300 method calls M34 was 1.58% faster on one core and
1.44% slower on another. At 300,000 calls it was 0.86% and 1.68%
slower. These measurements give no consistent startup improvement.

## Correctness and remaining work

- The [release run](release-checks.md) includes a default-threshold
  forwarding check. All 202 linked cases agreed across three modes.
  Test262 status digests agree with M33 in all six profiles. Every
  [M19 and M28 regression check](performance-regressions.md) passed
  in three runs.
- The [call-site tests](../crates/js-engine/tests/call_sites.rs)
  cover live target replacement, bound functions, proxies, coercion,
  captured loop bindings, changed closures, shadowed `apply`, inherited
  setters, getters that throw, and constructor returns. For ten programs
  at 5,141 step budgets, exit status, stdout and stderr matched M33.
  A further 5,120 mixed input rows matched Node in the interpreter, JIT
  at thresholds 1 and 16, and linked AOT.
- The [RegExp tests](../crates/js-vm/src/regex/vm/tests.rs) compare
  ordered and sticky search with the full capture VM on 20 patterns,
  129 inputs and every possible start. They include long failing searches
  and exercise sticky backtracking separately. An additional 13,068
  `exec` and `split` output rows matched M33 across all three modes.
  The report keeps the seven pre-existing differences from Node in
  `regex_check.different_rows`. Six involve Unicode `lastIndex` inside
  a surrogate pair. One involves a multiline anchor after a carriage
  return.
