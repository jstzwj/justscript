#!/usr/bin/env bash
# Run the classic V8 Benchmark Suite (version 7) under JustScript (interpret)
# and under Node (V8), then print a side-by-side comparison.
#
# The suite is concatenated into one self-contained bundle (no `load()`), so
# both engines execute identical source. Each benchmark auto-calibrates its
# iteration count to ~1 s of wall time (capped), then reports microseconds per
# iteration and the official V7 score = 100 * reference / per_iter_us. Higher
# is faster. The "V8 ×" column is node_score / justscript_score.
#
# Usage: scripts/bench-v8.sh [--justscript-steps N] [--node /path/to/node]
#   --justscript-steps N   instruction-step budget for JustScript (default 2e9;
#                          the suite's heavy benches exceed the engine default)
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SUITE_DIR="$REPO_ROOT/benchmarks/v8-v7"
GEN_DIR="$REPO_ROOT/target/bench"
JUSTSCRIPT="$REPO_ROOT/target/release/justscript"
NODE="${NODE:-node}"
JS_STEPS=2000000000

while [[ $# -gt 0 ]]; do
  case "$1" in
    --justscript-steps) JS_STEPS="$2"; shift 2;;
    --node) NODE="$2"; shift 2;;
    *) echo "unknown arg: $1" >&2; exit 2;;
  esac
done

mkdir -p "$GEN_DIR"
BUNDLE="$GEN_DIR/v8-bundle.js"
TIMED="$GEN_DIR/v8-timed.js"

# --- assemble self-contained bundle (polyfill + base + all benches) ---------
python3 - "$SUITE_DIR" "$BUNDLE" <<'PY'
import sys, os
suite, out = sys.argv[1], sys.argv[2]
order = ["base.js","richards.js","deltablue.js","crypto.js","raytrace.js",
         "earley-boyer.js","regexp.js","splay.js","navier-stokes.js"]
parts = ['// --- print polyfill (no-op where print already exists) ---\n'
         'if (typeof print === "undefined") { var print = function(s) { console.log(String(s)); }; }\n\n']
for f in order:
    parts.append("// ===== load(%s) =====\n" % f)
    parts.append(open(os.path.join(suite, f)).read()); parts.append("\n")
open(out, "w").write("".join(parts))
print("bundle:", out, os.path.getsize(out), "bytes")
PY

# --- append the timed driver -------------------------------------------------
cat >> "$BUNDLE" <<'DRIVER'

// ===== timed driver (auto-calibrated ~1s/bench, V7 scoring) =====
print("=== V8 Benchmark Suite v7 — timed run ===");
var suites = BenchmarkSuite.suites;
for (var i = 0; i < suites.length; i++) {
  var s = suites[i];
  for (var j = 0; j < s.benchmarks.length; j++) {
    var b = s.benchmarks[j];
    try {
      b.Setup();
      var t0 = Date.now(); b.run(); var one = Date.now() - t0;   // calibrate
      if (one < 1) one = 1;
      var N = Math.floor(1000 / one);
      if (N < 1) N = 1;
      if (N > 20000) N = 20000;
      var t1 = Date.now();
      for (var k = 0; k < N; k++) b.run();
      var total = Date.now() - t1;
      b.TearDown();
      var perIterUs = (total * 1000) / N;
      var score = 100 * s.reference / perIterUs;
      print("RESULT\t" + b.name + "\titers=" + N + "\ttotal_ms=" + total +
            "\tper_iter_us=" + perIterUs.toFixed(2) + "\tscore=" + score.toFixed(2));
    } catch (e) {
      print("RESULT\t" + b.name + "\tERROR\t" + (e && e.message ? e.message : e));
    }
  }
}
print("=== done ===");
DRIVER
cp "$BUNDLE" "$TIMED"

# --- run both engines --------------------------------------------------------
echo ">>> JustScript (interpret, --max-steps $JS_STEPS)"
"$JUSTSCRIPT" run --max-steps "$JS_STEPS" "$TIMED" 2>&1 | grep '^RESULT' > "$GEN_DIR/justscript.out" || true
cat "$GEN_DIR/justscript.out"

echo ">>> Node (V8: $($NODE --version))"
"$NODE" "$TIMED" 2>&1 | grep '^RESULT' > "$GEN_DIR/node.out" || true
cat "$GEN_DIR/node.out"

# --- compare -----------------------------------------------------------------
python3 - "$GEN_DIR/justscript.out" "$GEN_DIR/node.out" <<'PY'
import sys, math
def load(p):
    d={}
    for line in open(p):
        f=line.rstrip("\n").split("\t")
        if len(f)<2 or f[0]!="RESULT": continue
        name=f[1]
        if len(f)>=3 and f[2]=="ERROR":
            d[name]=None; continue
        rec={}
        for kv in f[2:]:
            if "=" in kv:
                k,v=kv.split("=",1)
                try: rec[k]=float(v)
                except: rec[k]=v
        d[name]=rec
    return d
js=load(sys.argv[1]); nd=load(sys.argv[2])
names=[n for n in js if n in nd]
print("\n================ V8 Benchmark Suite v7 — JustScript vs Node(V8) ================")
print("%-14s %14s %14s %12s" % ("benchmark","justscript","node(V8)","V8 × faster"))
print("-"*60)
ratios=[]
for n in names:
    j=js[n]; nn=nd[n]
    if j is None or nn is None or "score" not in j or "score" not in nn:
        js_s = "ERR" if j is None else "%.0f"%j.get("score",float('nan'))
        nd_s = "ERR" if nn is None else "%.0f"%nn.get("score",float('nan'))
        print("%-14s %14s %14s %12s" % (n, js_s, nd_s, "-")); continue
    r = nn["score"]/j["score"] if j["score"]>0 else float('inf')
    ratios.append(r)
    print("%-14s %14s %14s %11.1f×" % (n, "%.0f"%j["score"], "%.0f"%nn["score"], r))
print("-"*60)
if ratios:
    gm = math.exp(sum(math.log(x) for x in ratios)/len(ratios))
    print("%-14s %14s %14s %11.1f×" % ("geomean",
        "%.0f"%math.exp(sum(math.log(js[n]["score"]) for n in names if js[n] and "score" in js[n])/len([1 for n in names if js[n] and "score" in js[n]])),
        "%.0f"%math.exp(sum(math.log(nd[n]["score"]) for n in names if nd[n] and "score" in nd[n])/len([1 for n in names if nd[n] and "score" in nd[n]])),
        gm))
print("\n(score = 100 * reference / per-iteration µs; higher is faster)")
PY
