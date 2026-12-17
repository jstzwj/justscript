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
echo 'AOT link and execution checks passed'
