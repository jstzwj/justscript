#!/usr/bin/env bash
# Compile and link each script from the repository root. Reuse the same
# object path to check that changes to the input really do trigger a relink.
set -euo pipefail

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cargo build --locked -p js-cli --features jit,aot
cli="${CARGO_TARGET_DIR:-target}/debug/justscript"

link_script() {
    printf '%s\n' "$1" > "$work/input.js"
    "$cli" --mode aot run "$work/input.js" -o "$work/script.o" > "$work/stdout"
    test ! -s "$work/stdout"
    rm -- "$work/input.js"
    scripts/link-aot.sh "$work/script.o" "$work/host"
}

check_result() {
    local actual
    link_script "$1"
    actual=$("$work/host")
    if [[ "$actual" != "$2" ]]; then
        printf 'Expected %s for %s, got %s\n' "$2" "$1" "$actual" >&2
        exit 1
    fi
}

check_error() {
    link_script "$1"
    if "$work/host" > "$work/stdout" 2> "$work/stderr"; then
        printf 'Expected failure for %s\n' "$1" >&2
        exit 1
    fi
    test ! -s "$work/stdout"
    grep -F "$2" "$work/stderr"
    grep -F "input.js:$3" "$work/stderr"
}

check_result '40 + 2;' 'Integer(42)'
check_result 'var n=0; while(n<42) n++; n' 'Integer(42)'
check_result 'let s=0; for(let i=0;i<7;i++) s+=i; s*2' 'Integer(42)'
check_result '"4" + 2' 'String(JsString("42"))'

check_error '1n + 2' 'Uncaught TypeError' '1:1'
check_error 'var i=0; while(i<12000000) i++;' 'step budget exceeded' '1:'
check_result 'function inc(x){return x+1} inc(inc(40))' 'Integer(42)'
if "$work/host" --max-steps 6 > "$work/stdout" 2> "$work/stderr"; then
    echo "Expected nested call to exhaust the instruction budget" >&2
    exit 1
fi
grep -F "step budget exceeded" "$work/stderr"
grep -F "at inc (" "$work/stderr"
check_result 'var a=[10,20]; for(let i=0;i<2;i++)a[i]=a[i]+6; a[0]+a[1]' 'Integer(42)'
"$work/host" --stats > "$work/stdout" 2> "$work/stderr"
grep -F 'aot native entries: [1]' "$work/stderr"
grep -F 'ic_load_hits=1 ic_store_hits=1 ic_dense_hits=2 ic_misses=4 ic_fills=4' "$work/stderr"
check_result 'function make(x){return n=>x+=n} const f=make(39); f(1); f(2)' 'Integer(42)'
check_error 'function f(){try{throw new TypeError("bad")}finally{String(1)}} f()' 'Uncaught TypeError: bad' '1:18'
check_result 'function f(){try{return 42}finally{1}} f()' 'Integer(42)'
if "$work/host" --max-steps 5 > "$work/stdout" 2> "$work/stderr"; then
    echo "Expected budget exhaustion in a protected region" >&2
    exit 1
fi
grep -F 'step budget exceeded' "$work/stderr"

# Linked loops use separately compiled machine code, even in an AOT-only
# embedding. Both stores must be committed together on each complete trip.
check_result 'function pair(a,b,n){for(let i=0;i<n;i++){a[i]=i*0.5;b[i]=i+1}}
let a=new Array(256).fill(0),b=new Array(256).fill(0);pair(a,b,256);
a[255]===127.5 && b[255]===256 ? 42:0' 'Integer(42)'
"$work/host" --stats > "$work/stdout" 2> "$work/stderr"
grep -F 'trace_entries=1 trace_iterations=256 trace_stores=512 trace_exits=0' "$work/stderr"
# A conversion after a staged update throws. Ordinary lowering must perform
# the first write of that trip exactly once and preserve earlier writes.
check_result 'function update(a,b,n){try{while(--n>=0){a[n]+=1;b[n]*=3}}catch(e){return n+e}}
let a=new Array(64).fill(1), b=new Array(64).fill(2), hits=0;
b[25]={valueOf(){hits++;throw 17}};
update(a,b,64)===42 && hits===1 && a[25]===2 && a[24]===1 && b[26]===6?42:0' 'Integer(42)'
"$work/host" --stats > "$work/stdout" 2> "$work/stderr"
grep -F 'trace_entries=1 trace_iterations=38 trace_stores=76 trace_exits=1' "$work/stderr"
# An alias involving writes must preserve read-after-write ordering.
check_result 'function update(a,b,n){for(let i=0;i<n;i++){a[i]+=1;b[i]+=a[i]}}
let a=new Array(64).fill(20);update(a,a,64);a[63]' 'Integer(42)'

# Cross-function reductions must use the live closure on both arms.
check_result 'function make(x){return s=>s+x}
function run(a,b,n){let s=42;for(let i=0;i<n;i++){let f=i&1?a:b;s=f(s)}return s}
run(make(1),make(-1),1000)' 'Integer(42)'
"$work/host" --stats > "$work/stdout" 2> "$work/stderr"
grep -E 'fold_iterations=[1-9][0-9]{2}' "$work/stderr"
grep -E 'inlined_calls=[1-9][0-9]{2}' "$work/stderr"
# A scalar capture must be written back to the same binding read by an
# escaping closure. The running sum checks every intermediate value.
check_result 'function make(x){return [function(){x=(x+3)&255;return x},()=>x]}
function sum(f,n){let s=0;for(let i=0;i<n;i++)s+=f();return s}
let c=make(42);
sum(c[0],1024)===130560?c[1]():0' 'Integer(42)'
"$work/host" --stats > "$work/stdout" 2> "$work/stderr"
grep -E 'fold_iterations=[1-9][0-9]{2}' "$work/stderr"

# Elide only receivers with pure local uses and writable prototype paths.
check_result 'function P(x,y){this.x=x;this.y=y}
function run(n){let s=0;for(let i=0;i<n;i++){let p=new P(i,3);s+=p.x+p.y}return s}
let before=run(1000),writes=0;
Object.defineProperty(P.prototype,"x",{set(v){writes++},get(){return 4}});
before===502500 && run(1000)===7000 && writes===1000 ? 42:0' 'Integer(42)'
"$work/host" --stats > "$work/stdout" 2> "$work/stderr"
grep -E 'elided_allocations=[1-9][0-9]{2}' "$work/stderr"

# ES modules are bundled in graph order. Remove every JS source before
# linking to ensure import.meta, live bindings and TLA use the object image.
echo 'import "./dep.mjs"; export const flag=true' > "$work/cycle.mjs"
echo 'import "./cycle.mjs"; export let n=40; export function inc(){n++}' > "$work/dep.mjs"
echo 'import {n} from "./dep.mjs"; export const value=n' > "$work/extra.mjs"
cat > "$work/main.mjs" <<'JS'
import {n, inc} from 'dep.mjs';
const meta=import.meta;
inc();
const ns=await import('./dep.mjs');
const {value}=await import('./extra.mjs');
ns.inc();
if (meta !== import.meta || n !== ns.n || value !== 41) throw 0;
n
JS
for mode in interpret jit; do
    test "$("$cli" --mode "$mode" --jit-threshold 1 run --module "$work/main.mjs")" = 'Integer(42)'
done
if "$cli" --mode aot run --module "$work/main.mjs" -o "$work/dep.mjs" 2>"$work/error"; then
    echo "AOT overwrote an imported module" >&2
    exit 1
fi
grep -F 'overwrite' "$work/error"
"$cli" --mode aot run --module "$work/main.mjs" -o "$work/script.o"
rm "$work/cycle.mjs" "$work/main.mjs" "$work/dep.mjs" "$work/extra.mjs"
scripts/link-aot.sh "$work/script.o" "$work/host"
test "$("$work/host" --stats 2>"$work/entries")" = 'Integer(42)'
grep -F 'aot native entries: [1, 1, 2, 1, 1]' "$work/entries"
# AOT may inline an imported numeric leaf only while it is the live binding.
cat > "$work/math.mjs" <<'JS'
export function add(a,b){return a+b}
export function swap(){add=(a,b)=>a-b}
JS
cat > "$work/main.mjs" <<'JS'
import {add as op,swap} from './math.mjs';
let n=0;
for(let i=0;i<30;i++){if(i===25) swap();n=op(n,2)}
n+2
JS
for mode in interpret jit;do
    test "$("$cli" --mode "$mode" --jit-threshold 1 run --module "$work/main.mjs")" = 'Integer(42)'
done
"$cli" --mode aot run --module "$work/main.mjs" -o "$work/math.o"
rm "$work/main.mjs" "$work/math.mjs"
scripts/link-aot.sh "$work/math.o" "$work/math-host"
test "$("$work/math-host" --stats 2>"$work/math-stats")" = 'Integer(42)'
grep -E 'inlined_calls=[1-9]' "$work/math-stats"
echo 'AOT link and execution checks passed'
