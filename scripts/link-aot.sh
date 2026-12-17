#!/usr/bin/env bash
# Link a trusted, host-target JustScript object into the example Rust host.
set -euo pipefail

if (( $# < 1 || $# > 2 )); then
    echo "usage: scripts/link-aot.sh script.o [executable]" >&2
    exit 2
fi

# Cargo does not track a file referenced only by -C link-arg. Use a fresh
# path so replacing script.o always relinks even when its name stays the same.
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cp -- "$1" "$work/script.o"
target_dir=${CARGO_TARGET_DIR:-target}
output=${2:-$target_dir/aot-host}
if [[ "$1" -ef "$output" ]]; then
    echo "the executable would overwrite the input object" >&2
    exit 1
fi
if [[ -L "$output" || ( -e "$output" && ! -f "$output" ) ]]; then
    echo "the executable output must be a regular file" >&2
    exit 1
fi
cargo rustc --locked -p js-engine --features aot --example aot_host -- \
    --cfg justscript_linked -C "link-arg=$work/script.o"
cp -- "$target_dir/debug/examples/aot_host" "$output"
printf 'Linked %s\n' "$output"
