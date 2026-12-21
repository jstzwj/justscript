# M18 function calls and call-site caches

M18 lets compiled functions in the same module transfer control through
an iterative host loop. A fixed-argument site can remember four compiled
bodies. Simple numeric callees can run with a smaller frame. See the
[guards and calling convention](cranelift.md#ordinary-calls-and-recursion),
[release checks](release-checks.md) and [raw measurements](reports/m18-bench.json).

## End-to-end timings

The [driver](../scripts/bench-backends.py) runs each script in a new CLI
process and checks the completion value. Times include startup, parsing,
compilation and execution. Both release builds enabled JIT and AOT on
Linux x86-64. The M17 CLI and mixed AOT host match the executable hashes
in the [M17 measurements](reports/m17-bench.json). JIT compilation starts
on the first call. Each result is the median of 15 runs after one warm-up
per binary, alternating order on the same logical CPU. Negative changes
mean less elapsed time. Small differences can vary on this shared host.

| Workload | Interpreter M17 → M18 (ms) | Change | JIT M17 → M18 (ms) | Change |
| --- | ---: | ---: | ---: | ---: |
| Fixed target | 80.7 → 81.2 | +0.7% | 90.2 → 51.8 | −42.5% |
| Two targets | 104.2 → 106.5 | +2.2% | 108.0 → 66.5 | −38.4% |
| Closures | 94.8 → 93.6 | −1.2% | 98.0 → 94.2 | −3.9% |
| Method | 50.7 → 51.6 | +1.7% | 67.2 → 58.6 | −12.8% |
| Recursive | 98.5 → 98.8 | +0.3% | 109.3 → 92.5 | −15.4% |
| Numeric | 35.8 → 39.6 | +10.6% | 24.9 → 25.8 | +3.4% |
| Fields | 50.1 → 52.2 | +4.3% | 52.3 → 55.4 | +6.0% |
| Array | 47.5 → 50.9 | +7.0% | 32.5 → 32.8 | +1.0% |
| RegExp | 87.6 → 88.8 | +1.3% | 93.1 → 94.3 | +1.3% |

The fixed case calls `add` 200,000 times. The two-target case alternates
between increment and decrement at the same PC. The closure case alternates
between two environments sharing one function body. The method case reads
`this.x` 100,000 times. Recursive execution computes `fib(25)`.

The largest slowdowns in this combined build were in the interpreter's
numeric and array loops and the JIT field loop. These loops contain no
repeated JS calls. The measurements do not establish the cause of the
regressions.

### Interpreter in the default build

A second pair of release CLIs used the default feature set with both
native backends disabled. These runs use the same source cases and
timing protocol, omitting the unavailable `--jit-threshold` CLI option.
Compare M17 and M18 within each build configuration.

| Workload | Default interpreter M17 → M18 (ms) | Change |
| --- | ---: | ---: |
| Fixed target | 76.2 → 72.2 | −5.3% |
| Two targets | 99.7 → 96.6 | −3.1% |
| Closures | 87.4 → 83.0 | −5.0% |
| Method | 47.8 → 45.9 | −4.0% |
| Recursive | 95.2 → 91.3 | −4.1% |
| Numeric | 34.0 → 34.0 | −0.1% |
| Fields | 49.3 → 48.8 | −1.2% |
| Array | 46.6 → 45.8 | −1.7% |
| RegExp | 85.8 → 87.5 | +2.0% |

## Default JIT threshold

The previous loop driver runs once. At the default threshold a single
invocation of that driver would stay interpreted. To measure calls after
warm-up, this second run calls `f(1000)` 200 times for fixed, polymorphic and
closure cases and 100 times for the method case. It sums the return values
and checks each result. The total number of inner calls stays the same.
These runs use the same 15-pair timing protocol. The first 15 invocations
of `f` were interpreted in each process. The [raw measurements](reports/m18-bench.json)
include all four scripts and counters from separate runs with `--jit-stats`.

| Workload | JIT M17 → M18 (ms) | Change | M18 compact numeric calls |
| --- | ---: | ---: | ---: |
| Fixed | 94.7 → 59.3 | −37.4% | 179,219 |
| Polymorphic | 111.3 → 73.9 | −33.6% | 179,219 |
| Closure | 101.7 → 94.5 | −7.1% | 0 |
| Method | 67.9 → 59.9 | −11.8% | 0 |

## Call-site activity

The table uses the loop's caller, or `fib` for recursion, in a separate
first-call JIT run with statistics enabled. The two initial calls to
`make` are included in the closure row. Hits plus fills count direct
transfers. Misses include fills. Calls at a GC polling boundary may bypass
the cache or use a full frame. The table excludes the script's entry probe.

| Caller workload | Hits | Misses | Fills | Compact numeric calls |
| --- | ---: | ---: | ---: | ---: |
| Fixed target | 193,748 | 2 | 1 | 193,749 |
| Two targets | 193,746 | 4 | 2 | 193,748 |
| Closures | 199,998 | 4 | 2 | 0 |
| Method | 99,998 | 2 | 1 | 0 |
| Recursive | 239,014 | 2 | 2 | 0 |

The callee still receives each activation. In the fixed case, `add`
recorded 200,000 native entries and one compilation. Calls needing captures,
the receiver or further recursion retained a full frame. Test262 uses a
threshold of 16 and includes cold code and harness scripts. Its
[aggregate activity](release-checks.md#call-sites-in-test262) measures a
different mix of calls. Test262 recorded 698,485 direct transfers and no
compact numeric calls. The short numeric benchmark results apply only to
workloads that satisfy the narrower guards.

## Linked AOT

Each build linked its own Rust host and verified the same results, native
entry counts and property counts. For each workload the two compilers
produced byte-for-byte identical objects. The runtime implements the cache
using the existing v5 entry table. Timings include process startup, image
restoration and execution. They exclude compilation, linking and counters.

| Workload | M17 → M18 (ms) | Change |
| --- | ---: | ---: |
| 400,000 calls | 187.8 → 99.9 | −46.8% |
| Five mixed workloads | 263.8 → 226.6 | −14.1% |

The [mixed workload](performance.md#linked-aot) combines numeric, field,
array, method and recursive cases. It uses no compact numeric frames.
The focused script below reports 387,497 hits, three fills and 387,500
compact numeric calls inside `run`. The result is 42 in both hosts.

```js
function add(a, b) { return a + b }
function inc(x) { return x + 1 }
function dec(x) { return x - 1 }
function run(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s = add(s, 1);
    if (s !== n) throw "add";
    for (let i = 0; i < n; i++) {
        const g = i & 1 ? inc : dec;
        s = g(s);
    }
    if (s !== n) throw "inc/dec";
    return 42;
}
run(200000)
```

### Step budget and error traces

Running the focused script with every `--max-steps` value from 1 through
300 produced identical process exit codes and full fault messages in
M17 and M18 linked AOT, M17 first-call JIT, and M18 JIT at thresholds 1
and 16. The top frame was `<main>` twice, `run` 234 times and `add`
64 times. These comparisons include the exact source location and each
suspended caller. Short budgets fall back to the full frame before
executing the callee.

## Memory

Each REPL submission creates a temporary closure, calls it 14 times at
one site, and checks the result 42. The
[REPL driver](../scripts/bench-repl.py) used the following expression in
place of its usual closure expression, preserving the distinct 1,024-character
padding comments. Each cell is the median peak RSS of three processes.
This measures temporary callers over multiple collections. Persistent
functions retain their own feedback as described in [memory management](memory.md).

```js
((n)=>{let f=x=>n+x,s=0;for(let i=0;i<14;i++)s=f(s);return s})(3)
```

| Mode | Submissions | M17 MiB | M18 MiB |
| --- | ---: | ---: | ---: |
| interpret | 500 | 13.28 | 13.36 |
| interpret | 3,000 | 14.11 | 14.18 |
| jit | 500 | 20.75 | 20.98 |
| jit | 3,000 | 21.21 | 21.30 |

## Reproduction

Build at `cc88e8c` in another checkout and set `BASE` to that CLI. Use
a dedicated logical CPU where available. The recorded CLI runs used
CPU 29, linked tests CPU 43 and memory checks CPU 45. For the linked
scripts use the [link procedure](performance.md#linked-aot) in each tree.
Alternate the two hosts for 15 measured pairs after a warm-up and check
`Integer(42)` on each execution.

```bash
cargo build --locked --release -p js-cli --features jit,aot
scripts/bench-backends.py --baseline "$BASE" --samples 15
cargo test --locked -p js-engine --features jit,aot --test call_sites
scripts/test-modes.py --fib30
```

## Numeric edge cases

Node.js v18.7.0 generated eight expected results for each of 576 ordered
pairs, including NaN, signed zero, subnormal numbers, infinities and integer
boundaries. Two call sites each rotate through four bodies. The interpreter,
JIT at thresholds 1 and 16, and linked AOT each matched all 4,608 results
using `Object.is`. The JIT entered compact frames 4,456 and 4,340 times
respectively. Linked AOT did so 4,464 times.

Save the generator as `generate.cjs` and run `node generate.cjs > oracle.js`.
Use the same `oracle.js` in all modes. A failure throws the zero-based
comparison index. The expected success result is `Integer(4608)`.

```js
const values=[0,-0,1,-1,2,-2,1.5,-1.5,2147483647,-2147483648,2147483648,
  4294967295,9007199254740991,9007199254740992,1e-200,-1e-200,1e200,-1e200,
  Number.MIN_VALUE,Number.MAX_VALUE,Infinity,-Infinity,NaN,42];
function literal(n){
  if (Object.is(n,-0)) return "-0";
  if (Number.isNaN(n)) return "(0/0)";
  if (!Number.isFinite(n)) return n<0?"(-1/0)":"(1/0)";
  return String(n);
}
const formulas=["x+y","x-y","x*y","x/y","-x","+x","(x+y)*y","y"];
let expected=[];
for (let x of values) for (let y of values) {
  for(let expr of formulas) expected.push(literal(eval(expr)));
}
console.log(formulas.map((expr,i)=>"function op"+i+"(x,y){return "+expr+"}").join("\n"));
console.log("let xs=["+values.map(literal)+"],answers=["+expected+"];");
console.log("let first=[op0,op1,op2,op3],second=[op4,op5,op6,op7];");
console.log(`let checked=0;
for (let i=0;i<xs.length;i++) for (let j=0;j<xs.length;j++) {
  for(let k=0;k<4;k++){
    let fn=first[k];
    if(!Object.is(fn(xs[i],xs[j]),answers[checked]))throw checked;
    checked++;
  }
  for(let k=0;k<4;k++){
    let fn=second[k];
    if(!Object.is(fn(xs[i],xs[j]),answers[checked]))throw checked;
    checked++;
  }
}
checked`);
```
