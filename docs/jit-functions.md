# M32 function compilation

This page records M32. [M33](jit-values.md) changed the promotion threshold,
value format and transfer between native functions. [M35](jit-object-access.md)
added guarded prototype reads and inlining for two observed targets.

A hot method can now finish without allocating a callee frame. Its caller
can also include the method body directly, even when the body reads a
captured variable, tests a condition or has several returns. The [M31
numeric loop compiler](jit-traces.md) still handles long counting loops.

## Inspect a method

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --jit-stats eval \
  'function route(o,x){return o.add(x)*2}let o={n:2,add(x){return this.n+x}};
   let s=0;for(let i=0;i<500;i++)s+=route(o,i);s'
```

The result is `Integer(251500)`. On the measured build the `route` line
showed 312 successful optimized executions, 312 elided frames, 312 inlined
calls and 622 shape hits. The last count includes both the method lookup
and the field read inside `add`. Each load learns its slot on the first
visit. The [counter definitions](cranelift.md#observing-execution)
distinguish calls, complete functions, loop trips and argument expressions.

## Compilation and recovery

1. The [VM](../crates/js-vm/src/jit/function.rs) considers a function
   once its native entry count reaches 128. Cold functions pay no extra
   compilation cost. An eligible ordinary transfer can use the caller's
   argument registers directly. A call that already has a frame can
   enter at PC zero with initialized parameters. Constructors keep
   allocation and prototype lookup in the VM. A warmed ordinary
   constructor can use that receiver and skip creating its own frame.
2. The [planner](../crates/js-codegen/src/jit/function/mod.rs) follows
   forward edges and validates lexical initialization. It accepts simple
   parameters, up to six arguments in the formal list, 24 locals, 32
   registers and 80 reachable bytecode instructions including embedded
   callees. It admits up to three calls at one level of inlining. A call
   with a single observed bytecode target can include that target's body.
   A rejected plan stays on the regular path for this code identity.
3. [Cranelift lowering](../crates/js-codegen/src/jit/function/emit.rs)
   represents each value by a slot in an invocation-local array. The slot
   index is an SSA value. Local assignments, register moves, joins and
   inlined returns pass these indices. Native arithmetic verifies the
   value tags and preserves negative zero. Bitwise operations accept
   integral inputs representable as signed 64-bit values before reducing
   them to 32 bits. Other numeric conversions use ordinary execution.
4. An embedded call checks the current code identity, module instance,
   realm and receiver. It reads the current closure's bindings. Reassigning
   a method to another closure over the same body is safe. Bound targets,
   proxies and changed bodies take the ordinary path. The guarded
   `String.prototype.charCodeAt` operation checks the live method and
   reads a UTF-16 code unit at an integer index.
5. An own property read learns two shape and slot pairs per named site.
   Each hit reads the current data descriptor. Ordinary data on the
   immediate prototype, array length and present dense elements can
   also be read. No live object, closure, element address or field value
   is stored in the generated code. Feedback belongs to the owning
   script and is retired with its code between executions.
6. Stores stay private until all guards pass. A call can change one
   existing writable slot or initialize up to four fields of a single
   empty ordinary object. The [shape transition](../crates/js-runtime/src/object/properties.rs)
   validates all existing edges before publishing the fields. The VM
   checks inherited descriptors first. Reads after a staged store must
   match a pending field on that receiver. A separate case allows updates
   to one captured binding without property operations or calls.
7. A successful exit charges only the executed instructions, including
   the path taken through each embedded callee. Near the step, frame-depth
   or polling limit the VM keeps ordinary dispatch available. A failed
   guard discards scratch values and staged stores. The regular entry
   sees the original arguments, receiver and budget. This lets the VM
   perform a getter, a coercion or a throw exactly once. Eight consecutive
   failed attempts retire the optimized body. A function bailout can
   return to first-tier code without an interpreter deoptimization.

The compiler excludes loop back edges, exception handlers, direct eval,
mapped arguments, class constructors and suspendable functions. It
does not inline recursive calls or calls between different scripts.
The backend uses the existing JIT executable memory owner. M32 linked AOT
objects used the v8 runtime interface. See the [current contract](aot.md#runtime-contract).

## Calls inside larger loops

A loop that invokes a built-in may spend time finding the argument in a
dense array. The [selector](../crates/js-bytecode/src/trace.rs) finds a
short expression with at least one indexed load and no external register
inputs. After 256 visits the [same backend](../crates/js-codegen/src/jit/function/inputs.rs)
can compile up to 12 instructions with six input loads. Each function
tracks at most eight such sites. Register writes become visible together.
A hole, proxy, accessor or failed arithmetic guard leaves the original
registers live. The method invocation stays at the original call PC.
`argument_entries` counts successful argument preparation only.

## Verification

```bash
cargo test --locked -p js-engine --features jit,aot --test jit_functions
scripts/bench-traces.py --cli target/release/justscript --group functions --require-functions
scripts/bench-traces.py --cli target/release/justscript --group v7 --require-functions --require-traces
scripts/bench-traces.py --node node --group v7
```

The [tests](../crates/js-engine/tests/jit_functions.rs) exercise multiple
return paths, distinct receivers, live closures, shape changes, inherited
setters, immutable bindings, proxies, array holes, UTF-16, late exceptions
and retirement. The [release check](release-checks.md) requires optimized
method execution, inlining, shape hits and a skipped frame.

The [measurement archive](reports/m32-bench.json) includes the source
for 64 generated functions. Each received 240 warm calls followed by 80
cases with two receiver layouts, changed closures, signed zeros, NaN,
infinities, wide shifts and nonnumeric values. All 5,120 outputs matched
Node.js, M31 JIT, the M32 interpreter, JIT at thresholds 1 and 16, and
linked AOT. The threshold-one run executed all 64 generated bodies at
the second tier and recorded 8,646 embedded calls. For six additional
scripts, 1,778 step budgets gave identical exit codes, stdout and stderr
in the two JIT builds. These checks sampled every 37th budget and all
141 budgets ending at the first successful completion of each script.

## V8 Benchmark Suite v7

The ten workloads use the same scripts as [M31](jit-traces.md#v8-benchmark-suite-v7).
Each process runs setup once, records a first call, warms for at least
two calls and 300 ms, then measures seven batches of at least 180 ms.
Each result uses the median milliseconds per call. The table gives the
percentage of M31 time saved by M32 in two rounds with the JustScript CPU
assignments swapped. Negative values indicate a slowdown. Instruction
counts use a separate `perf stat -e instructions:u` process with setup,
three invocations and teardown, including compilation.

Execution counts subtract a setup-only process from a second process
running setup and three invocations. Both probes omit teardown. For
example, RegExp setup generates inputs with a hot random number function.
Its 31,960 optimized executions do not contribute to the coverage below.
Decrypt setup also includes the encryption that produces its input.

| Workload | Time saved | Swapped | Instructions saved | Functions | Frames skipped | Nested inlines | Argument expressions |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Richards | 11.86% | -41.63% | 2.97% | 46,700 | 44,524 | 0 | 0 |
| DeltaBlue | 19.20% | -5.60% | 13.08% | 193,774 | 140,523 | 64,419 | 0 |
| RayTrace | -0.84% | -2.79% | 3.11% | 223,276 | 59,612 | 0 | 0 |
| NavierStokes | -2.12% | 9.09% | -0.51% | 0 | 0 | 0 | 0 |
| Splay | 12.96% | -3.31% | 0.98% | 4,080 | 4,035 | 0 | 0 |
| Earley | 17.39% | -5.81% | 0.29% | 26,109 | 25,705 | 0 | 4,737 |
| Boyer | 15.51% | 15.66% | 5.15% | 879,494 | 875,790 | 0 | 0 |
| RegExp | -29.57% | -0.15% | 0.00% | 0 | 0 | 0 | 158,940 |
| Encrypt | 45.35% | 8.12% | 0.33% | 3,714 | 1,578 | 0 | 0 |
| Decrypt | 30.31% | 5.67% | -0.16% | 4,668 | 3,647 | 0 | 0 |

Across three invocations per workload the JIT completed 1,381,815
optimized functions and avoided creating 1,155,414 frames. DeltaBlue
also inlined 64,419 calls. The shape guards served 901,475 loads across
the suite. NavierStokes completed 2,012,181 iterations in the existing
numeric tier. Decrypt completed 19 such iterations and now benefits
from optimized functions as well. RegExp still spends most of its time
outside the optimized tier. Its argument counts say nothing about the
cost of matching a regular expression.

The geometric mean of the ten time ratios gave a **14.06% reduction**
in the first round and a **1.13% increase** after swapping CPUs. A third
measurement ran the two builds in sequence on the same core for each
case, alternating their order across the nine shorter cases and using
a separate core for RegExp. That run measured a 12.25% reduction.
Individual results varied substantially. For example, four extra paired
Richards runs on one core ranged from a 48.8% slowdown to a 48.7%
reduction. These measurements on a shared host do not establish a stable
suite-wide speedup. The fixed-work instruction count fell 2.61% across
the ten cases and 3.33% across the eight without optimized trips in M31.

For the V8 comparison, the reference for each workload is the median of
five process medians with Node.js 22.17.1 and V8 12.4.254.21-node.27.
This uses the two original runs and three additional runs pinned to one
core. The geometric mean elapsed time ratios are specific to this driver,
suite and machine. They are not V8 benchmark scores.

| Round | M31 / V8 | M32 / V8 |
| --- | ---: | ---: |
| First | 154.58× | 132.85× |
| Swapped | 129.72× | 131.18× |

The [raw data](reports/m32-bench.json) preserve the per-round Node.js
comparisons under `v7`. The pooled reference is under `v8_recheck`.
`paired` contains the four additional rounds for six workloads and
`same_cpu` contains the third full comparison. Source hashes for every
timed script and fixed-work v7 script match the M31 archive.

## Function workloads

The four additional tests perform 30,000 calls per invocation, or
32,768 for the closure case. Warmup lasts at least 19 calls to the
driver and at least one second. The same seven-batch method applies.
These tests are separate from the ten v7 workloads.

| Case | Time saved | Swapped | Instructions saved |
| --- | ---: | ---: | ---: |
| Object method inside a wrapper | 42.76% | 47.30% | 41.92% |
| Branch and two receiver layouts | 17.06% | 24.30% | 19.23% |
| Two-field constructor | 20.94% | 27.11% | 22.09% |
| Mutable captured variable | 12.50% | 11.30% | 16.75% |
| Geometric mean | 24.30% | 28.74% | 25.73% |

## Costs and regressions

- With 17 alternating fresh processes at the default threshold, the
  method wrapper cost 10.21 ms at 300 calls, up from 8.83 ms. At 60,000
  calls it cost 42.35 ms, down from 63.14 ms. At 300,000 calls the
  reduction was 39.92%. The crossover depends on compilation and machine
  load.
- The first [regression check](../scripts/bench-regressions.py) exceeded
  the 3% limit on the numeric control by measuring 3.69% more elapsed time
  than M28. Two further 15-sample checks on a different core passed with
  the original limits. A separate 61-sample alternating control measured
  14.18 ms for M32, 14.19 ms for M28 and 13.27 ms for M31. Stage timings for
  M31 and M32 are in the archive.
  M32 used 156 more user instructions than M31 in that control.
- On the nine [M30 microbenchmarks](jit-regions.md), elapsed time rose
  0.66% and 23.03% in the original and reversed orders. The shared host
  showed large variations even for unchanged execution paths. With 12
  checked calls per process the geometric mean instruction count fell
  1.83%. The closure case used 22.86% fewer instructions. The fixed
  target, method and recursive cases used 4.35%, 2.52% and 1.67% more.
  These regressions warrant checking when the existing small-call paths
  and function promotion both apply.
- Three peak RSS samples at threshold one used a new script with 200
  method calls in each REPL submission. Median peak RSS rose from
  19,364 to 21,420 KiB at 128 submissions and from 25,900 to 29,272 KiB
  at 512. This test measures a process high-water mark. It does not
  measure retained heap size.
