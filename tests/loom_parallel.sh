#! /bin/bash

# Runs <copies> copies of a test in `unsync_generated` (tests/loom.rs), ignored
# or not, printing the output of any that fail.
#
#     $ tests/loom_parallel.sh 4 exhaustive_full
#     $ PROPTEST_CASES=1 tests/loom_parallel.sh 4 sampled_large
#
# Each copy gets LOOM_EXHAUSTIVE_SHARD=<i>/<copies>, so the copies of an
# exhaustive test split its programs between them. Other tests ignore it, so
# copies of `sampled_large` each run their own random cases.

set -uo pipefail

[[ $# -eq 2 && $1 =~ ^[1-9][0-9]*$ ]] || { echo "usage: $0 <copies> <test>"; exit 1; }
copies=$1
test=loom_tests::unsync_generated::$2

export RUSTFLAGS="--cfg loom"
bin=$(cargo +nightly test --test loom --release --no-run --message-format=json-render-diagnostics |
    jq -r 'select(.reason == "compiler-artifact" and .target.name == "loom" and .target.kind == ["test"]) | .executable')
if [ -z "$bin" ]; then
    echo "couldn't build the loom tests"
    exit 1
fi

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
pids=()
for i in $(seq 1 "$copies"); do
    LOOM_EXHAUSTIVE_SHARD="$i/$copies" "$bin" --include-ignored --exact "$test" >"$logs/$i.log" 2>&1 &
    pids[i]=$!
done

status=0
for i in $(seq 1 "$copies"); do
    if ! wait "${pids[i]}"; then
        status=1
        echo "Copy $i of $copies failed:"
        cat "$logs/$i.log"
    elif ! grep -q "test result: ok. 1 passed" "$logs/$i.log"; then
        status=1
        echo "Copy $i of $copies ran no test named $test:"
        cat "$logs/$i.log"
    fi
done
exit $status
