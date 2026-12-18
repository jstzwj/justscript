#!/usr/bin/env python3
"""Compile each classic script and link it into the three-mode Rust test."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

# Each row gives source, completion (or exception and position) and the final
# global counter. -1 means no counter should have been installed.
CASES = {
    "arithmetic": ("40+2", "number:42", -1),
    "signed-zero": ("-0", "number:-0", -1),
    "nan": ("0/0", "number:NaN", -1),
    "overflow": ("2147483647 + 1", "number:2147483648", -1),
    "string": ('"4"+2', "string:[52, 50]", -1),
    "utf16": (r'"\uD800"+"a"', "string:[55296, 97]", -1),
    "bigint": ("41n+1n", "bigint:42", -1),
    "nullish": ("null ?? 42", "number:42", -1),
    "branch": ("var hits=0; false && hits++; hits===0", "Boolean(true)", 0),
    "loop": ("var hits=0; for(let i=0;i<7;i++) hits+=i; hits*2", "number:42", 21),
    "throw": ("var hits=0; hits++;\n1n+2; hits++;", "TypeError:2:1", 1),
    "tdz": ("var hits=5;\nx; let x=1;", "ReferenceError:2:1", 5),
}


# Include the main entry at index zero. A resumed caller is not a new entry.
CALLS = {
    "declaration": ("var hits=0; hits+=f(10); hits+=f(11); function f(x){return x*2} hits",
                    "number:42", 42, [1, 2]),
    "arguments": ("function f(x,y){return x+(y??2)} f(20)+f(19,1,0)", "number:42", -1, [1, 2]),
    "dynamic": ("function apply(f,x){return f(x)} const twice=x=>x*2; apply(twice,21)",
                "number:42", -1, [1, 1, 1]),
    "loop-call": ("function f(n){return n+1} var hits=0; for(let i=0;i<6;i++) hits+=f(i)*2; hits",
                  "number:42", 42, [1, 6]),
    "default": ("function add(x,y=2){return x+y} add(40)", "number:42", -1, [1, 1]),
    "named": ("const f=function self(n){if(n<1)return 40;return self(n-1)+1}; f(2)",
              "number:42", -1, [1, 3]),
    "bridge": ("function add(x){return x+2} bridge(add,40)", "number:42", -1, [1, 1]),
    "builtin": ('function f(x){return Number(x)+2} f("40")', "number:42", -1, [1, 1]),
    "mutual": ("function a(n){if(n<1)return 42;return b(n-1)} function b(n){return a(n)} a(3)",
               "number:42", -1, [1, 4, 3]),
    "nested-throw": ("function inner(x){\nreturn x+2}\nfunction middle(){return inner(1n)} middle()",
                     "TypeError:2:8", -1, [1, 1, 1]),
}
# The extra counters are totals over all functions in the object.
# The two native backends must also agree per function for every script.
PROPERTIES = {
    "large-literal": ("var a=[" + "{x:40,y:2}," * 2048 + "]; a[2047].x+a[0].y",
                      "number:42", -1, [1]),
    "branch-literal": ("function f(b){return {x:b?40:1,y:2}} f(true).x+f(false).y",
                       "number:42", -1, [1, 2]),
    "named-ic": ("var o={x:40}; for(let i=0;i<2;i++)o.x=o.x+1; o.x",
                 "number:42", -1, [1]),
    "dense-ic": ("var a=[10,20]; for(let i=0;i<2;i++)a[i]=a[i]+6; a[0]+a[1]",
                 "number:42", -1, [1]),
    "two-shapes": ("function get(o){return o.x} var o={x:1},p={y:0,x:20};"
                   "get(o)+get(p)+get(o)+get(p)", "number:42", -1, [1, 4]),
    "keys": ('function read(o,k){return o[k]} var o={x:10,y:11};'
             'read(o,"x")+read(o,"y")+read(o,"y")+read(o,"x")', "number:42", -1, [1, 4]),
    "method": ("var o={x:40,add(n){return this.x+n}}; o.add(2)", "number:42", -1, [1, 1]),
    "accessors": ("var o={y:20,get x(){return this.y+1},set x(v){this.y=v}};o.x=41;o.x",
                  "number:42", -1, [1, 1, 1]),
    "computed": ('var key="x"; var o={[key]:40}; o[key]+=2; o.x', "number:42", -1, [1]),
    "object-spread": ("var o={x:40}; var y={...o,other:2}; y.x+y.other", "number:42", -1, [1]),
    "prototype": ('var p={x:40},o={__proto__:p,x:1}; delete o.x; ("x" in o)?o.x+2:0',
                  "number:42", -1, [1]),
    "holes": ("var a=[1,,3]; var hits=1 in a?1:0; a[1]=38; a[0]+a[1]+a[2]", "number:42", 0, [1]),
    "length": ("var a=[1,2,3];a.length=1; a[2]=40;a.length+a[2]-1", "number:42", -1, [1]),
    "push": ("var a=[20,20]; a.push(2); a[0]+a[1]+a[2]", "number:42", -1, [1]),
    "symbol": ("var o={x:40}; var s=Symbol();o[s]=2; o[s]+o.x", "number:42", -1, [1]),
    "strict-write": ('"use strict"; var o=Object.freeze({x:1});\no.x=2', "TypeError:2:1", -1, [1]),
    "null-base": ("function f(o){return o.x} f(null)", "TypeError:1:22", -1, [1, 1]),
    "allocation-loop": ("var hits=0; for(let i=0;i<2000;i++){let x={value:i};"
                        "let a=[x]; hits+=a[0].value} hits", "number:1999000", 1999000, [1]),
}
# Each row has an independent expected result and per-body entry counts.
# A catch or finally continuation must resume the same native invocation.
UNWIND = {
    "escaped-closure": ("function make(x){return function inc(n){x+=n;return x}}"
                        "var next=make(39);next(1);next(2)", "number:42", -1, [1, 1, 2]),
    "siblings": ("function make(){let x=40;return {inc(){x++},read(){return x}}}"
                 "var pair=make();pair.inc();pair.inc();pair.read()", "number:42", -1, [1, 1, 2, 1]),
    "transitive": ("function make(x){return y=>z=>x+y+z} make(39)(1)(2)",
                   "number:42", -1, [1, 1, 1, 1]),
    "distinct-cells": ("function make(x){return ()=>++x} var a=make(8),b=make(22);a()+b()+a()",
                       "number:42", -1, [1, 2, 3]),
    "loop-cells": ("var a=[];for(let i=0;i<3;i++)a.push(()=>i); a[0]()+10*a[1]()+16*a[2]()",
                   "number:42", -1, [1, 3]),
    "lexical-this": ("var o={x:40,make(y){return ()=>this.x+y}};var f=o.make(2);f()",
                     "number:42", -1, [1, 1, 1]),
    "captured-catch": ("function f(){try{throw {x:40}}catch(e){return ()=>e.x+2}} f()()",
                       "number:42", -1, [1, 1, 1]),
    "captured-tdz": ("function f(){let g=()=>x; try{g()}catch(e){return e instanceof ReferenceError}let x=0} f()",
                     "Boolean(true)", -1, [1, 1, 1]),
    "captured-const": ("function f(){const x=10;return ()=>x=9}try{f()()}catch(e){e instanceof TypeError}",
                       "Boolean(true)", -1, [1, 1, 1]),
    "catch-return": ("var hits=0;function f(){try{throw 40}catch(e){return e+2}finally{hits++}}f()",
                     "number:42", 1, [1, 1]),
    "outer-finally": ("var hits=0;function f(){try{try{return 40}catch(e){}}finally{hits+=2}} f()+hits",
                      "number:42", 2, [1, 1]),
    "nested-finally": ("var hits=0;function f(){try{return 40}finally{try {hits++}finally{hits++}}}f()+hits",
                       "number:42", 2, [1, 1]),
    "inner-catch": ("var hits=0;function f(){try{throw 40}finally{hits++;try{throw 1}catch(e){hits+=e}}}"
                    "try{f()}catch(e){e+hits}", "number:42", 2, [1, 1]),
    "return-overrides": ("function f(){try{throw 1}finally{return 42}} f()", "number:42", -1, [1, 1]),
    "throw-overrides": ("function f(){try{return 1}finally{throw 42}}try{f()}catch(e){e}",
                        "number:42", -1, [1, 1]),
    "loop-unwind": ("var hits=0;for(let i=0;i<3;i++){try{if(i===0)continue;break}finally{hits+=21}}hits",
                    "number:42", 42, [1]),
    "continue-zero": ("function f(i){while(i<42){try{i++;continue}finally{}}return i}f(40)",
                      "number:42", -1, [1, 1]),
    "break-overrides": ("function f(){a:try{return 1}finally{break a}return 42} f()",
                        "number:42", -1, [1, 1]),
    "cross-frame": ("var hits=0;function inner(){throw new TypeError('test')}"
                    "function outer(){try{inner()}finally{hits++}}"
                    "try{outer()}catch(e){if(e instanceof TypeError)hits+=41} hits",
                    "number:42", 42, [1, 1, 1]),
    "resume-ic": ("var o={x:0};for(let i=0;i<3;i++){try{throw 1}catch(e){o.x=o.x+e}finally{o.x=o.x+13}}o.x",
                  "number:42", -1, [1]),
    "uncaught-finally": ("var hits=0;function inner(){\nthrow new TypeError('bad')}\n"
                         "function outer(){try{inner()}finally{hits++;try{throw 1}catch(e){hits++}}} outer()",
                         "TypeError:2:1", 2, [1, 1, 1]),
}

# Check settled effects after the engine drains jobs. Native entry counts
# include the first activation of each body, never a continuation.
RESUMPTION = {
    "for-of": ("var hits=0;for(const n of [10,11,21])hits+=n;hits", "number:42", 42, [1]),
    "for-of-close": ("var hits=0;const it={[Symbol.iterator](){return this},"
                     "next(){return {value:40}},return(){hits+=2;return {}}};"
                     "for(const x of it){hits+=x;break}hits", "number:42", 42, [1, 1, 1, 1]),
    "for-of-abrupt": ("var hits=0;function* g(){try{yield 40}finally{hits+=2;throw 99}}"
                      "try{for(const x of g())throw x}catch(e){hits+=e}hits",
                      "number:42", 42, [1, 1]),
    "iterator-rest": ("let [x,,...tail]=[40,99,2];x+tail[0]", "number:42", -1, [1]),
    "lazy-generator": ("var hits=0;function* g(a=++hits){hits++;yield a}g();hits",
                       "number:1", 1, [1, 0]),
    "yield-next": ("function* g(x=20,...rest){const n=yield x;return n+rest[0]}"
                   "const it=g(undefined,2);it.next().value+it.next(20).value",
                   "number:42", -1, [1, 1]),
    "yield-throw": ("function* g(){try{yield 1}catch(e){yield e+2}}"
                    "let it=g();it.next();it.throw(40).value", "number:42", -1, [1, 1]),
    "yield-finally": ("var hits=0;function* g(){try{yield 0}finally{hits++;yield 9;hits++}}"
                      "let it=g();it.next();it.return(40);it.next().value+hits",
                      "number:42", 2, [1, 1]),
    "yield-delegate": ("function* a(){let n=yield 20;return n+1}"
                       "function* b(){return (yield* a())+1}let it=b();"
                       "it.next().value+it.next(20).value", "number:42", -1, [1, 1, 1]),
    "yield-ic": ("var hits=0;function* g(o){for(let i=0;i<3;i++)yield o.x}"
                 "for(let x of g({x:14}))hits+=x;hits", "number:42", 42, [1, 1]),
    "escaped-generator": ("var hits=0;function make(x){return function*(){"
                          "try{return x+(yield 42)}finally{hits++}}}var it=make(40)();it.next().value",
                          "number:42", 1, [1, 1, 1]),
    "escaped-await": ("var hits=0,release;async function f(){let o={x:40};"
                      "const n=await new Promise(r=>release=r);hits=o.x+n}f();42",
                      "number:42", 42, [1, 1, 1]),
    "yield-params": ("var hits=0;function* g([a]){hits++;yield a}"
                     "try{g(null)}catch(e){if(e instanceof TypeError)hits+=42}hits",
                     "number:42", 42, [1, 0]),
    "async-close-throw": ("var hits=0;async function* g(){try{yield 40}finally{await 0;throw 99}}"
                          "async function f(){try{for await(let x of g())throw x}"
                          "catch(e){hits=e+2}}f();42", "number:42", 42, [1, 1, 1]),
    "await-order": ("var hits=0;async function f(){hits=1;await 0;hits=hits*2}"
                    "f();hits+=20;hits", "number:21", 42, [1, 1]),
    "await-cells": ("var hits=0;async function f(){let x=39;let inc=()=>++x;"
                    "await 0;inc();await 0;hits=inc()+1}f();42", "number:42", 42, [1, 1, 2]),
    "await-ic": ("var hits=0;async function f(o){for(let i=0;i<3;i++){await 0;hits+=o.x}}"
                 "f({x:14});42", "number:42", 42, [1, 1]),
    "await-reject": ("var hits=0;async function f(){try{await Promise.reject(40)}"
                     "catch(e){hits=e}finally{await 0;hits+=2}}f();42", "number:42", 42, [1, 1]),
    "await-finally": ("var hits=0;async function f(){try{return 40}finally{await 0;hits+=2}}"
                      "f().then(v=>hits+=v);42", "number:42", 42, [1, 1, 1]),
    "await-close": ("var hits=0;async function* g(){try{yield 40;yield 99}finally{await 0;hits+=2}}"
                    "async function f(){for await(let x of g()){hits+=x;break}}f();42",
                    "number:42", 42, [1, 1, 1]),
    "async-ticks": ("var hits=0,ticks=0;async function run(){"
                    "for await(let x of [Promise.resolve(2)])hits=ticks*20+x}"
                    "Promise.resolve().then(()=>ticks++).then(()=>ticks++).then(()=>ticks++);run();42",
                    "number:42", 42, [1, 1, 1, 1, 1]),
    "async-close-reject": ("var hits=0;function* g(){try{yield Promise.reject(40)}finally{hits+=2}}"
                           "async function run(){try{for await(let x of g())hits=99}catch(e){hits+=e}}"
                           "run();42", "number:42", 42, [1, 1, 1]),
    "async-from-sync": ("var hits=0;async function f(){for await(let x of [Promise.resolve(40),2])"
                        "hits+=x}f();42", "number:42", 42, [1, 1]),
    "async-delegate": ("var hits=0;async function* g(){yield 1;await 0;yield* [20,21]}"
                       "async function f(){for await(const v of g())hits+=v}f();42",
                       "number:42", 42, [1, 1, 1]),
    "async-queue": ("var hits=0;async function* g(){yield await 40;return Promise.resolve(2)}"
                    "let it=g();it.next().then(r=>hits=r.value);it.next().then(r=>hits+=r.value);42",
                    "number:42", 42, [1, 1, 1, 1]),
}

# load hits, store hits, dense hits (subset), misses, fills
IC = {
    "yield-ic": [2, 0, 0, 1, 1],
    "await-ic": [2, 0, 0, 1, 1],
    "resume-ic": [4, 4, 0, 5, 5],
    "named-ic": [1, 1, 0, 3, 3],
    "dense-ic": [1, 1, 2, 4, 4],
    "two-shapes": [2, 0, 0, 2, 2],
    "keys": [2, 0, 0, 2, 2],
    "allocation-loop": [3998, 0, 1999, 2, 2],
}
FIB = "function fib(n){if(n<2)return n;return fib(n-1)+fib(n-2)} "


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fib30", action="store_true", help="also run fib(30) in a release build")
    args = parser.parse_args()
    cases = {name: (*row, [1]) for name, row in CASES.items()}
    cases.update(CALLS)
    cases.update(PROPERTIES)
    cases.update(UNWIND)
    cases.update(RESUMPTION)
    cases["fib10"] = (FIB + "fib(10)", "number:55", -1, [1, 177])
    if args.fib30:
        cases["fib30"] = (FIB + "fib(30)", "number:832040", -1, [1, 2692537])
    subprocess.run(["cargo", "build", "--locked", "-p", "js-cli", "--features", "aot"], check=True)
    cli = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "debug/justscript"
    with tempfile.TemporaryDirectory() as tmp:
        for name, (source, expected, hits, entries) in cases.items():
            # Cargo tracks link arguments by name, so each object has a unique path.
            obj = Path(tmp).resolve() / f"{name}.o"
            (obj.parent / "case.js").write_text(source, encoding="utf-8")
            subprocess.run([cli, "--mode", "aot", "run", "case.js", "-o", obj],
                           cwd=tmp, check=True)
            build = subprocess.run([
                "cargo", "rustc", *(["--release"] if name == "fib30" else []), "--locked",
                "-p", "js-engine", "--features", "jit,aot",
                "--test", "modes", "--message-format=json-render-diagnostics", "--",
                "--cfg", "justscript_linked", "-C", f"link-arg={obj}",
            ], stdout=subprocess.PIPE, text=True, check=True)
            artifacts = (json.loads(line) for line in build.stdout.splitlines())
            binary, = [a["executable"] for a in artifacts if a.get("executable")
                       and a["target"]["name"] == "modes"]
            test = subprocess.run(
                [binary, "--exact", "linked_script_matches_both_vm_modes"],
                cwd=tmp, stdout=subprocess.PIPE, text=True, timeout=30,
                env=dict(os.environ, CASE_NAME=name, EXPECTED_RESULT=expected, EXPECTED_HITS=str(hits),
                         EXPECTED_ENTRIES=json.dumps(entries), EXPECTED_IC=json.dumps(IC.get(name))),
            )
            if test.returncode or "test result: ok. 1 passed" not in test.stdout:
                raise SystemExit(f"{name} failed or did not run\n{test.stdout}")
            ic = f", ic={IC[name]}" if name in IC else ""
            print(f"{name}: {expected}, hits={hits}, entries={entries}{ic}", flush=True)


if __name__ == "__main__":
    main()
