# M20–M28 adaptive execution and release measurements

Long loops can enter the JIT partway through a call. Numeric sites that
repeatedly need coercion can return to the interpreter. Both transitions
reuse the VM frame and retain the JavaScript instruction budget. These
examples use a [combined build](../README.md) and the default threshold of 16.

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --jit-stats eval \
  'function sum(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}sum(400000)'
target/release/justscript --mode jit --jit-stats eval \
  'function f(n){let s=0n;for(let i=0;i<n;i++)s+=1n;return s}f(100000)===100000n'
```

## Tier transitions

**M20.** In the first example the interpreter takes 2,048 back edges,
then enters the compiled body at the loop header. The first native trip
establishes the live locals for the reduction. The next 397,951 trips run
in registers. The call is counted once, with `osr_entries=1` included in
`native_entries`. The result is `Number(79999800000.0)`.

The [selection code](../crates/js-vm/src/interp/native.rs) arms one countdown
per eligible frame. For a call threshold T and body size N in instructions,
it samples after `max(1024, 128*T) + 256*floor(N/32)` taken back edges.
It requires a sufficient initial step budget, T at most 4,096 and N at most
2,048. Script and module entry points are eager. Generators and async
functions keep the tier chosen when their body starts. The dispatcher
uses the same register array, lexical cells, exception handlers and roots
when resuming a verified branch target.

**M21.** In the second example BigInt addition repeatedly fails the
Number guard. Four per-segment slots count failures by bytecode PC.
Colliding PCs can delay an exit. The eighth miss at one site requests
status 9 before conversion. The VM credits the instruction and resumes
at that PC, with OSR disabled for the remainder of this invocation.
The result is `Boolean(true)`. Future calls may still use the compiled
entry. AOT keeps its per-operation helper path. This feedback applies
to numeric misses within a native segment and carries no JS values.

The [integration tests](../crates/js-engine/tests/tiering.rs) exercise a
throw through a captured cell and a finally block, observable coercions,
a subsequent numeric call, short loops and step limits. We also compared
exit status, output and diagnostics against M19 at 401 consecutive budgets
around a transfer and 200 budgets for a product and two literal projections.
Both thresholds 1 and 16 matched at every budget. The numeric matrix from
[M19](loop-optimizations.md) returned 6,912 in the interpreter, both JIT
configurations and the linked AOT host.

## Lowering and allocation

- **M22** uses local value numbering for literal bits and repeated ordered
  arithmetic in [pure inlined functions](../crates/js-codegen/src/lower/emit/inline.rs).
  AOT enables Cranelift's speed optimizations including constant propagation.
  The 15-instruction reduction can hoist a numeric expression such as
  `a*b` when neither input depends on the index or accumulator. The first
  and final trips retain the ordinary register effects. Integer overflow,
  signed zero, coercion and operand order constrain these optimizations.
- **M23** probes the most recently successful slot of a four-shape property
  cache first. Native code can fuse a warmed own data property read,
  checked integer addition and local store in `s+=o.x`. The VM checks
  shape and descriptor before reading the slot. Accessors, exotic objects,
  unrecognized layouts and overflow retain the original instruction path.
  The counter `field_adds` records successful combinations.
- **M24** avoids cloning the remembered set during minor marking and
  compacts that set in place. The [bytecode matchers](../crates/js-bytecode/src/fusion.rs)
  also recognize immediate projections of a one-element array or a
  one-property object. The interpreter, JIT and AOT can forward the
  original value in `[x][0]` and `({p:x}).p`. The proof requires exact
  register use and excludes `__proto__`. A returned object still allocates.
  The native counter `elided_allocations` counts omitted containers.

## Reuse and linking

**M25.** The JIT engine keeps one weak reference for an identical recent
script of at most 64 KiB, including its source name. The JIT cache can
find up to 32 recent artifacts by live bytecode identity and function
index. A fresh CodeId preserves per-script statistics and tagged-template
identity. `shared_code_hits` counts machine-code reuse. The cache cannot
keep a dead module alive. Entries do not cross engines or persist to disk.
The REPL assigns each submission a different diagnostic name.

**M26.** Whole-bundle AOT compilation resolves direct named imports of
function declarations. The caller can inline a small numeric leaf in a
loop after checking the live target, module, realm, depth, polling and
step budget. The [link test](../scripts/test-aot.sh) switches an export
after 25 calls, then runs five more. It returns 42 with 24 activations
inlined after removing the sources. Re-exports and dynamic imports use
ordinary dispatch. Rebuild older objects and hosts together for
[`justscript_runtime_v7`](aot.md#runtime-contract). Bytecode remains version 20.

## Compatibility

**M27.** Well-known symbol properties are real non-writable,
non-enumerable and non-configurable own properties on each realm's Symbol
constructor. Symbol descriptions use string conversion, including
observable coercion, and distinguish omitted or undefined descriptions
from an empty string. The [release checks](release-checks.md) compare a
fixed Test262 revision against M19 by path and variant. They exercise
the interpreter and JIT. Separate linked comparisons cover AOT.

## M28 measurements

The [samples and sources](reports/m28-bench.json) compare M19 commit
`566d19d` with the [checked source digest](reports/m28.json) on x86-64 Linux.
We alternated the two release binaries and verified the result of each run.
Each round has 15 timed samples per binary after one warmup. CLI latency
includes process startup, compilation and execution. Statistics were
collected separately. The primary CLI workloads ran on logical CPU 29
and the repeat on CPU 43. Extra workloads and linked hosts ran on CPU 43
in both rounds. Other jobs shared the machine.

Each pair gives **percent of elapsed time saved in rounds one and two**
relative to M19. Negative values indicate a slowdown. The interpreter
column uses the same combined binary as both JIT columns. The last
column gives first-round medians in milliseconds for the default JIT.

| Workload | Interpreter | JIT threshold 16 | JIT threshold 1 | M19 → M28 at 16 |
| --- | ---: | ---: | ---: | ---: |
| Numeric | 6.5 / 4.7 | 76.9 / 74.2 | -0.7 / -5.2 | 31.891 → 7.354 |
| Fields | 4.4 / 4.1 | 4.4 / 3.9 | -7.9 / -8.2 | 44.264 → 42.298 |
| Array | 3.2 / 1.5 | 23.5 / 22.3 | -13.6 / -15.1 | 42.056 → 32.153 |
| Fixed | 2.3 / 1.2 | 53.3 / 52.3 | -0.5 / -2.8 | 82.936 → 38.756 |
| Polymorphic | 1.1 / 0.7 | 50.0 / 49.2 | -5.4 / -6.6 | 106.535 → 53.253 |
| Closure | 2.6 / 2.0 | 7.7 / 7.1 | -5.5 / -6.5 | 99.095 → 91.425 |
| Method | 3.8 / 3.1 | -7.5 / -9.0 | -3.3 / -4.0 | 53.892 → 57.921 |
| Recursive | 1.1 / -0.3 | -5.5 / -4.9 | -4.4 / -4.8 | 88.562 → 93.430 |
| Regexp | -2.6 / -1.2 | -7.7 / -7.0 | -0.3 / -1.4 | 87.217 → 93.901 |
| Product | 6.4 / 4.8 | 75.0 / 75.4 | 67.8 / 68.4 | 33.336 → 8.319 |
| Shapes | 6.1 / 5.9 | 15.1 / 15.7 | 4.3 / 4.3 | 47.805 → 40.571 |
| Projection | 69.9 / 69.3 | 80.2 / 79.6 | 83.2 / 82.8 | 109.929 → 21.750 |
| Tiny | -2.9 / -5.6 | -5.8 / -4.8 | -3.5 / -3.5 | 5.293 → 5.599 |
| Deopt | 0.5 / 0.8 | -6.2 / -5.8 | 15.4 / 15.7 | 27.803 → 29.527 |

The default threshold let a single long call enter native code. Numeric
recorded 397,951 scalar iterations and Product recorded 297,950. Fixed
and Polymorphic recorded 191,765 and 191,764 inlined calls. Shapes used
197,694 checked field additions. Projection avoided 195,904 containers.
The ten-trip Tiny case stayed interpreted. Deopt entered and then left
native code once with the default threshold. Startup and compilation
still cost time on short runs and a failed speculation can add overhead.

Both rounds show slower method calls, recursion and RegExp at threshold
16. Threshold 1 also regressed on array and field loops. The separate
interpreter-only build took up to 1.7% longer on recursion. The linked
AOT call workload went from 72.394 to 78.443 ms and from 72.466 to
78.757 ms. The linked mix went from 192.823 to 197.907 ms and from
193.393 to 198.741 ms. Linking and compilation were outside the AOT
timings. These results leave native dispatch and call overhead as
priorities for profiling.

With threshold 1, 100 identical `Engine::run` calls in one engine took
73.258 ms on M19 and 6.834 ms on M28. Compilation attempts fell from
200 to 2. This timer excludes engine creation. The REPL control with
distinct submission names went from 69.317 to 69.673 ms including process
startup. In a separate three-sample run with 3,000 temporary closure
scripts, median peak RSS went from 14,744 to 14,392 KiB in the interpreter
and from 22,040 to 22,092 KiB in JIT mode.

### Reproduction

Use separate Cargo target directories for the M19 and candidate builds.
Set `M19_CLI` to the reference release CLI built with `jit,aot`.
The [benchmark driver](../scripts/bench-backends.py) covers the first nine
rows. The remaining sources, expected results and embedded Rust example
are in the measurements file.

```bash
cargo test --locked -p js-engine --features jit,aot --test tiering
cargo build --locked --release -p js-cli --features jit,aot
for threshold in 16 1; do
  scripts/bench-backends.py --baseline "$M19_CLI" --samples 15 \
    --jit-threshold "$threshold" > "bench-$threshold.json"
done
```

The local package `target/dist/justscript-0.1.0-linux-x86_64.tar.gz`
includes the combined CLI, matching source, reports and a SHA-256
manifest. Its version follows the Cargo workspace. The package targets
the tested Linux host. Run `sha256sum --check SHA256SUMS` from the
extracted directory and follow `START.md` to link a trusted AOT object.
The [complete acceptance suite](release-checks.md) needs the project Git
history and the fixed Test262 checkout.
