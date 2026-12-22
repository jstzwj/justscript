# M29 performance regression checks

We measured the five workloads that slowed down in both M28 runs. The
[driver](../scripts/bench-regressions.py) checks them against M19 and
checks two long loops against M28. It verifies the result of every process
before accepting a sample. See [raw measurements](reports/m29-bench.json)
and the [correctness report](release-checks.md).

## Reproduce the measurements

Build the combined release CLI and a host linked with the same
[call workload](../benchmarks/native-calls.js) for each revision. Use
a separate workspace and Cargo target directory for each build. The
following Bash commands use a temporary directory for the two references
and the current workspace for the candidate. The Git history must contain
M19 and M28.

```bash
set -euo pipefail
root=$PWD
work=$(mktemp -d)
build_measurement_binaries() (
    cd "$1"
    export CARGO_TARGET_DIR="$work/$2-build"
    cargo build --locked --release -p js-cli --features jit,aot
    cp "$CARGO_TARGET_DIR/release/justscript" "$work/$2"
    "$work/$2" --mode aot run "$root/benchmarks/native-calls.js" -o "$work/$2.o"
    cargo rustc --locked --release -p js-engine --features jit,aot \
        --example aot_host -- --cfg justscript_linked -C "link-arg=$work/$2.o"
    cp "$CARGO_TARGET_DIR/release/examples/aot_host" "$work/$2-host"
)
for revision in 566d19d 68948eb; do
    mkdir "$work/$revision-src"
    git archive "$revision" | tar -xf - -C "$work/$revision-src"
    build_measurement_binaries "$work/$revision-src" "$revision"
done
build_measurement_binaries "$root" candidate
scripts/bench-regressions.py --samples 15 --check \
    --baseline "$work/566d19d" --previous "$work/68948eb" \
    --candidate "$work/candidate" --baseline-aot "$work/566d19d-host" \
    --previous-aot "$work/68948eb-host" --candidate-aot "$work/candidate-host" \
    > "$work/results.json"
```

Each executable runs once to warm the file cache. The order then rotates
to balance position across the 15 samples. The linked comparison also
checks the host's native and inline counters in a separate run. The
workload has 400,002 activations including the script and driver function.
All regular timings include
process startup and shutdown. CLI timings include compilation. Linked
host timings exclude compilation and linking. An increase in elapsed
time is positive in `change_percent`. With `--check`, an increase greater
than `--limit` (default 3 percent) on any of the seven checks gives a
nonzero exit code after writing the report. The CLI-only comparison can
omit the three host paths and `--check`. Use `taskset -c` with an available
logical CPU on Linux to pin the driver and its children.

Optional flags can be combined with the command above.

- `--node node --qjs qjs` adds the same eight script sources to the process
  comparison. Each external CLI evaluates the source and prints its result.
  These numbers describe one-shot command latency. Node startup in
  particular can dominate a short script. The external engines do not
  participate in the seven checks.
- `--perf` runs Linux `perf record` separately for the previous and candidate
  binaries, then extracts the top ten symbols by sampled user CPU cycles.
  This requires permission to sample cycles for the current process.
  Samples include setup and compilation. Short workloads can have few
  samples and generated machine code can have unresolved symbols.

## Inspect a single run

```bash
cargo build --locked --release -p js-cli --features jit,aot
target/release/justscript --mode jit --timings --jit-stats eval \
  'function f(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}f(400000)'
```

Classic `run` and `eval` print their usual result on stdout. On success
`--timings` writes a separate stderr line. File reads, argument parsing,
result printing and shutdown are outside these intervals.

| Field | Wall time in nanoseconds |
| --- | --- |
| `setup_ns` | Construct the engine |
| `frontend_ns` | Parse and compile to bytecode |
| `jit_ns` | Initialize the native compiler and compile executable bodies |
| `execution_ns` | Remaining script time, including VM initialization, JS execution and GC |

Embedded applications can use `Engine::run_script_timed` to obtain the result
and frontend duration. A live bytecode cache hit reports zero frontend
time. `JitStats::compilation_time` accumulates per body. A host retaining
an engine across scripts should compare snapshots and account for retired
entries. The CLI uses a fresh engine per measured invocation.

## What changed

- The [native adapter](../crates/js-vm/src/interp/native.rs) reads own
  global data properties after checking dynamic and lexical bindings.
  A descriptor change immediately affects the next lookup. Accessors use
  the VM, which now invokes a global getter with the correct receiver.
  The [property cache](../crates/js-vm/src/property_ic.rs) also checks for
  immediate prototype data on a named read miss. No prototype value or
  method is retained between calls.
- The interpreter can dispatch a four-instruction local update and its
  following jump together after reserving the step and polling budget for
  all five instructions. It records the back edge at the jump PC so OSR
  sees the same number of taken branches.
- The [loop helper](../crates/js-vm/src/interp/native/loops.rs) performs
  one checked local increment or decrement, back edge and next integer
  test with one call. The header must overwrite the updated temporary and
  read a bound independent of that counter. Existing scalar reductions
  retain priority. Captured bindings, non-integers, overflow or a short
  budget take the original instructions.
- A [bitwise index calculation](../crates/js-bytecode/src/fusion.rs) can
  join a warmed dense load and checked integer addition. Both forms
  use the property PC for cache accounting. Key registers, the element
  and the new sum are committed in bytecode order after all checks.
- [RegExp.prototype.test](../crates/js-vm/src/builtins/regexp.rs) reads
  `exec` once after string conversion. For the original same-realm builtin,
  the engine skips construction of an unused match array and still updates
  `lastIndex` and the legacy match record. Custom and bound methods, proxies
  and foreign realms retain ordinary call handling.
- New AOT objects use [runtime v8](aot.md#runtime-contract). A release
  M28 call object linked to the M29 host via its v7 compatibility entry
  and returned 42. Both helper protocols use bytecode version 20.

## Correctness controls

The [engine tests](../crates/js-engine/tests/optimizations.rs) cover holes,
mutable bounds, integer widening, captured cells, descriptor changes, eval,
RegExp hooks and code sharing. Four [linked cases](../scripts/test-modes.py)
also check both native backends. For mixed loops, descending indices and
overflow, we compared every step limit from one up to the first successful
run against M19 JIT threshold 1. Both candidate JIT thresholds and linked
AOT matched the exit code, result and diagnostic at all 618 limits.

The M19 numeric matrix returned 6,912 on the interpreter, both JIT
thresholds and linked AOT. A second matrix checked 1,083 combinations
of masked, odd and toggled indices with mixed JS values. Node.js,
QuickJS and all JustScript configurations passed.

## Measurements

Combined release builds ran on x86-64 Linux. The references are the
M19 and M28 executables from [the earlier comparison](reports/m28-bench.json).
We verified the hashes of both CLIs and both linked hosts. Each row uses
15 samples per executable on logical CPU 29, repeated on CPU 43.
Other jobs shared this machine. The first three timing columns are
first-round medians in milliseconds. Each percentage pair is the change
in elapsed time in the two rounds. A negative value means faster.

| Workload | Threshold | M19 | M28 | M29 | Change vs M19 | Change vs M28 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| method | 16 | 58.271 | 63.006 | 52.793 | -9.40% / -8.36% | -16.21% / -15.82% |
| recursive | 16 | 94.745 | 99.974 | 90.892 | -4.07% / -3.31% | -9.08% / -9.03% |
| regexp | 16 | 90.839 | 96.861 | 64.847 | -28.61% / -28.94% | -33.05% / -33.45% |
| array | 1 | 31.164 | 35.098 | 29.161 | -6.43% / -4.77% | -16.91% / -16.72% |
| numeric | 16 | 33.038 | 8.451 | 8.190 | -75.21% / -72.91% | -3.09% / -0.39% |
| fixed | 16 | 89.712 | 42.353 | 35.992 | -59.88% / -59.56% | -15.02% / -14.56% |
| fields | 1 | 42.647 | 46.408 | 41.430 | -2.85% / -1.52% | -10.73% / -10.52% |
| polymorphic | 16 | 113.931 | 58.111 | 52.801 | -53.66% / -52.66% | -9.14% / -8.80% |
| linked calls | AOT | 74.904 | 80.521 | 65.678 | -12.32% / -12.75% | -18.43% / -18.89% |

For the array loop the native helper accounted for 42.74%
of sampled cycles on M28 and 17.70% on M29. The M29 run recorded 299,999
fused dense additions and 300,001 integer branches. The linked host
retained 387,497 inlined calls. The numeric loop entered through OSR once
and ran 397,951 scalar iterations. Cycle shares describe one sampled run
and should be read alongside the elapsed times.

First-round phase medians use separate instrumented runs. The external
process medians include the startup of Node.js v18.7.0 and QuickJS
2025-09-13. These columns cannot establish steady-state throughput.

| Script | Setup ms | Frontend ms | JIT ms | Execution ms | Node process ms | QuickJS process ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| method | 0.051 | 0.157 | 2.506 | 46.173 | 131.043 | 11.055 |
| recursive | 0.055 | 0.113 | 1.622 | 85.641 | 129.359 | 12.871 |
| regexp | 0.054 | 0.139 | 2.104 | 54.057 | 132.487 | 26.953 |
| array | 0.056 | 0.138 | 2.123 | 23.018 | 129.142 | 15.827 |
| numeric | 0.047 | 0.120 | 1.785 | 2.487 | 132.708 | 21.209 |
| fixed | 0.049 | 0.134 | 2.085 | 29.482 | 129.436 | 15.241 |
| fields | 0.051 | 0.137 | 1.958 | 34.660 | 126.680 | 16.964 |
| polymorphic | 0.052 | 0.153 | 2.751 | 45.929 | 127.184 | 17.685 |

## Additional checks

The first implementation slowed several interpreter loops relative to
M28. A separate comparison measured the five-instruction update and jump
described above. The report retains the earlier samples under
`preliminary`. The table uses the final build. It gives percent change
in elapsed time relative to M28 for two interpreter builds and the combined
build in JIT mode. Negative values are faster. Each measurement used
15 samples on a shared host. These runs include concurrent validation
work and are supplementary to the seven checks.

| Script | Default interpreter | Combined interpreter | JIT at 1 | JIT at 16 |
| --- | ---: | ---: | ---: | ---: |
| numeric | +1.34% | -2.10% | +4.40% | -0.20% |
| fields | +0.79% | -6.03% | -7.90% | -11.50% |
| array | +2.25% | -0.43% | -15.30% | -16.80% |
| fixed | -0.40% | -2.06% | -15.30% | -14.20% |
| polymorphic | +0.74% | -0.27% | -0.80% | -8.80% |
| closure | +0.64% | +0.52% | +1.40% | +1.10% |
| method | +5.13% | -1.18% | -18.60% | -17.00% |
| recursive | -0.34% | +1.01% | -10.00% | -8.90% |
| regexp | -33.92% | -34.66% | -33.60% | -33.90% |

A memory control ran distinct REPL submissions containing a temporary
closure and 1,024 bytes of padding in one engine. Each cell is the median
peak resident set in KiB measured with GNU time over three processes.
The JIT threshold was one.

| Mode | Submissions | M28 | M29 |
| --- | ---: | ---: | ---: |
| interpret | 500 | 13556 | 13640 |
| interpret | 3000 | 14408 | 14444 |
| jit | 500 | 21716 | 21624 |
| jit | 3000 | 22012 | 23004 |

### Extended run

In a second set of three processes, JIT peak RSS rose from 21,928 to
22,400 KiB at 3,000 submissions and from 21,992 to 22,888 KiB at 6,000.
At 6,000 submissions the interpreter went from 14,848 to 14,940 KiB.
Separate `--jit-stats` runs reported the same retained entry counts on
both revisions, 552 at 3,000 and 336 at 6,000. The difference in peak
memory remains unexplained. These snapshots cannot establish long-term
growth or a memory leak.

### Follow-up measurements

A separate run of 21 samples per binary repeated the interpreter
workloads with larger fluctuations and two first-call JIT controls after
the release suite. Changes use the same sign convention as above.

| Build and workload | Change vs M19 | Change vs M28 |
| --- | ---: | ---: |
| Default interpreter, method | -2.40% | -0.45% |
| Default interpreter, numeric | -5.18% | -1.02% |
| Default interpreter, array | -1.62% | -0.89% |
| Default interpreter, closure | -2.05% | +0.91% |
| Default interpreter, fields | -1.44% | +0.78% |
| Combined interpreter, method | -4.00% | -0.74% |
| Combined interpreter, closure | -0.18% | +2.01% |
| Combined interpreter, polymorphic | -0.70% | -0.31% |
| Combined interpreter, recursive | +0.38% | +0.95% |
| Combined JIT, numeric | +3.60% | -0.03% |
| Combined JIT, closure | +5.24% | -0.61% |

The additional linked AOT mixed workload took 179.982 ms on M29,
a change of -13.91% from M19 and -13.67% from M28.
