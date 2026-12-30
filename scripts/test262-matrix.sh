#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
usage: scripts/test262-matrix.sh <profile|runtime|all> [test262-root] [output-dir] [interpret|jit|aot]

profiles:
  language-front-end  parse + Early Errors for test/language
  language-runtime    execution semantics for test/language
  built-ins-front-end parse + Early Errors for test/built-ins
  built-ins-runtime   execution semantics for test/built-ins
  annexB              separate front-end and runtime Annex B reports
  intl402             separate front-end and runtime ECMA-402 reports
  runtime             all four runtime reports without re-running the parser

Defaults:
  test262-root: test262/test262
  output-dir:  target/test262-results (target/test262-jit or target/test262-aot for native modes)
  backend:     interpret
EOF
}

profile=${1:-}
test262_root=${2:-test262/test262}
mode=${4:-interpret}
features=()
case "$mode" in
  interpret) output_root=${3:-target/test262-results} ;;
  aot)
    if [[ $(uname -s) != Linux ]] || ! command -v ld.lld >/dev/null; then
      echo "error: AOT tests require Linux and ld.lld" >&2
      exit 2
    fi
    output_root=${3:-target/test262-aot}
    features=(--features aot)
    ;;
  jit) output_root=${3:-target/test262-jit}; features=(--features jit) ;;
  *) usage >&2; exit 2 ;;
esac

if [[ -z "$profile" ]]; then
  usage
  exit 2
fi
if [[ ! -d "$test262_root/test" ]]; then
  echo "error: full Test262 checkout not found at $test262_root" >&2
  exit 2
fi
revision=$(git -C "$test262_root" rev-parse HEAD)
pinned=$(<test262-revision.txt)
fixes=$(<scripts/test262-fixes-revision.txt)
if [[ "$revision" != "$pinned" && "$revision" != "$fixes" ]] ||
   [[ -n $(git -C "$test262_root" status --porcelain -- test harness) ]]; then
  echo "error: use an unmodified Test262 checkout at $pinned or $fixes" >&2
  exit 2
fi

# Runtime profiles execute tens of thousands of variants and deliberately
# include stress loops. Build once with optimization, then invoke that exact
# binary so profile timings are not dominated by Rust's debug-mode overhead.
cargo build --locked --quiet --release -p js-test262 "${features[@]}"
# A later Cargo invocation may replace the binary for a different feature set.
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cp "${CARGO_TARGET_DIR:-target}/release/js-test262" "$work/js-test262"
runner=("$work/js-test262")

front_end() {
  local group=$1
  local directory=$2
  mkdir -p "$output_root/$group"
  "${runner[@]}" run "$test262_root" \
    --dir "$directory" \
    --json "$output_root/$group/front-end.json"
}

runtime() {
  local group=$1
  local directory=$2
  mkdir -p "$output_root/$group"
  "${runner[@]}" execute "$test262_root" --mode "$mode" \
    --dir "$directory" \
    --json "$output_root/$group/runtime.json"
}

run_profile() {
  case "$1" in
    language-front-end)
      front_end language-front-end test/language
      ;;
    language-runtime)
      runtime language-runtime test/language
      ;;
    built-ins-front-end)
      front_end built-ins-front-end test/built-ins
      ;;
    built-ins-runtime)
      runtime built-ins-runtime test/built-ins
      ;;
    annexB)
      front_end annexB test/annexB
      runtime annexB test/annexB
      ;;
    intl402)
      front_end intl402 test/intl402
      runtime intl402 test/intl402
      ;;
    *)
      echo "error: unknown Test262 profile: $1" >&2
      usage
      exit 2
      ;;
  esac
}

if [[ "$profile" == runtime ]]; then
  runtime language-runtime test/language
  runtime built-ins-runtime test/built-ins
  runtime annexB test/annexB
  runtime intl402 test/intl402
elif [[ "$profile" == all ]]; then
  run_profile language-front-end
  run_profile language-runtime
  run_profile built-ins-front-end
  run_profile built-ins-runtime
  run_profile annexB
  run_profile intl402
else
  run_profile "$profile"
fi
