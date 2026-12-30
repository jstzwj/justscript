# M36 numeric arrays and loop compilation

M36 extends the [adaptive JIT](jit-traces.md). The compiler recognizes
counter updates in loop conditions, two array outputs and compound
assignments with saved keys. The same bytecode rules apply to user
scripts and the v7 workloads.

## Inspect a loop

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --jit-stats eval \
  'function pair(a,b,n){while(--n>=0){a[n]+=1;b[n]=n}return n}
   let a=new Array(2000).fill(1),b=new Array(2000).fill(0);
   for(let i=0;i<16;i++)pair(a,b,0);
   pair(a,b,2000)+a[0]+a[1999]+b[1999]'
```

The result is `Integer(2002)`. The setup calls warm the function
without executing the loop body. The first trip supplies feedback.
The remaining 1,999 native trips commit 3,998 writes. The
[release check](../scripts/check-release.py) requires the result and
a positive `trace_stores` count. Each committed store contributes one
to this counter. No property cache probe is needed for those writes.

## What can stay in native code?

- [Loop selection](../crates/js-bytecode/src/trace.rs) checks the
  counter, comparison, bound, exit and back edge. For a prefix update
  such as `--n`, the update belongs to the condition. On normal exit,
  the ordinary JIT evaluates the final failing condition once. On a
  speculative failure it can replay from before the update. The
  optimized loop accounts for every executed bytecode in a complete
  iteration.
- The [plan](../crates/js-codegen/src/trace/mod.rs) tracks up to
  32 bindings, 24 temporary registers and saved keys combined, four
  array slots and 144 instructions. It can ignore a binding's incoming
  value if the first use always overwrites it. The VM still verifies
  initialization and mutability. This admits a local declared with
  `var` and initialized inside the loop.
- The [VM](../crates/js-vm/src/jit/trace.rs) maps read-only aliases
  onto one physical borrow. It rejects aliases involving writes. Each
  backing store is borrowed once and remains rooted until the call
  returns. Temporary lists fit on the stack at the four-array limit.
  No pointer survives a callback or collection.
- The [Cranelift emitter](../crates/js-codegen/src/trace/emit.rs)
  checks that an index is integral and fits i32. Sign extension and an
  unsigned bounds test reject negative and out-of-bounds indices. The
  element must be an existing numeric value. Compound assignments save
  the checked index across the read and write. Bitwise inputs with
  magnitude below 2⁶³ truncate toward zero and use the low 32 bits.
  Other inputs, including NaN and infinities, return to ordinary
  conversion.
- Up to two writes can be pending. Both must execute on every complete
  trip. Later reads from the same output array exclude the loop. Stores
  commit in source order after the final guard. A hole, setter, failed
  conversion or integer widening discards the partial iteration. The
  recovery state includes locals, register tags, saved keys and the
  remaining budget. The [tests](../crates/js-engine/tests/jit_traces.rs)
  include a setter that inspects the first write and throws during the
  second.

## Reproduce the comparison

```bash
scripts/bench-traces.py --cli target/release/justscript --group arrays --require-traces
scripts/bench-traces.py --cli target/release/justscript --group v7 --require-traces --require-functions
MIMALLOC_ALLOW_THP=0 scripts/bench-traces.py --cli target/release/justscript --group v7
scripts/bench-traces.py --node node --group v7
```

Run the timing commands against the archived M35 and M34 builds without
the M36 coverage checks. The [raw report](reports/m36-bench.json)
records binary and source digests. The driver checks completed writes
separately by subtracting setup from setup plus three calls.

| Case | Native iterations after setup | Committed writes after setup |
| --- | ---: | ---: |
| Encrypt | 113,444 | 113,444 |
| Decrypt | 2,051,955 | 2,051,955 |
| NavierStokes | 2,544,773 | 2,783,162 |
| countdown | 89,999 | 89,999 |
| paired | 89,999 | 179,998 |
| compound | 89,999 | 89,999 |

### Three regressions from M35

On a shared Linux x86-64 host each workload used the same logical CPU
for all builds. The order varied between trials. Every process ran
seven warm batches of at least 180 ms. Each time column is the median
of four process medians. Savings use the median of the four matched
time ratios, so the displayed times need not divide to the reported
percentages. Positive savings mean less time or work in M36.

| Default CLI configuration | M34 ms | M35 ms | M36 ms | Time saved vs M34 | Time saved vs M35 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Encrypt | 27.00 | 28.25 | 15.15 | 38.02% | 42.03% |
| Decrypt | 478.00 | 476.50 | 265.50 | 45.05% | 43.95% |
| NavierStokes | 215.50 | 173.25 | 84.17 | 58.70% | 53.95% |

M36 finished faster than both previous builds in each of the four
trials per workload. The geometric mean time saving against M35 over
these three workloads was **46.91%**. The default timing series covers
only these three workloads.

### Isolating compiler changes

Both further timing series set `MIMALLOC_ALLOW_THP=0` for all processes.
The first used four matched trials for the three primary cases and two
for each other case. The repeat limited concurrent v7 workloads to
three and used two matched trials per case, reversing the order. The
last column uses a separate fixed-work measurement against M35.

| Case | Time saved | Repeat | Instructions saved in calls 4–6 |
| --- | ---: | ---: | ---: |
| Richards | -3.57% | -10.96% | 0.00% |
| DeltaBlue | -21.42% | -23.07% | 0.00% |
| RayTrace | 29.03% | -56.53% | 0.01% |
| NavierStokes | 67.90% | 71.61% | 66.05% |
| Splay | -31.12% | 39.35% | 0.12% |
| Earley | -13.43% | 6.99% | 0.05% |
| Boyer | 14.13% | -4.91% | 0.00% |
| RegExp | -19.56% | -13.87% | 0.01% |
| Encrypt | 53.30% | 54.93% | 61.26% |
| Decrypt | 56.50% | 39.24% | 62.47% |
| **Geometric mean** | **21.50%** | **19.66%** | **25.99%** |

Across the three additional array cases, the geometric mean savings
were 91.21% in time and 89.45% in instructions for calls four to six.
The three older loop tests used 0.23% more instructions in aggregate.
The single dense read and store cases were each within 0.01% of M35.
Other workloads showed considerable timing noise. Richards, DeltaBlue
and RegExp were slower in both allocator-controlled series despite
little change in their instruction counts. They need further checks
on an idle host. For the ten listed cases the elapsed time ratio
against three Node.js 22.17.1 samples per case was about 86× in the
first series and 71× in the repeat. The processes used different CPUs.

For fixed work, append this driver to the relevant `programs()` result
from [bench-traces.py](../scripts/bench-traces.py).

```js
for (var loop = 0; loop < 3; loop++) __case.run(); __case.TearDown();42;
```

```bash
MIMALLOC_ALLOW_THP=0 perf stat -e instructions:u -- target/release/justscript \
  --mode jit --max-steps 30000000000 --jit-stats run case.js
```

Subtract this count from a second process running six calls to estimate
calls four to six. Each count comes from one measurement. Later compilation
and GC can affect the difference. The ten-case geometric mean reduction
including startup, compilation and the first three calls was 15.11%.

## CLI memory policy

The [CLI](../crates/js-cli/Cargo.toml) enables mimalloc's `no_thp`
feature. On Linux and Android the allocator skips explicit
`MADV_HUGEPAGE` requests from startup. The kernel retains its policy.
Embedded users still choose their allocator. On this Linux host with
`madvise` policy, both default processes reported `THP_enabled: 1`.
After a REPL evaluation, M35 had one mapping with the `hg` flag and
M36 had zero. `MIMALLOC_ALLOW_THP=0` can still disable transparent huge
pages for the process. Setting it to 1 does not restore the compiled-out
requests. An earlier trial using only a process flag still showed
occasional long kernel stalls.

The following measurements include startup, six calls and teardown
per process on one CPU. The runner alternated configurations and
captured child CPU time with `getrusage`. The range is maximum minus
minimum elapsed time. DeltaBlue used six processes per configuration
and Splay used three. These small samples describe this host under
memory pressure.

| Case | Build | Default median elapsed | Default range | Median kernel time | Median elapsed with THP disabled |
| --- | --- | ---: | ---: | ---: | ---: |
| DeltaBlue | M35 | 0.895 s | 0.533 s | 0.258 s | 0.393 s |
| DeltaBlue | M36 | 0.421 s | 0.198 s | 0.024 s | 0.401 s |
| Splay | M35 | 9.117 s | 5.264 s | 5.522 s | 2.092 s |
| Splay | M36 | 2.170 s | 0.673 s | 0.367 s | 2.305 s |

## Validation and limits

- The [release checks](release-checks.md) passed. All 202 linked
  cases and 99,565 Test262 runtime statuses agreed across the tested
  configurations. The existing Test262 failures and skips remain.
- Seven programs matched M35 at all 8,898 positive budgets through
  first success. Exit status, stdout and stderr matched. Another
  9,728 rows of array results matched Node.js, M35 JIT, M36 interpreter,
  M36 JIT at thresholds 1 and 16, and M36 linked AOT. Numbers were
  compared by bit pattern with NaNs canonicalized.
- Both default runs of [bench-regressions.py](../scripts/bench-regressions.py)
  passed the M19 and M28 limits with 15 samples. Of four extra runs
  with THP disabled, the first two exceeded the 3% numeric control
  budget against M28 by recording slowdowns of 139.76% and 6.20%.
  A numeric rerun overlapped part of the second check on CPU 30.
  The subsequent 15- and 31-sample checks passed. All trials are
  retained. On CPU 20 a separate 60-process rotation measured median
  elapsed times of 9.91 ms for M28, 9.85 ms for M35 and 9.79 ms for
  M36. M35 and M36 each used about 20.95 million instructions.
- Short calls show mixed results. At threshold 16 the 42-call script
  took 3.87% longer and the 300,000-call script took 1.08% less time.
  With THP disabled, median peak RSS for 512 REPL submissions at
  200 calls each rose from 26,288 to 26,600 KiB. At 600 calls each
  it fell from 29,972 to 29,948 KiB.
