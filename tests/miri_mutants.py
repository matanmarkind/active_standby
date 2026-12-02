#!/usr/bin/env python3

"""Mutation check for the Miri stress test (tests/stress.rs).

Where the code holds a table through a raw pointer or an `UnsafeCell`, it is
because the plain type (a reference, a `Box`, the value itself) would promise
Rust something that isn't true while readers and the writer share the tables.
Loom can't see those promises; Miri can. Each mutant puts one plain type back,
and the stress test must then fail under Miri with Undefined Behavior. Every
such field in src/ needs a mutant (see `uncovered`).

Works on a temporary copy of the crate, so the working tree is never touched.
Runs Miri's default seed, as `cargo miri test` does; each mutant fails on it.

    $ tests/miri_mutants.py

Each edit is an exact text replacement that must match once. If the code it
targets changes, the mutant is reported as BROKEN: update it.

A mutant only counts as killed if Miri reports Undefined Behavior. Any other
failure (an assert, a deadlock, a timeout) is reported as WRONG KILL.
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
    name: str
    file: str
    # Applied in order, each to the result of the previous one.
    edits: list[tuple[str, str]]


TYPES = "src/types.rs"
UNSYNC = "src/primitives/unsync.rs"

TIMEOUT_SECS = 1200

MUTANTS = [
    Mutant(
        "tables_without_unsafe_cell",
        TYPES,
        [
            ("    data: std::cell::UnsafeCell<T>,", "    data: T,"),
            ("            data: std::cell::UnsafeCell::new(data),", "            data,"),
        ],
    ),
    Mutant(
        "read_access_as_reference",
        TYPES,
        [
            (
                "    data: std::ptr::NonNull<T>,\n    _data: std::marker::PhantomData<&'a T>,",
                "    data: &'a T,",
            ),
            (
                "        TrackedRef {\n"
                "            data: std::ptr::NonNull::from(&self.data).cast(),\n"
                "            _data: std::marker::PhantomData,",
                "        TrackedRef {\n            data: unsafe { &*self.data.get() },",
            ),
            (
                "// writes until `end`, after which the guards no longer deref this.\n"
                "        unsafe { self.data.as_ref() }",
                "// writes until `end`, after which the guards no longer deref this.\n"
                "        self.data",
            ),
        ],
    ),
    Mutant(
        "write_access_as_reference",
        TYPES,
        [
            (
                "    data: std::ptr::NonNull<T>,\n    _data: std::marker::PhantomData<&'a mut T>,",
                "    data: &'a mut T,",
            ),
            (
                "        TrackedMut {\n"
                "            data: std::ptr::NonNull::from(&self.data).cast(),\n"
                "            _data: std::marker::PhantomData,",
                "        TrackedMut {\n            data: unsafe { &mut *self.data.get() },",
            ),
            (
                "// other access until `end`, after which the guards no longer deref this.\n"
                "        unsafe { self.data.as_ref() }",
                "// other access until `end`, after which the guards no longer deref this.\n"
                "        self.data",
            ),
            ("        unsafe { self.data.as_mut() }", "        self.data"),
        ],
    ),
    Mutant(
        "unsync_tables_in_boxes",
        UNSYNC,
        [
            (
                "    active_table: *mut TrackedCell<T>,\n    standby_table: *mut TrackedCell<T>,",
                "    active_table: Box<TrackedCell<T>>,\n    standby_table: Box<TrackedCell<T>>,",
            ),
            (
                "            let _active_table = Box::from_raw(self.active_table);\n"
                "            let _standby_table = Box::from_raw(self.standby_table);\n",
                "",
            ),
            (
                "            active_table: Box::into_raw(Box::new(TrackedCell::new(t1))),\n"
                "            standby_table: Box::into_raw(Box::new(TrackedCell::new(t2))),",
                "            active_table: Box::new(TrackedCell::new(t1)),\n"
                "            standby_table: Box::new(TrackedCell::new(t2)),",
            ),
            (
                "table: AtomicPtr::new(self.active_table),",
                "table: AtomicPtr::new(std::ptr::from_ref(&*self.active_table).cast_mut()),",
            ),
            (
                "                writer.standby_table,\n                writer.active_table,",
                "                std::ptr::from_ref(&*writer.standby_table).cast_mut(),\n"
                "                std::ptr::from_ref(&*writer.active_table).cast_mut(),",
            ),
            (
                "let mut standby_table = unsafe { (*writer.standby_table).write() };",
                "let mut standby_table =\n"
                "            unsafe { (*std::ptr::from_ref(&*writer.standby_table)).write() };",
            ),
            (
                "assert_eq!(res, Ok(writer.standby_table));",
                "assert_eq!(res, Ok(std::ptr::from_ref(&*writer.standby_table).cast_mut()));",
            ),
        ],
    ),
]

# A field holding a raw pointer, or data in an `UnsafeCell` (not a marker such
# as `UnsafeCell<fn(&T)>`).
FIELD = re.compile(
    r"^\s*(?:pub(?:\(crate\))? )?\w+: (?:\*mut |\*const |std::ptr::NonNull<|std::cell::UnsafeCell<T>)",
    re.MULTILINE,
)


def run_stress(crate: Path, env: dict[str, str]) -> str:
    """The output of the stress test under Miri."""
    cmd = ["cargo", "+nightly", "miri", "test", "--test", "stress"]
    # Its own session, so that a timeout kills Miri too, not just cargo.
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
    """Prints how the stress test did on `mutant`, and returns why it isn't
    killed, if it isn't."""
    if "could not compile" in log:
        print(f"BROKEN    {mutant.name}: doesn't compile (see below)\n{tail(log)}")
        return "broken"
    if "Undefined Behavior" in log:
        print(f"killed    {mutant.name}")
        return None
    if "test result: ok" in log and "test result: FAILED" not in log:
        print(f"SURVIVED  {mutant.name}")
        return "survived"
    print(f"WRONG KILL {mutant.name}: failed without Undefined Behavior (see below)\n{tail(log)}")
    return "wrong kill"


def check(crate: Path, env: dict[str, str], mutant: Mutant) -> str | None:
    """Applies `mutant` to `crate`, runs the stress test, and reverts it.
    Returns why it isn't killed, if it isn't."""
    path = crate / mutant.file
    src = path.read_text()
    mutated = src
    for old, new in mutant.edits:
        if mutated.count(old) != 1:
            print(f"BROKEN    {mutant.name}: the code it targets changed")
            return "broken"
        mutated = mutated.replace(old, new)
    path.write_text(mutated)
    try:
        log = run_stress(crate, env)
    finally:
        path.write_text(src)
    return verdict(mutant, log)


def uncovered(repo: Path) -> list[str]:
    """The fields in src/ that `FIELD` matches and that no mutant replaces."""
    replaced = set()  # (file, line)
    for mutant in MUTANTS:
        for old, new in mutant.edits:
            for line in old.splitlines():
                if line not in new.splitlines():
                    replaced.add((mutant.file, line))

    missing = []
    for path in sorted((repo / "src").rglob("*.rs")):
        file = path.relative_to(repo).as_posix()
        src = path.read_text()
        for m in FIELD.finditer(src):
            line = src[m.start() : src.find("\n", m.start())]
            if (file, line) not in replaced:
                line_no = src.count("\n", 0, m.start()) + 1
                missing.append(f"{file}:{line_no}: {line.strip()}")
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
        env = {
            **os.environ,
            "CARGO_TARGET_DIR": str(Path(work) / "target"),
        }
        for mutant in MUTANTS:
            why = check(crate, env, mutant)
            if why is not None:
                failures.append(f"{mutant.name} ({why})")
    killed = len(MUTANTS) - len(failures)

    missing = uncovered(repo)
    if missing:
        print("\nFields no mutant replaces:")
        print("\n".join(f"  {where}" for where in missing))
        failures.append("coverage")

    print(f"\n{killed} killed, {len(failures)} not")
    if failures:
        print("\n".join(f"  {f}" for f in failures))
        sys.exit(1)


if __name__ == "__main__":
    main()
