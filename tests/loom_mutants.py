#!/usr/bin/env python3

"""Mutation check for the loom models (tests/loom.rs).

Each mutant below breaks one thing that keeps readers and the writer off the
same table at the same time, and the loom models must catch every one of them. See "Testing" in
the README for why this exists and why it is done this way.

Works on a temporary copy of the crate, so the working tree is never touched.
Each mutant is applied to that copy, checked, then reverted. They share one
target directory, so only the crate itself is rebuilt for each.

    $ tests/loom_mutants.py

Each mutant is an exact text replacement that must match once. If the code it
targets changes, it reports BROKEN instead of passing silently: update it.

A mutant only counts as killed if the models fail with one of loom's errors
for a table read and written at once (`RACE` below). Any other failure (an
assert on a table's value, loom giving up on a model that spins forever, an
unrelated panic) is reported as WRONG KILL: the models failed, but not by
catching the race.
"""

import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import NamedTuple


class Mutant(NamedTuple):
    # Its prefix (sync_ or unsync_) is also the prefix of the names of the
    # mutated primitive's models, the only ones run.
    name: str
    file: str
    old: str
    new: str


SYNC = "src/primitives/sync.rs"
UNSYNC = "src/primitives/unsync.rs"

# Loom's messages when `TrackedCell` catches a read and a write (or two
# writes) of the same table: either they aren't ordered by happens-before
# ("Causality violation"), or one starts while the other is still in progress
# on another thread ("currently reading from cell").
RACE = "Causality violation: Concurrent|currently (reading from|writing to) cell"

TIMEOUT_SECS = 1200

MUTANTS = [
    # sync::AsLock
    Mutant(
        "sync_reader_skips_recheck",
        SYNC,
        "if self.active_table.0.load(Ordering::Acquire) == table_ptr {",
        "if true || self.active_table.0.load(Ordering::Acquire) == table_ptr {",
    ),
    Mutant(
        "sync_reload_relaxed",
        SYNC,
        "if self.active_table.0.load(Ordering::Acquire) == table_ptr {",
        "if self.active_table.0.load(Ordering::Relaxed) == table_ptr {",
    ),
    Mutant(
        "sync_writer_ignores_readers",
        SYNC,
        "while shard.0.load(Ordering::Acquire) != 0 {",
        "while false && shard.0.load(Ordering::Acquire) != 0 {",
    ),
    Mutant(
        "sync_writer_loads_relaxed",
        SYNC,
        "while shard.0.load(Ordering::Acquire) != 0 {",
        "while shard.0.load(Ordering::Relaxed) != 0 {",
    ),
    # The writer must wait on every shard a reader may have announced on, or it
    # mutates the table under a reader on a shard it skipped. The single-shard
    # models can't see this, so it checks that some model puts a reader on
    # another shard while the writer waits.
    Mutant(
        "sync_writer_checks_first_shard_only",
        SYNC,
        "for shard in &*standby.readers {",
        "for shard in standby.readers.iter().take(1) {",
    ),
    Mutant(
        "sync_reader_no_fence",
        SYNC,
        "fence(Ordering::SeqCst);\n            if self.active_table",
        "if self.active_table",
    ),
    Mutant(
        "sync_writer_no_fence",
        SYNC,
        "fence(Ordering::SeqCst);\n        for shard in",
        "for shard in",
    ),
    Mutant(
        "sync_guard_drop_relaxed",
        SYNC,
        "self.counter.fetch_sub(1, Ordering::Release);",
        "self.counter.fetch_sub(1, Ordering::Relaxed);",
    ),
    Mutant(
        "sync_swap_relaxed",
        SYNC,
        "let res = self.active_table.compare_exchange(\n"
        "            active_table,\n"
        "            standby_table,\n"
        "            Ordering::Release,\n"
        "            Ordering::Relaxed,",
        "let res = self.active_table.compare_exchange(\n"
        "            active_table,\n"
        "            standby_table,\n"
        "            Ordering::Relaxed,\n"
        "            Ordering::Relaxed,",
    ),
    # unsync::AsLockHandle
    Mutant(
        "unsync_reader_fence_acqrel",
        UNSYNC,
        "epoch.store(old_epoch + 1, Ordering::Release);\n        fence(Ordering::SeqCst);",
        "epoch.store(old_epoch + 1, Ordering::Release);\n        fence(Ordering::AcqRel);",
    ),
    Mutant(
        "unsync_reader_epoch_store_relaxed",
        UNSYNC,
        "epoch.store(old_epoch + 1, Ordering::Release);\n        fence(Ordering::SeqCst);",
        "epoch.store(old_epoch + 1, Ordering::Relaxed);\n        fence(Ordering::SeqCst);",
    ),
    Mutant(
        "unsync_writer_fence_acqrel",
        UNSYNC,
        "// reordered after a later load.\n            fence(Ordering::SeqCst);",
        "// reordered after a later load.\n            fence(Ordering::AcqRel);",
    ),
    Mutant(
        "unsync_table_load_relaxed",
        UNSYNC,
        "let active_table = unsafe { &*table.load(Ordering::Acquire) };",
        "let active_table = unsafe { &*table.load(Ordering::Relaxed) };",
    ),
    Mutant(
        "unsync_swap_relaxed",
        UNSYNC,
        "writer.active_table,\n                Ordering::Release,",
        "writer.active_table,\n                Ordering::Relaxed,",
    ),
    Mutant(
        "unsync_await_epoch_relaxed",
        UNSYNC,
        "Some(table_and_epoch) => table_and_epoch.epoch.load(Ordering::Acquire),",
        "Some(table_and_epoch) => table_and_epoch.epoch.load(Ordering::Relaxed),",
    ),
    Mutant(
        "unsync_swap_epoch_relaxed",
        UNSYNC,
        "let first_epoch_after_swap = table_and_epoch.epoch.load(Ordering::Acquire);",
        "let first_epoch_after_swap = table_and_epoch.epoch.load(Ordering::Relaxed);",
    ),
    Mutant(
        "unsync_guard_drop_relaxed",
        UNSYNC,
        "self.epoch.store(old_epoch + 1, Ordering::Release);",
        "self.epoch.store(old_epoch + 1, Ordering::Relaxed);",
    ),
]

ORDERING = re.compile(r"Ordering::(SeqCst|Acquire|Release|AcqRel)")
ORDERINGS = ["SeqCst", "AcqRel", "Acquire", "Release", "Relaxed"]

# What a mutant in `UNSYNC` must weaken each ordering to.
STEPS = {
    "SeqCst": ["AcqRel"],
    "AcqRel": ["Acquire", "Release"],
    "Acquire": ["Relaxed"],
    "Release": ["Relaxed"],
}


def run_models(crate: Path, env: dict[str, str], prefix: str) -> str:
    """The output of the loom models whose names start with `prefix`."""
    cmd = ["cargo", "+nightly", "test", "--test", "loom", "--release", "--", f"loom_tests::{prefix}_"]
    # Its own session, so that a timeout kills the test binary too, not just cargo.
    proc = subprocess.Popen(
        cmd,
        cwd=crate,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        start_new_session=True,
    )
    try:
        return proc.communicate(timeout=TIMEOUT_SECS)[0]
    except subprocess.TimeoutExpired:
        os.killpg(proc.pid, signal.SIGKILL)
        return proc.communicate()[0]


def tail(log: str) -> str:
    return "\n".join(log.splitlines()[-20:])


def verdict(mutant: Mutant, log: str) -> str | None:
    """Prints how the models did on `mutant`, and returns why it isn't killed,
    if it isn't."""
    if "could not compile" in log:
        print(f"BROKEN    {mutant.name}: doesn't compile (see below)\n{tail(log)}")
        return "broken"
    if "test result: ok. 0 passed" in log:
        print(f"BROKEN    {mutant.name}: no test matches")
        return "broken"
    if "test result: ok" in log:
        print(f"SURVIVED  {mutant.name}")
        return "survived"
    if "test result: FAILED" not in log:
        # E.g. the timeout, or an abort while loom cleans up after a failure
        # (see `LeakOnPanic`): not proof that the models see the bug.
        print(f"BROKEN    {mutant.name}: no test result (see below)\n{tail(log)}")
        return "broken"

    failed_tests = re.findall(r"^test loom_tests::([a-z_:]+) \.\.\. FAILED", log, re.MULTILINE)
    by = " ".join(sorted(failed_tests))
    if re.search(RACE, log):
        print(f"killed    {mutant.name}, by: {by}")
        return None
    print(f'WRONG KILL {mutant.name}: failed without a race, by: {by}')
    # The panic messages, to see what the models caught instead.
    lines = log.splitlines()
    panics = []
    for i, line in enumerate(lines):
        if "panicked at" in line:
            panics += lines[i : i + 3]
    print("\n".join(panics[:12]))
    return "wrong kill"


def check(crate: Path, env: dict[str, str], mutant: Mutant) -> str | None:
    """Applies `mutant` to `crate`, runs the models, and reverts it. Returns why
    it isn't killed, if it isn't."""
    path = crate / mutant.file
    src = path.read_text()
    if src.count(mutant.old) != 1:
        print(f"BROKEN    {mutant.name}: the code it targets changed")
        return "broken"
    path.write_text(src.replace(mutant.old, mutant.new))
    try:
        log = run_models(crate, env, mutant.name.split("_")[0])
    finally:
        path.write_text(src)
    return verdict(mutant, log)


def uncovered(repo: Path) -> list[str]:
    """The non-Relaxed orderings in src/ that no mutant weakens (see "Testing"
    in the README). In `UNSYNC`, that takes a mutant weakening only it, to each
    of its `STEPS`."""
    weakened: dict[tuple[str, int], set[str]] = {}  # (file, offset) -> the orderings mutants weakened it to
    for mutant in MUTANTS:
        src = (repo / mutant.file).read_text()
        if src.count(mutant.old) != 1:
            continue  # reported as BROKEN
        start = src.find(mutant.old)
        old_counts = {o: mutant.old.count(f"Ordering::{o}") for o in ORDERINGS}
        new_counts = {o: mutant.new.count(f"Ordering::{o}") for o in ORDERINGS}
        to = {o for o in ORDERINGS if new_counts[o] > old_counts[o]}
        fewer = sum(max(0, old_counts[o] - new_counts[o]) for o in ORDERINGS)
        if mutant.file == UNSYNC and fewer != 1:
            continue  # it shows only that the orderings it weakens are needed together
        for m in ORDERING.finditer(mutant.old):
            if mutant.new.count(m.group()) < mutant.old.count(m.group()):
                weakened.setdefault((mutant.file, start + m.start()), set()).update(to)

    missing = []
    files = sorted(p.relative_to(repo).as_posix() for p in (repo / "src").rglob("*.rs"))
    for file in files:
        src = (repo / file).read_text()
        for m in ORDERING.finditer(src):
            line_start = src.rfind("\n", 0, m.start()) + 1
            line = src[line_start : src.find("\n", m.start())]
            if m.start() - line_start >= len(line.split("//")[0]):
                continue  # in a comment
            line_no = src.count("\n", 0, m.start()) + 1
            where = f"{file}:{line_no}: {line.strip()}"
            key = (file, m.start())
            if file != UNSYNC:
                if key not in weakened:
                    missing.append(where)
                continue
            for step in STEPS[m.group(1)]:
                if step not in weakened.get(key, set()):
                    missing.append(f"{where} (no mutant weakens it to {step})")
    return missing


def main() -> None:
    # Show progress as it happens, also when piped.
    sys.stdout.reconfigure(line_buffering=True)
    repo = Path(__file__).resolve().parent.parent
    failures = []

    def skip_at_root(directory: str, names: list[str]) -> list[str]:
        if Path(directory) != repo:
            return []
        return [n for n in names if n in {"target", ".git", ".bin"}]

    with tempfile.TemporaryDirectory() as work:
        crate = Path(work) / "crate"
        shutil.copytree(repo, crate, ignore=skip_at_root)
        env = {**os.environ, "RUSTFLAGS": "--cfg loom", "CARGO_TARGET_DIR": str(Path(work) / "target")}
        for mutant in MUTANTS:
            why = check(crate, env, mutant)
            if why is not None:
                failures.append(f"{mutant.name} ({why})")
    killed = len(MUTANTS) - len(failures)

    missing = uncovered(repo)
    if missing:
        print("\nOrderings no mutant checks:")
        print("\n".join(f"  {where}" for where in missing))
        failures.append("coverage")

    print(f"\n{killed} killed, {len(failures)} not")
    if failures:
        print("\n".join(f"  {f}" for f in failures))
        sys.exit(1)


if __name__ == "__main__":
    main()
