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
unsync=src/primitives/unsync.rs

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
# or unsync_) is also the prefix of their test names.
mutant() {
    local name=$1 file=$2 expect=$3 old=$4 new=$5
    local path="$work/crate/$file"
    local filter="loom_tests::${name%%_*}_"
    printf '%s\0%s\0%s\0' "$file" "$old" "$new" >>"$work/targets"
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
        by=$(grep -oE '^test loom_tests::[a-z_:]+ \.\.\. FAILED' "$log" |
            sed -E 's/^test loom_tests::([a-z_:]+).*/\1/' | sort | tr '\n' ' ')
    else
        # E.g. the timeout, or an abort while loom cleans up after a failure
        # (see `LeakOnPanic`): not proof that the models see the bug.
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

mutant sync_reader_skips_recheck "$sync" "$race" \
    'if self.active_table.0.load(Ordering::Acquire) == table_ptr {' \
    'if true || self.active_table.0.load(Ordering::Acquire) == table_ptr {'

mutant sync_reload_relaxed "$sync" "$race" \
    'if self.active_table.0.load(Ordering::Acquire) == table_ptr {' \
    'if self.active_table.0.load(Ordering::Relaxed) == table_ptr {'

mutant sync_writer_ignores_readers "$sync" "$race" \
    'while shard.0.load(Ordering::Acquire) != 0 {' \
    'while false && shard.0.load(Ordering::Acquire) != 0 {'

mutant sync_writer_loads_relaxed "$sync" "$race" \
    'while shard.0.load(Ordering::Acquire) != 0 {' \
    'while shard.0.load(Ordering::Relaxed) != 0 {'

# The writer must wait on every shard a reader may have announced on, or it
# mutates the table under a reader on a shard it skipped. The single-shard
# models can't see this, so it checks that some model puts a reader on another
# shard while the writer waits.
mutant sync_writer_checks_first_shard_only "$sync" "$race" \
    'for shard in &*standby.readers {' \
    'for shard in standby.readers.iter().take(1) {'

mutant sync_reader_no_fence "$sync" "$race" \
    $'fence(Ordering::SeqCst);\n            if self.active_table' \
    $'if self.active_table'

mutant sync_writer_no_fence "$sync" "$race" \
    $'fence(Ordering::SeqCst);\n        for shard in' \
    $'for shard in'

mutant sync_guard_drop_relaxed "$sync" "$race" \
    'self.counter.fetch_sub(1, Ordering::Release);' \
    'self.counter.fetch_sub(1, Ordering::Relaxed);'

mutant sync_swap_relaxed "$sync" "$race" \
    $'let res = self.active_table.compare_exchange(\n            active_table,\n            standby_table,\n            Ordering::Release,\n            Ordering::Relaxed,' \
    $'let res = self.active_table.compare_exchange(\n            active_table,\n            standby_table,\n            Ordering::Relaxed,\n            Ordering::Relaxed,'

# unsync::AsLockHandle

mutant unsync_reader_fence_acqrel "$unsync" "$race" \
    $'epoch.store(old_epoch + 1, Ordering::Release);\n        fence(Ordering::SeqCst);' \
    $'epoch.store(old_epoch + 1, Ordering::Release);\n        fence(Ordering::AcqRel);'

mutant unsync_reader_epoch_store_relaxed "$unsync" "$race" \
    $'epoch.store(old_epoch + 1, Ordering::Release);\n        fence(Ordering::SeqCst);' \
    $'epoch.store(old_epoch + 1, Ordering::Relaxed);\n        fence(Ordering::SeqCst);'

mutant unsync_writer_fence_acqrel "$unsync" "$race" \
    $'// reordered after a later load.\n            fence(Ordering::SeqCst);' \
    $'// reordered after a later load.\n            fence(Ordering::AcqRel);'

mutant unsync_table_load_relaxed "$unsync" "$race" \
    'let active_table = unsafe { &*table.load(Ordering::Acquire) };' \
    'let active_table = unsafe { &*table.load(Ordering::Relaxed) };'

mutant unsync_swap_relaxed "$unsync" "$race" \
    $'writer.active_table,\n                Ordering::Release,' \
    $'writer.active_table,\n                Ordering::Relaxed,'

mutant unsync_await_epoch_relaxed "$unsync" "$race" \
    'Some(table_and_epoch) => table_and_epoch.epoch.load(Ordering::Acquire),' \
    'Some(table_and_epoch) => table_and_epoch.epoch.load(Ordering::Relaxed),'

mutant unsync_swap_epoch_relaxed "$unsync" "$race" \
    'let first_epoch_after_swap = table_and_epoch.epoch.load(Ordering::Acquire);' \
    'let first_epoch_after_swap = table_and_epoch.epoch.load(Ordering::Relaxed);'

mutant unsync_guard_drop_relaxed "$unsync" "$race" \
    'self.epoch.store(old_epoch + 1, Ordering::Release);' \
    'self.epoch.store(old_epoch + 1, Ordering::Relaxed);'

# Coverage: every non-Relaxed ordering in src/, fences' included, must be
# weakened by some mutant above, or be exempt below with a reason, so that a
# new ordering can't land without a mutant showing the models need it. In
# unsync, the mutant must weaken only that ordering, by one step (see `steps`),
# which also shows it isn't stronger than needed. Elsewhere, removing it also
# counts.
#
# exempt <file> <text> <reason>: <text> must match exactly once.
exempt() {
    printf '%s\0%s\0' "$1" "$2" >>"$work/exempt"
}

exempt "$unsync" 'let old_epoch = epoch.load(Ordering::Acquire);' \
    'Only needed for a guard dropped on another thread with no sync back, where read can panic "Reader is not reentrant" first, so no model can show it.'

touch "$work/targets" "$work/exempt"
uncovered=$(cd "$repo" && python3 - "$work/targets" "$work/exempt" "$unsync" <<'PY'
import glob, re, sys

def records(path, n):
    fields = open(path).read().split("\0")[:-1]
    return [fields[i:i + n] for i in range(0, len(fields), n)]

one_step = sys.argv[3]
token = re.compile(r"Ordering::(SeqCst|Acquire|Release|AcqRel)")
orderings = ["SeqCst", "AcqRel", "Acquire", "Release", "Relaxed"]
# What `one_step` needs a mutant to weaken each ordering to.
steps = {
    "SeqCst": ["AcqRel"],
    "AcqRel": ["Acquire", "Release"],
    "Acquire": ["Relaxed"],
    "Release": ["Relaxed"],
}

weakened = {}  # (file, offset) -> the orderings mutants weakened it to
for file, old, new in records(sys.argv[1], 3):
    src = open(file).read()
    if src.count(old) != 1:
        continue  # reported as BROKEN above
    start = src.find(old)
    to = {o for o in orderings if new.count(f"Ordering::{o}") > old.count(f"Ordering::{o}")}
    fewer = sum(max(0, old.count(f"Ordering::{o}") - new.count(f"Ordering::{o}")) for o in orderings)
    if file == one_step and fewer != 1:
        continue  # it shows only that the orderings it weakens are needed together
    for m in token.finditer(old):
        if new.count(m.group()) < old.count(m.group()):
            weakened.setdefault((file, start + m.start()), set()).update(to)
exempt = set()
for file, text in records(sys.argv[2], 2):
    src = open(file).read()
    if src.count(text) != 1:
        print(f"{file}: exempt text matches {src.count(text)} times, expected 1: {text!r}")
        continue
    start = src.find(text)
    for m in token.finditer(text):
        exempt.add((file, start + m.start()))

for file in sorted(glob.glob("src/**/*.rs", recursive=True)):
    src = open(file).read()
    for m in token.finditer(src):
        line_start = src.rfind("\n", 0, m.start()) + 1
        line = src[line_start:src.find("\n", m.start())]
        code = line.split("//")[0]
        if m.start() - line_start >= len(code):
            continue  # in a comment
        where = f"{file}:{src.count(chr(10), 0, m.start()) + 1}: {line.strip()}"
        key = (file, m.start())
        if key in exempt:
            continue
        if file == one_step:
            for step in steps[m.group(1)]:
                if step not in weakened.get(key, set()):
                    print(f"{where} (no mutant weakens it to {step})")
        elif key not in weakened:
            print(where)
PY
)
if [ -n "$uncovered" ]; then
    echo
    echo "Orderings no mutant checks (add a mutant, or an exemption with a reason):"
    printf '%s\n' "$uncovered" | sed 's/^/  /'
    failures+=("coverage")
fi

echo
echo "$killed killed, ${#failures[@]} not"
if [ ${#failures[@]} -ne 0 ]; then
    printf '  %s\n' "${failures[@]}"
    exit 1
fi
