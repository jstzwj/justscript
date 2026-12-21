# M17 native register measurements

[Raw samples](reports/m17-bench.json) include the CLI and linked executable
hashes. The baseline matches the [M16 binaries](reports/m16-bench.json).
Both builds used the release profile on Linux x86-64 with JIT and AOT
enabled. The timed binaries were built in an isolated copy with the same
runtime and compiler sources as the validated tree. The workspace CLI
produced a byte-for-byte identical AOT object for the mixed workload.
The [register implementation](cranelift.md#native-register-access)
is shared by the two Cranelift backends.

## Execution time

The [benchmark](../scripts/bench-backends.py) checks the completion value
and includes CLI startup, parsing, compilation and execution. Each pair of
builds ran on the same logical CPU with alternating order. Each median uses
15 measured runs after a warm-up. The JIT threshold was one. A negative
change means shorter elapsed time. Small differences are sensitive to
scheduling noise on this shared host.

| Workload | Interpreter M16 → M17 (ms) | Change | JIT M16 → M17 (ms) | Change |
| --- | ---: | ---: | ---: | ---: |
| Numeric | 44.9 → 37.6 | −16.2% | 33.9 → 26.5 | −21.9% |
| Fields | 64.9 → 51.3 | −21.0% | 63.9 → 55.5 | −13.2% |
| Array | 55.4 → 49.4 | −10.8% | 56.2 → 33.9 | −39.6% |
| Method | 59.0 → 52.1 | −11.6% | 71.1 → 69.1 | −2.8% |
| Recursive | 107.2 → 101.2 | −5.5% | 119.3 → 111.2 | −6.8% |
| RegExp | 91.7 → 89.6 | −2.3% | 96.9 → 96.5 | −0.5% |

The [linked AOT workload](performance.md#linked-aot) checks five results.
Compilation and linking are excluded. The same function entry and property
cache counts were observed in both builds. The separate REPL measurement
includes compilation of 1,000 distinct short scripts per process. It submits
`40+2` with a unique line comment and checks each result. Both experiments
use the same warm-up and alternating order as the CLI benchmark.

| Workload | M16 → M17 (ms) | Change |
| --- | ---: | ---: |
| Linked AOT | 311.4 → 267.7 | −14.0% |
| JIT REPL, 1,000 submissions | 377.8 → 338.9 | −10.3% |

The mixed workload's ELF object grew from 34,760 to 35,344 bytes. Its
`.text` section grew from 15,127 to 15,708 bytes. Direct access emits
type guards and field loads inside each body. Forwarding adjacent numeric
constants avoids redundant type checks at those sites.

## Repeated execution

The [REPL memory driver](../scripts/bench-repl.py) uses a 1,024-character
padding comment and verifies every reply. Each cell gives the median
peak RSS over three processes in MiB. These are observations for two
specific workloads. Retained globals, machine code and interned strings
can still grow as described in the [memory guide](memory.md).

| Workload | Submissions | Interpreter M16 → M17 | JIT M16 → M17 |
| --- | ---: | ---: | ---: |
| Short expression | 1,000 | 10.4 → 10.3 | 14.3 → 14.4 |
| Short expression | 8,000 | 10.4 → 10.3 | 14.3 → 15.3 |
| Short expression | 50,000 | 10.9 → 10.8 | 14.3 → 15.4 |
| Temporary closures | 1,000 | 14.0 → 13.8 | 19.7 → 19.6 |
| Temporary closures | 4,000 | 14.1 → 14.0 | 19.8 → 19.6 |

## Numeric correctness

The interpreter now preserves negative zero for an integer zero multiplied
by a negative integer. The [three-mode tests](../scripts/test-modes.py)
also check masked shifts, unsigned results above the i32 range, BigInt,
nullish branches and a coercion that reenters JS. The [ABI tests](../crates/js-codegen/tests/registers.rs)
exercise shortened and moved register arrays, operand aliasing, budget
exhaustion and control flow that skips constant loads.

An additional comparison used Node.js v18.7.0 to compute 16 results
for each of 576 ordered pairs. The interpreter, first-call JIT and
linked AOT each matched all 9,216 results using `Object.is`. This distinguishes
the two zero signs and accepts NaN independently of its payload.

## Reproduction

Use the M16 CLI as `$BASE` and build the current CLI. For comparable
timings use the same CPU for both binaries. Run the linked workload
using each build's matching host as described in [the AOT procedure](performance.md#linked-aot).

```bash
cargo build --locked --release -p js-cli --features jit,aot
scripts/bench-backends.py --baseline "$BASE" --samples 15
scripts/bench-repl.py --baseline "$BASE" --counts 1000 8000 50000
scripts/bench-repl.py --baseline "$BASE" --counts 1000 4000 --closures
```

Save the following generator as `generate.cjs`.

```js
const inputs = [-Infinity,-1e50,-4294967297,-2147483649,-2147483648,-33,-1,-0.5,-0,0,0.5,1,31,32,33,2147483647,2147483648,4294967295,4294967296,1e50,Infinity,NaN,5e-324,-5e-324];
function calc(a,b) {
  return [a+b,a-b,a*b,a/b,a==b,a===b,a<b,a>b,a<=b,a>=b,a&b,a|b,a^b,a<<b,a>>b,a>>>b];
}
function repr(n) {
  return Object.is(n,-0) ? '-0' : String(n);
}
const expected = inputs.flatMap(x => inputs.flatMap(y => calc(x,y)));
console.log(calc.toString());
console.log('const inputs=['+inputs.map(repr).join(',')+'];');
console.log('const expected=['+expected.map(repr).join(',')+'];');
console.log(`let checked=0;
for (let i=0; i<inputs.length; i++) {
  for (let j=0; j<inputs.length; j++) {
    const actual=calc(inputs[i],inputs[j]);
    for(let k=0;k<actual.length;k++) {
      if (!Object.is(actual[k],expected[checked])) throw checked;
      checked++;
    }
  }
}
checked`);
```

Generate the test script and check that each backend prints `Integer(9216)`.

```bash
node generate.cjs > target/matrix.js
target/release/justscript --mode interpret run target/matrix.js
target/release/justscript --mode jit --jit-threshold 1 run target/matrix.js
target/release/justscript --mode aot run target/matrix.js -o target/matrix.o
scripts/link-aot.sh target/matrix.o target/matrix-host
target/matrix-host
```

The wider [release checks](release-checks.md) include the module graph,
budget and exception checks, and the fixed Test262 revision.
