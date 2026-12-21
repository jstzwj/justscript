# M15 performance measurements

See [M16](memory.md#measurements) for GC and memory results and [M17](native-registers.md) for native register access.

[Raw samples and binary hashes](reports/m15-bench.json) accompany the
[release report](release-checks.md). Each comparison uses the same host,
release profile and inputs. Lower times are better. The percentages show
the change in median elapsed time within one backend. A negative number
means a shorter run.

## Interpreter and JIT

The baseline for this table is the local M14 build with the new language
features and the corrected iterator verifier, before the performance changes.
It was built from an intermediate working tree. Its binary digest is in the
report. For a comparison available from Git, the report also includes a
separate run against the M10 release at `61a89e5`. That comparison includes
the effects of M11 through M14 and uses M10's JIT fallback for RegExp literals.

[The benchmark driver](../scripts/bench-backends.py) starts a fresh CLI
process per sample. Startup, parsing, bytecode generation, JIT compilation
and execution are included. Each result is checked. The driver warms the OS
file cache once per executable and case. It alternates execution order and
takes the median of 15 timings with CPU affinity set to one logical CPU.
The report retains the intermediate 15-sample run before the interpreter
tuning as `before_interpreter_tuning`. Shared-host contention
affects absolute times and small differences can change across runs.

| Workload | Interpreter before (ms) | After (ms) | Change | JIT before (ms) | After (ms) | Change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| numeric | 49.2 | 43.1 | -12.4% | 82.9 | 45.6 | -45.0% |
| fields | 64.9 | 62.1 | -4.3% | 94.1 | 68.5 | -27.2% |
| array | 57.9 | 54.3 | -6.2% | 96.9 | 63.8 | -34.1% |
| method | 70.3 | 68.7 | -2.3% | 91.2 | 78.6 | -13.9% |
| recursive | 114.7 | 112.2 | -2.2% | 143.6 | 129.0 | -10.2% |
| regexp | 134.7 | 97.6 | -27.6% | 141.8 | 98.8 | -30.3% |

- The largest JIT gain was the sum of 400,000 consecutive integers.
  Fast local loads and stores avoid VM dispatch for initialized inline cells.
  Shared bindings, immutable writes and uninitialized reads retain VM checks.
  Register copies and numeric identity conversions use one helper call.
- The function cache uses a fast hash on internal code and function IDs.
  Recursion still allocates and prepares VM frames. Calls and property
  operations remain more expensive than the interpreter in several cases.
- Both modes reuse the validated RegExp program. The single-entry cache
  compares pattern and flags and holds no JS objects. Each literal evaluation
  creates its own object and independent `lastIndex`.
- An intermediate build took 5–6% longer on the interpreter numeric, field
  and array loops. The final interpreter uses checked i32 increments and
  decrements and skips redundant conversions on numeric primitives.
  Overflow, coercions and BigInt arithmetic use the ordinary VM operations.
  These microbenchmarks do not establish throughput for applications.

To reproduce a comparison, build the CLI in each source tree with the same
Rust toolchain and keep the two executables at separate paths.

```bash
cargo build --locked --release -p js-cli --features jit,aot
scripts/bench-backends.py --candidate target/release/justscript \
  --baseline /path/to/baseline/justscript --samples 15
```

## Linked AOT

The baseline here is M10. A single script combines the five workloads
accepted by both AOT compilers. Each workload checks its result before the
script completes with 42. Both builds use their own object and matching
runtime. Measurements include process startup, restoring the image and
execution. Compilation and linking are outside the timed section.

The M10 median was **463.6 ms**. The current
median was **345.1 ms** (-25.6%).
The report contains all 15 timed samples per version after one warm-up.

```js
{function run_numeric(n){let s=0;for(let i=0;i<n;i++)s+=i;return s} if (run_numeric(400000) !== 79999800000.0) throw 'numeric'; }
{function run_fields(n){let o={x:0};for(let i=0;i<n;i++)o.x=o.x+1;return o.x} if (run_fields(300000) !== 300000) throw 'fields'; }
{function run_array(n){let a=[0,1,2,3],s=0;for(let i=0;i<n;i++)s+=a[i&3];return s} if (run_array(300000) !== 450000) throw 'array'; }
{class C{x=1;get(){return this.x}}function run_method(n){let o=new C(),s=0;for(let i=0;i<n;i++)s+=o.get();return s} if (run_method(100000) !== 100000) throw 'method'; }
{function fib(n){return n<2?n:fib(n-1)+fib(n-2)} if (fib(25) !== 75025) throw 'recursive'; }
42
```

Save the script as `mix.js` in a scratch directory. In each tree, replace
`$WORK` with that absolute directory and set `$NAME` to the build name.

```bash
target/release/justscript --mode aot run "$WORK/mix.js" -o "$WORK/$NAME.o"
cargo rustc --locked -p js-engine --features jit,aot --example aot_host --release -- \
  --cfg justscript_linked -C "link-arg=$WORK/$NAME.o"
cp target/release/examples/aot_host "$WORK/$NAME"
"$WORK/$NAME" --max-steps 50000000 --stats
```

For timing, omit `--stats` and alternate which executable runs first on
each pair. Compare the medians only within the linked experiment, since
the CLI benchmarks also pay compilation costs and use separate processes
for each workload.
