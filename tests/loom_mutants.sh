#! /bin/bash

# Mutation check for the loom models (tests/loom.rs). Each mutant below breaks
# one thing that keeps readers and the writer off the same table at the same
# time, and the loom models must catch every one of them. See "Testing" in the
# README for why this exists and why it is done this way.
#
# Works on a temporary copy of the crate, so the working tree is never touched.
# Each mutant is applied to that copy, checked, then reverted. They share one
# target directory, so only the crate itself is rebuilt for each.
#
#     $ tests/loom_mutants.sh
#
# Each mutant is an exact text replacement that must match once. If the code it
# targets changes, it reports BROKEN instead of passing silently: update it.
#
# A mutant only counts as killed if the models fail with the message it
# expects (an extended regex), normally one of loom's errors for a table read
# and written at once (see `race` below). Any other failure (an assert on a
# table's value, loom giving up on a model that spins forever, an unrelated
# panic) is reported as WRONG KILL: the models failed, but not by catching the
# race.

set -uo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/crate"
tar -C "$repo" --exclude=./target --exclude=./.git --exclude=./.bin -cf - . |
    tar -C "$work/crate" -xf -

export RUSTFLAGS="--cfg loom"
export CARGO_TARGET_DIR="$work/target"

sync=src/primitives/sync.rs
lockless=src/primitives/lockless.rs

# Loom's messages when `TrackedCell` catches a read and a write (or two
# writes) of the same table: either they aren't ordered by happens-before
# ("Causality violation"), or one starts while the other is still in progress
# on another thread ("currently reading from cell").
race='Causality violation: Concurrent|currently (reading from|writing to) cell'

killed=0
failures=()

# mutant <name> <file> <expect> <old> <new>
#
# Only the models for the mutated primitive are run: the name's prefix (sync_
# or lockless_) is also the prefix of their test names.
mutant() {
    local name=$1 file=$2 expect=$3 old=$4 new=$5
    local path="$work/crate/$file"
    local filter="loom_tests::${name%%_*}_"
    cp "$path" "$path.orig"

    if ! python3 - "$path" "$old" "$new" <<'EOF'; then
import sys
path, old, new = sys.argv[1:]
src = open(path).read()
if src.count(old) != 1:
    sys.exit(f"matches {src.count(old)} times, expected 1")
open(path, "w").write(src.replace(old, new))
EOF
        echo "BROKEN    $name: the code it targets changed"
        failures+=("$name (broken)")
        mv "$path.orig" "$path"
        return
    fi

    local log="$work/$name.log"
    (cd "$work/crate" && timeout 1200 cargo +nightly test --test loom --release -- "$filter") >"$log" 2>&1
    local failed=false by=""
    if grep -q "could not compile" "$log"; then
        echo "BROKEN    $name: doesn't compile (see below)"
        tail -20 "$log"
        failures+=("$name (broken)")
    elif grep -q "test result: ok. 0 passed" "$log"; then
        echo "BROKEN    $name: no test matches $filter"
        failures+=("$name (broken)")
    elif grep -q "test result: ok" "$log"; then
        echo "SURVIVED  $name"
        failures+=("$name (survived)")
    elif grep -q "test result: FAILED" "$log"; then
        failed=true
        by=$(grep -oE '^test loom_tests::[a-z_]+ \.\.\. FAILED' "$log" |
            sed -E 's/^test loom_tests::([a-z_]+).*/\1/' | sort | tr '\n' ' ')
    elif grep -q "SIGABRT" "$log" && grep -qE "^thread 'loom_tests::[a-z_]+' .*panicked" "$log"; then
        # Loom caught the bug, then the test binary aborted: while cleaning up
        # after the failure, loom drops threads that never got to run, and a
        # read guard they own touches loom atomics outside an execution, which
        # panics again. The first panic in the log is loom's, which the check
        # for `expect` below still sees.
        failed=true
        by=$(grep -oE "^thread 'loom_tests::[a-z_]+'" "$log" |
            sed -E "s/^thread 'loom_tests::([a-z_]+)'/\1/" | sort -u | tr '\n' ' ')
        by+="(then aborted)"
    else
        # E.g. the timeout: not proof that the models see the bug.
        echo "BROKEN    $name: no test result (see below)"
        tail -20 "$log"
        failures+=("$name (broken)")
    fi

    if $failed; then
        if grep -qE "$expect" "$log"; then
            echo "killed    $name, by: $by"
            killed=$((killed + 1))
        else
            echo "WRONG KILL $name: failed without matching \"$expect\", by: $by"
            # The panic messages, to see what the models caught instead.
            grep -A2 "panicked at" "$log" | head -12
            failures+=("$name (wrong kill)")
        fi
    fi
    mv "$path.orig" "$path"
}

# sync::AsLock
#
# Not mutated here: weakening the SeqCst accesses in `read` and `write` (the
# reader's increment and reload, the writer's swap and counter loads). The
# handshake relies on them forming a single total order, but loom treats
# SeqCst accesses as AcqRel, so the models can't see that order or its
# absence. Under loom, `loom_seq_cst_fence` stands in for it, and the
# `*_no_fence` mutants check that the models catch the race when it's missing.
# Weakening the accesses themselves is invisible to the models: that argument
# is only checked by review (see the comment in `read`).

mutant sync_reader_skips_recheck "$sync" "$race" \
    'if self.active_table.0.load(Ordering::SeqCst) == table_ptr {' \
    'if true || self.active_table.0.load(Ordering::SeqCst) == table_ptr {'

mutant sync_writer_ignores_readers "$sync" "$race" \
    'while shard.0.load(Ordering::SeqCst) != 0 {' \
    'while false && shard.0.load(Ordering::SeqCst) != 0 {'

# The writer must wait on every shard a reader may have announced on, or it
# mutates the table under a reader on a shard it skipped. The single-shard
# models can't see this, so it checks that some model puts a reader on another
# shard while the writer waits.
mutant sync_writer_checks_first_shard_only "$sync" "$race" \
    'for shard in &*standby.readers {' \
    'for shard in standby.readers.iter().take(1) {'

mutant sync_reader_no_fence "$sync" "$race" \
    $'loom_seq_cst_fence();\n            if self.active_table' \
    $'if self.active_table'

mutant sync_writer_no_fence "$sync" "$race" \
    $'loom_seq_cst_fence();\n        for shard in' \
    $'for shard in'

mutant sync_guard_drop_relaxed "$sync" "$race" \
    'self.counter.fetch_sub(1, Ordering::Release);' \
    'self.counter.fetch_sub(1, Ordering::Relaxed);'

mutant sync_swap_relaxed "$sync" "$race" \
    $'let res = self.active_table.compare_exchange(\n            active_table,\n            standby_table,\n            Ordering::SeqCst,\n            Ordering::SeqCst,' \
    $'let res = self.active_table.compare_exchange(\n            active_table,\n            standby_table,\n            Ordering::Relaxed,\n            Ordering::Relaxed,'

# lockless::AsLockHandle

mutant lockless_writer_ignores_readers "$lockless" "$race" \
    'epoch <= *first_epoch_after_swap && *first_epoch_after_swap % 2 != 0' \
    'false && epoch <= *first_epoch_after_swap && *first_epoch_after_swap % 2 != 0'

mutant lockless_reader_no_fence "$lockless" "$race" \
    $'epoch.store(old_epoch + 1, Ordering::Release);\n        fence(Ordering::SeqCst);' \
    'epoch.store(old_epoch + 1, Ordering::Release);'

mutant lockless_writer_no_fence "$lockless" "$race" \
    $'// Make sure that swap occurs before recording the epoch.\n            fence(Ordering::SeqCst);' \
    '// Make sure that swap occurs before recording the epoch.'

mutant lockless_table_load_relaxed "$lockless" "$race" \
    'let active_table = unsafe { &*table.load(Ordering::SeqCst) };' \
    'let active_table = unsafe { &*table.load(Ordering::Relaxed) };'

mutant lockless_guard_drop_relaxed "$lockless" "$race" \
    'self.epoch.store(old_epoch + 1, Ordering::Release);' \
    'self.epoch.store(old_epoch + 1, Ordering::Relaxed);'

echo
echo "$killed killed, ${#failures[@]} not"
if [ ${#failures[@]} -ne 0 ]; then
    printf '  %s\n' "${failures[@]}"
    exit 1
fi
