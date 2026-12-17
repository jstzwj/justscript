#!/usr/bin/env bash
# Compile and link each script from the repository root. Reuse the same
# object path to check that changes to the input really do trigger a relink.
set -euo pipefail

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cargo build --locked -p js-cli --features aot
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
echo 'AOT link and execution checks passed'
