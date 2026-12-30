#!/usr/bin/env python3
"""Measure V8 v7 workloads, optimized functions or guarded numeric loops, one engine per run."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SUITE = {
    "richards": ["Richards"], "deltablue": ["DeltaBlue"], "raytrace": ["RayTrace"],
    "navier-stokes": ["NavierStokes"], "splay": ["Splay"], "earley-boyer": ["Earley", "Boyer"],
    "regexp": ["RegExp"], "crypto": ["Encrypt", "Decrypt"],
}
LOOPS = {
    "branch": """function fold(n,x){
        let s=0,t=0;
        for(let i=0;i<n;i++){if(i&1)s+=x;else s-=1;t+=s}
        return s+t
    }
    function run(){if(fold(60000,2)!==900000000) throw 'branch'}""",
    "dense": """var a=new Array(60000).fill(2);
    function scale(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i]*i;return s}
    function run(){if(scale(a,60000)!==3599940000) throw 'dense'}""",
    "store": """var a=new Array(60000).fill(1), b=new Array(60000).fill(2);
    function scale(a,b,n){for(let i=0;i<n;i++)a[i]=b[i]+i}
    function run(){scale(a,b,60000); if(a[0]!==2||a[59999]!==60001) throw 'store'}""",
}
FUNCTIONS = {
    "methods": """function route(o,x){return o.add(x)*2}
    var o={n:2,add(x){return this.n+x}};
    function run(){let s=0;for(let i=0;i<30000;i++)s+=route(o,i);
        if(s!==900090000) throw 'methods'}""",
    "layouts": """function read(o,x){if(x&1)return o.n+x;return o.n-x}
    var a={n:1},b={m:0,n:2};
    function run(){let s=0;for(let i=0;i<30000;i++)s+=read(i&1?a:b,i);
        if(s!==60000)throw 'layouts'}""",
    "construct": """function Point(x,y){this.x=x;this.y=y}
    function run(){let s=0;for(let i=0;i<30000;i++){let p=new Point(i,2);s+=p.x+p.y}
        if(s!==450045000)throw 'construct'}""",
    "capture": """function make(x){return function next(){x=(x+3)&255;return x}}
    function run(){let next=make(0),s=0;for(let i=0;i<32768;i++)s+=next();
        if(s!==4177920)throw 'capture'}""",
}
OBJECTS = {
    "inherited": """var parent={n:7},middle={flag:true},o={x:1};
    Object.setPrototypeOf(middle,parent);Object.setPrototypeOf(o,middle);
    function run(){let s=0;for(let i=0;i<30000;i++)s+=o.n;
        if(s!==210000)throw 'inherited'}""",
    "dispatch": """var parent={add(x){return this.n+x}},o={n:2};
    Object.setPrototypeOf(o,parent);
    function run(){let h={o},s=0;for(let i=0;i<30000;i++)s+=h.o.add(i);
        if(s!==450045000)throw 'dispatch'}""",
    "twoMethods": """function route(o,x){return o.f(x)+1}
    var a={n:5},b={n:7};
    Object.setPrototypeOf(a,{f(x){return this.n+x}});
    Object.setPrototypeOf(b,{f(x){return this.n-x}});
    function run(){let s=0;for(let i=0;i<30000;i++)s+=route(i&1?a:b,i);
        if(s!==225000)throw 'twoMethods'}""",
}
ARRAYS = {
    "countdown": """var a=new Array(30000).fill(3.75),b=new Array(30000).fill(0);
    function copy(a,b,n){var j=0;while(--n>=0){var x=a[n];b[j++]=(x|0)+n}return n}
    for(var t=0;t<16;t++)copy(a,b,0);
    function run(){if(copy(a,b,30000)!==-1||b[0]!==30002||b[29999]!==3)throw 'countdown'}""",
    "paired": """var a=new Array(30000).fill(0),b=new Array(30000).fill(0);
    function pair(a,b,n){for(let i=0;i<n;i++){a[i]=i*0.5;b[i]=i+1}}
    for(var t=0;t<16;t++)pair(a,b,0);
    function run(){pair(a,b,30000);if(a[29999]!==14999.5||b[29999]!==30000)throw 'paired'}""",
    "compound": """var a=new Array(30000).fill(1),b=new Array(30000).fill(2),calls=0;
    function add(a,b,c,n){for(let i=0;i<n;i++){a[i]+=b[i]*c[i]}}
    for(var t=0;t<16;t++)add(a,b,b,0);
    function run(){add(a,b,b,30000);calls++;
        if(a[0]!==1+4*calls||a[29999]!==a[0])throw 'compound'}""",
}
DRIVER = """
(function(){
 var start = Date.now();
 __case.run();
 var first = Date.now()-start;
 var warmN=0, warmStart=Date.now();
 do { __case.run(); warmN++; } while(warmN<MINIMUM || Date.now()-warmStart<WARM);
 var warmMs=Date.now()-warmStart;
 var batches=[];
 for(var i=0;i<7;i++){
   var begin = Date.now(), reps=0, elapsed;
   do {
     __case.run();
     reps++;
     elapsed=Date.now()-begin;
   } while(elapsed<180);
   batches.push([elapsed,reps]);
 }
 __case.TearDown();
 console.log('MEASURE '+JSON.stringify([first,warmMs,warmN,batches]));
})();"""
COUNTERS = ("trace_stores", "trace_compilations", "trace_compile_failures", "trace_iterations",
            "trace_entries", "trace_deopts", "trace_widenings", "type_samples",
            "ic_dense_hits", "ic_misses", "ic_store_hits",
            "function_compilations", "function_compile_failures", "function_entries",
            "function_inlines", "frame_elisions", "resident_calls", "forwarded_calls",
            "prototype_hits", "polymorphic_inlines", "method_calls", "function_bailouts", "shape_hits",
            "argument_compilations", "argument_entries", "argument_bailouts")


def programs(group):
    groups = {"loops": LOOPS, "functions": FUNCTIONS, "objects": OBJECTS, "arrays": ARRAYS}
    if group in groups:
        for name, source in groups[group].items():
            yield name, source + "\nvar __case={run:run,TearDown:function(){}};\n"
        return
    folder = ROOT / "benchmarks/v8-v7"
    for file, cases in SUITE.items():
        for index, name in enumerate(cases):
            source = (folder/"base.js").read_text()+"\n"+(folder/(file+".js")).read_text()+"\n"
            if name == "Decrypt":
                source += "BenchmarkSuite.suites[0].benchmarks[0].run();\n"
            yield name, source + (f'var __case=BenchmarkSuite.suites[0].benchmarks[{index}]; '
                                  f'if(__case.name!=="{name}")throw "wrong benchmark"; __case.Setup();\n')


def counters(stderr, name):
    counts = {key: sum(map(int, re.findall(rf"\b{key}=(\d+)", stderr))) for key in COUNTERS}
    if counts["trace_compile_failures"] or counts["function_compile_failures"]:
        raise SystemExit(f"{name}: second-tier compilation failed")
    return counts


def coverage(binary, path, source):
    # Paired processes exclude setup (including the suite RNG) and teardown.
    rows = []
    for n in (0, 3):
        path.write_text(source+f"\nfor (var loop=0;loop<{n};loop++) __case.run();42;")
        proc = subprocess.run([binary, "--mode", "jit", "--max-steps", "30000000000",
                               "--jit-stats", "run", path], text=True, capture_output=True, timeout=270)
        if proc.returncode or proc.stdout.strip() != "Integer(42)":
            raise SystemExit(f"{path.stem}: coverage failed {proc.stderr[-500:]}")
        rows.append(counters(proc.stderr, path.stem))
    return dict(setup=rows[0], setup_and_three=rows[1],
                delta={key: rows[1][key]-rows[0][key] for key in COUNTERS})


def measure(binary, node, path):
    if node:
        cmd = [binary, "-e", 'require("node:vm").runInThisContext('
               'require("node:fs").readFileSync(process.argv[1], "utf8"))', path]
    else:
        cmd = [binary, "--mode", "jit", "--max-steps", "120000000000", "--jit-stats", "run", path]
    proc = subprocess.run(cmd, text=True, capture_output=True, timeout=270)
    match = re.search("^MEASURE (.*)$", proc.stdout, re.M)
    if proc.returncode or not match:
        raise SystemExit(f"{path.stem} failed: {proc.stderr[-800:]} {proc.stdout[-300:]}")
    first, ms, n, batches = json.loads(match[1])
    if len(batches) != 7 or any(elapsed < 180 or reps < 1 for elapsed, reps in batches):
        raise ValueError(f"Invalid sample from {path.stem}")
    counts = counters(proc.stderr, path.stem)
    return dict(first_ms=first, warm_ms=ms, warm_n=n, batches_ms_count=batches,
                median_ms=statistics.median(t/c for t, c in batches), counters=counts)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    engine = parser.add_mutually_exclusive_group(required=True)
    engine.add_argument("--cli", type=Path)
    engine.add_argument("--node")
    parser.add_argument("--group", choices=["v7", "loops", "functions", "objects", "arrays"], default="v7")
    parser.add_argument("--require-traces", action="store_true")
    parser.add_argument("--require-functions", action="store_true",
                        help="check successful executions separately from setup")
    parser.add_argument("--require-resident", action="store_true",
                        help="also require calls completed inside the native caller in the functions group")
    parser.add_argument("--only", nargs="+")
    args = parser.parse_args()
    binary = shutil.which(args.node) if args.node else args.cli.resolve()
    if not binary or not Path(binary).is_file():
        parser.error("missing executable")
    if args.require_resident:
        if args.group != "functions":
            parser.error("--require-resident requires --group functions")
        args.require_functions = True
    if args.node and (args.require_traces or args.require_functions):
        parser.error("tier checks need a JIT build")
    if args.require_functions and args.group in ("loops", "arrays"):
        parser.error("use --require-traces for numeric loop groups")
    programs_by_name = dict(programs(args.group))
    loops = args.group == "loops"
    driver = DRIVER.replace("MINIMUM", "19" if args.group != "v7" else "2").replace("WARM", "1000" if args.group != "v7" else "300")
    report = dict(group=args.group, platform=platform.platform(), results={},
                  binary_sha256=hashlib.sha256(Path(binary).read_bytes()).hexdigest())
    if hasattr(os, "sched_getaffinity"):
        report["affinity"] = sorted(os.sched_getaffinity(0))
    if args.node:
        report["node_v8"] = subprocess.check_output(
            [binary, "-p", "process.version+' / '+process.versions.v8"], text=True).strip()
    with tempfile.TemporaryDirectory() as work:
        for name in args.only or programs_by_name:
            if name not in programs_by_name:
                parser.error(f"Unknown workload {name}")
            path = Path(work)/(name+".js")
            path.write_text(programs_by_name[name]+driver)
            row = measure(binary, args.node, path)
            row["source_sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
            stores = args.group == "arrays" or name in ("Encrypt", "Decrypt", "NavierStokes")
            if args.require_traces and loops and not row["counters"]["trace_iterations"]:
                raise SystemExit(f"{name}: no optimized trips")
            if args.require_functions or (args.require_traces and stores):
                row["coverage"] = coverage(binary, path, programs_by_name[name])
            if args.require_traces and stores and row["coverage"]["delta"]["trace_stores"] <= 0:
                raise SystemExit(f"{name}: no optimized array stores beyond setup")
            if args.require_functions:
                counts = row["coverage"]["delta"]
                if args.require_resident and counts["resident_calls"] <= 0:
                    raise SystemExit(f"{name}: no resident calls beyond setup")
                required = {"NavierStokes": ["trace_iterations"], "RegExp": ["argument_entries"],
                            "methods": ["function_entries", "frame_elisions", "function_inlines", "shape_hits"],
                            "inherited": ["prototype_hits"],
                            "dispatch": ["prototype_hits", "method_calls"],
                            "twoMethods": ["polymorphic_inlines", "frame_elisions"],
                            "Richards": ["function_entries", "frame_elisions", "prototype_hits", "method_calls"],
                            "DeltaBlue": ["function_entries", "function_inlines", "prototype_hits", "method_calls"]}
                for key in required.get(name, ["function_entries", "frame_elisions"]):
                    if counts[key] <= 0:
                        raise SystemExit(f"{name}: no {key} beyond setup")
            report["results"][name] = row
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
