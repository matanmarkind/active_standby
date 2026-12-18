#! /bin/bash

# Runs loom's FAST programs under Miri's GenMC mode, <jobs> at a time, printing
# each program's result as it finishes, then the output of any that failed.
# Needs Miri built with GenMC as the `miri` toolchain (see "GenMC" in
# tests/README.md).
#
#     $ tests/genmc.sh 4

set -uo pipefail

[[ $# -eq 1 && $1 =~ ^[1-9][0-9]*$ ]] || { echo "usage: $0 <jobs>"; exit 1; }

export RUSTFLAGS="--cfg genmc"
# GenMC requires Stacked Borrows off; the Miri tests check aliasing. Verbose,
# for the count of complete executions.
export MIRIFLAGS="-Zmiri-genmc -Zmiri-disable-stacked-borrows -Zmiri-genmc-verbose"
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
export logs

run() { cargo +miri miri test --release --quiet --test genmc -- "$1"; }
# A program fails if any execution does, or if none completes: every one ended
# at a wait (see `Backoff` in src/types.rs), so its writer never finishes.
check() {
    if run "$1" >"$logs/$1.log" 2>&1 && ! grep -q "complete executions explored: 0$" "$logs/$1.log"; then
        echo "ok $1"
    else
        touch "$logs/$1.failed"
        echo "FAILED $1"
    fi
}
export -f run check

if ! run list >"$logs/programs" 2>"$logs/list.log" || [ ! -s "$logs/programs" ]; then
    echo "couldn't list the programs:"
    cat "$logs/list.log"
    exit 1
fi
count=$(wc -l <"$logs/programs")
seq 0 $((count - 1)) | xargs -P "$1" -I{} bash -c 'check {}'

failed=0
for ((i = 0; i < count; i++)); do
    if [ -e "$logs/$i.failed" ]; then
        failed=$((failed + 1))
        echo "Program $i failed: $(sed -n "$((i + 1))p" "$logs/programs")"
        cat "$logs/$i.log"
    fi
done
echo "$failed of $count programs failed"
[ "$failed" -eq 0 ]
