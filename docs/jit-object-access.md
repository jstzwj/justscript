# M35 object access and dynamic calls

M35 extends [M34 hot calls](jit-hot-paths.md) to inherited methods and
ordinary call sites with two observed targets. DeltaBlue frequently looks
through an intermediate prototype. Richards repeatedly calls methods on
objects reached through a field.

## Try a dynamic method

```js
function pick(o, x) { return o.f(x) + 1 }
let a = {n: 5}, b = {n: 7};
Object.setPrototypeOf(a, {f(x) { return this.n + x }});
Object.setPrototypeOf(b, {f(x) { return this.n - x }});
let s = 0;
for (let i = 0; i < 1200; i++) s += pick(i & 1 ? a : b, i);
function direct(a, n) {
    let t = 0;
    for (let i = 0; i < n; i++) t += a.f(i);
    return t;
}
for (let i = 0; i < 16; i++) direct(a, 1);
s + direct(a, 1200);
```

Save this as `methods.js` and run the following commands.

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --jit-stats run methods.js
```

The result is `Integer(734400)`. At the default threshold the
[release check](../scripts/check-release.py) requires all three counters
below to be positive. The first two are counted in the caller. The last is
counted on the optimized body containing the inlined call.

| Counter | Event |
| --- | --- |
| `prototype_hits` | A first-tier named read used a previously learned prototype path. Included in `ic_load_hits`. |
| `method_calls` | A combined named lookup and call finished without leaving the native caller. The callee also records a resident call. |
| `polymorphic_inlines` | A two-target guard selected a body in an optimized function that committed successfully. Included in `function_inlines`. |

## Which reads can skip the interpreter?

A [prototype guard](../crates/js-vm/src/prototype.rs)
belongs to a static name at a bytecode site. A receiver shape can prove
the absence of that key. An empty table can also prove absence. On each
hit the helper follows the current prototype and, when necessary, its
parent. It checks that the objects are ordinary, validates the absence
of an intervening property and reads the current data descriptor. A shape
on the holder supplies a slot. A dictionary holder requires a fresh name
lookup. Two objects can have identical layouts and different prototypes.

The first tier and linked AOT can cache up to four inherited paths per
site, in addition to the own slots. The optimizing compiler learns up to
two of each. The guards retain shape identities and slot indices only.
Changing a method value in place is visible immediately. A new shadowing
property, a changed shape, a getter, a proxy or a path longer than two
links can require another probe or the ordinary lookup. No borrow remains
live while JavaScript runs. The interpreter still implements the general
case.

For computed stores the first-tier JIT checks the actual string key,
receiver layout and writable data descriptor before writing a learned
slot through the GC barrier. Integer array indices retain their dense
path. For comparisons against a dominating null literal the
[register emitter](../crates/js-codegen/src/lower/emit/register.rs)
checks value tags directly. The loose test accepts null and undefined.
The strict test accepts only null. A branch, exception target or
resumption point between the literal and comparison prevents forwarding.

## What happens at a call?

The [first tier](../crates/js-codegen/src/lower/emit.rs) can issue one
helper request for `obj.m()`, `obj.m(local)` and the corresponding
`obj.field.m` forms. The receiver comes from a local, an upvalue or
`this`. A getter runs before the argument load and can change the local.
The [helper](../crates/js-codegen/src/abi.rs) advances the PC and charges
each operation separately. It can report the precise throw or exhausted
budget. A cold or rejected target goes to dispatch with the original
call PC and the evaluated arguments. A completed call publishes its
result before any requested collection poll. Other argument expressions
retain their original instructions.

The [optimizing compiler](../crates/js-codegen/src/jit/function/mod.rs)
uses one or two entries from the existing four-target call cache.
Both candidate bodies must fit the existing combined limit of 80 sites
and satisfy the restrictions on nested calls. The live callable must
pass the code, function, module and realm checks after argument
evaluation. The generated Cranelift branch selects one body and joins
its returns. Only that body contributes steps and inline counts. Each
execution reads the selected closure's actual captures. On failure
the VM discards uncommitted writes and runs the ordinary entry. Bound
functions, proxies and new targets cannot reuse an earlier function
identity. A site with more than two recorded targets can still use
the general call cache.

## How to reproduce the measurements

```bash
scripts/bench-traces.py --cli target/release/justscript --group objects --require-functions
scripts/bench-traces.py --cli target/release/justscript --group v7 --require-traces --require-functions
scripts/bench-traces.py --cli target/release/justscript --group functions --require-resident
scripts/bench-traces.py --node node --group v7
```

Use the archived M34 binary without the M35 coverage flags for the
comparison. The [raw measurements](reports/m35-bench.json) identify
both source snapshots and binaries. The object cases check the sum of
30,000 operations. They exercise a two-level read, a method on a nested
object and alternating methods through two prototypes. Coverage runs
subtract setup-only counts from setup plus three calls. They exclude
teardown. Richards and DeltaBlue must both show prototype hits and
combined method calls after setup.

For fixed work, append this driver to each `programs(group)` source in
[bench-traces.py](../scripts/bench-traces.py).

```js
for (var loop = 0; loop < 3; loop++) __case.run(); __case.TearDown();42;
```

```bash
perf stat -e instructions:u -- target/release/justscript --mode jit \
  --jit-stats --max-steps 30000000000 run case.js
```

The three-call count includes startup, compilation, setup and teardown.
Subtract it from a separate six-call measurement to estimate calls four
through six. Each process contributes one instruction count. Additional
compilation and GC can affect the difference.

## Results against M34

The new paths reduced work in Richards and DeltaBlue. In the three-call
process, Richards went from 117,709 property cache misses to 255.
DeltaBlue went from 254,134 to 29,016. Subtracting setup separately
shows where the new paths ran during three calls.

| Case | Prototype hits | Combined method calls | Two-target inlines |
| --- | ---: | ---: | ---: |
| Richards | 117,454 | 45,004 | 0 |
| DeltaBlue | 178,512 | 112,753 | 0 |
| inherited | 87,951 | 0 | 0 |
| dispatch | 87,695 | 87,695 | 0 |
| twoMethods | 11,450 | 5,399 | 78,534 |

The last column counts successful inline executions. Richards and
DeltaBlue benefit from first-tier method dispatch. Only the alternating
method case demonstrates the two-target optimization in this table.

### Timing sensitivity

On this shared Linux host the default timings varied substantially.
Each pair ran both binaries on the same logical CPU, alternating the
order between pairs. Separate workloads ran concurrently. Each process
reported the median time per call from seven warm batches of at least
180 ms each. The percentages below use the median of the M35/M34
ratios per case and the geometric mean of those ratios across cases.
Positive values mean lower elapsed time in M35.

| Run in the [raw report](reports/m35-bench.json) | Three object cases | Ten v7 cases |
| --- | ---: | ---: |
| `pairs`, default, overlapped the last linked build | 34.34% | -15.82% |
| `control`, default, after release checks | 35.28% | 3.60% |
| `sensitivity`, both builds with `MIMALLOC_ALLOW_THP=0` | 35.74% | 1.13% |

The default runs disagree even on the direction of the overall change.
In the second run DeltaBlue took 50.26% longer and Splay took 55.93%
less time. In a separate six-call DeltaBlue test on a single CPU,
M35 spent 0.81 and 1.75 seconds in the kernel with transparent huge
pages enabled for mimalloc, versus 0.008 and 0.024 seconds with them
disabled. User CPU time stayed between 0.327 and 0.347 seconds. The
report retains all eight observations across the two builds and the
host memory pressure readings. This small test shows sensitivity to
allocator settings on this host. It cannot explain every regression.

### Results with transparent huge pages disabled for mimalloc

Prefix each timing command above with `MIMALLOC_ALLOW_THP=0` to run
this comparison. The engine defaults and system settings are unchanged.
Each workload used four pairs except Boyer, Splay, RegExp and the
object and function groups, which used two each. The time columns are
medians by build, so dividing the displayed numbers can give a different
result from the paired percentages. Instruction counts come from the
separate fixed-work runs with the default settings.

| Case | M34 ms | M35 ms | Time saved | Instructions saved in calls 4–6 |
| --- | ---: | ---: | ---: | ---: |
| inherited | 8.77 | 4.84 | 44.44% | 45.03% |
| dispatch | 8.27 | 6.46 | 21.86% | 18.03% |
| twoMethods | 19.85 | 12.13 | 38.87% | 34.99% |
| Geometric mean | — | — | 35.74% | 33.59% |

All three object cases improved in every pair across the three timing
runs. Counting instructions across the whole three-call process gives
a 28.91% reduction for the object group and 1.91% for v7.

| Case | M34 ms | M35 ms | Time saved | Instructions saved in calls 4–6 |
| --- | ---: | ---: | ---: | ---: |
| Richards | 31.92 | 28.64 | 10.26% | 12.01% |
| DeltaBlue | 54.00 | 44.00 | 18.33% | 19.23% |
| RayTrace | 224.50 | 221.50 | 1.79% | -0.69% |
| NavierStokes | 116.50 | 123.50 | -6.24% | -3.08% |
| Splay | 14.65 | 14.89 | -1.60% | -0.83% |
| Earley | 53.00 | 51.62 | 3.05% | 0.19% |
| Boyer | 864.00 | 853.00 | 1.28% | 1.60% |
| RegExp | 888.50 | 891.00 | -0.28% | -0.12% |
| Encrypt | 17.45 | 19.20 | -10.00% | -3.52% |
| Decrypt | 331.50 | 359.50 | -8.77% | -3.52% |
| Geometric mean | — | — | 1.13% | 2.41% |

Richards and DeltaBlue improved in all four pairs in this run.
NavierStokes, Encrypt and Decrypt took longer in every pair and
also executed more instructions. Relative to three separate Node.js
22.17.1 processes per case, the geometric mean elapsed time ratio
was 94.22 for M34 and 93.17 for M35. CPU affinity differed between
Node and the two JustScript builds. The comparison covers only the
ten listed workloads and this driver.

| Case | M34 ms | M35 ms | Time saved | Instructions saved in calls 4–6 |
| --- | ---: | ---: | ---: | ---: |
| methods | 11.21 | 11.21 | 0.00% | -1.17% |
| layouts | 8.25 | 7.91 | 4.09% | -1.32% |
| construct | 17.59 | 18.00 | -2.35% | -1.77% |
| capture | 6.07 | 6.46 | -6.44% | -1.45% |
| Geometric mean | — | — | -1.11% | -1.43% |

The older function group shows a small aggregate regression. For
fresh processes executing 42 to 300,000 method calls at the default
threshold the median changes ranged from 1.74% faster to 1.98%
slower in this run. At 512 REPL submissions with 200 calls each,
the median peak RSS across three default runs went from 26,740 to
26,496 KiB. With 600 calls per submission it went from 30,048 to
29,724 KiB.

## Correctness and open regressions

- The [release checks](release-checks.md) passed. All 202 linked
  comparisons agreed across the interpreter, JIT and linked AOT.
  The 99,565 runtime Test262 statuses match M34. The class cache
  test now expects the inherited method reads to hit the cache.
- Across 15 programs and 7,478 step limits, M34 and M35 JIT at
  threshold 1 produced the same exit status, stdout and stderr.
  Another 5,300 dynamic method results and 5,120 mixed numeric
  results matched Node.js in M34 JIT, M35 interpreter, M35 JIT
  at thresholds 1 and 16, and M35 linked AOT.
- Three default runs of [bench-regressions.py](../scripts/bench-regressions.py)
  with 15 samples and the existing 3% limit failed. The first flagged
  numeric against M28, the second fixed calls against M28, and the
  third methods and arrays against M19 plus numeric against M28.
  Both additional runs with `MIMALLOC_ALLOW_THP=0` passed. These ran
  on different CPUs. The default performance gate remains open.
- Investigate the extra work in NavierStokes, Encrypt and Decrypt,
  and repeat process latency measurements on an idle host before
  attributing the default timing differences to a single cause.
