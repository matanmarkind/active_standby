This directory contains the primary correctness tests for active_standby.

Bugs in this crate are basically races between readers and writers. A
hand-crafted test only covers the interleavings its author thought of, and a
bug is usually an interleaving nobody thought of. So the tests generate
programs from a small set of ops instead. That turns "did we think of the
scenario?" into "can the ops reach every piece of shared state, from every
thread the API allows?", which `Why these ops` answers for each primitive.

Three engines run the ops, since each sees what the others can't:
- loom - explores every interleaving of a small program, but only sees what
  the code is instrumented for. It checks the protocol.
- stress - loops threads over every op on one lock, so that Miri and the
  sanitizers see their accesses overlap. Miri checks Rust's aliasing rules,
  but only on the schedules a run takes.
- GenMC - explores every execution of loom's smallest programs on the
  uninstrumented code, to check that loom's model of it missed nothing.

Most of these tests run in CI, and can be run locally (included in
`tests_script.sh`).

# Ops

The set of ops and their semantics were selected based on the traits in
`send_sync.rs`, enforced at compile time. So if those change (e.g. guards
become `Send`) we would need to update how the tests work.

A program may use the lock in any way safe Rust allows, except waiting on a
guard only the waiting thread could drop, which deadlocks by design (see the
`# Deadlocks` docs). So a thread's guard never outlives its op, and any
failure is a bug in the lock.

The rest of the API (i.e. possible uses not modeled by these tests) adds no new
race: a write guard's other uses run under the writer lock, and a panicking
update poisons the lock before any swap (the unit tests cover it). Sharing a
`&guard` with scoped threads only reads the table the guard protects, and the
scope ends before the guard drops.

## Unsync

Each thread owns one handle and does a list of:

- `Read`: take a guard, check the value, drop it.
- `Write`: take a write guard, update the value, drop it.
- `Reclone`: replace the handle with a clone of it.
- `MoveHandle`: run the rest of the thread's ops on a new thread.
- `ReadAcrossSwap`: take a read guard while holding a write guard, update the
  value, drop the write guard, then the read guard. This leaves the read guard
  on the standby table, where the next write waits on it, as most bugs need.
  A `Read` only gets there if a swap lands inside it.

### Why these ops

| Shared state | Touched by | Raced by |
|---|---|---|
| A reader's epoch | its handle's reads; its guards' drops; the writer's swap and wait | `Read` against another thread's `Write` |
| A reader's table pointer | its handle's reads; the writer's swap | `Read` against another thread's `Write` |
| The list of readers | a clone adds, under the writer lock; a handle drop removes, without it; the writer's swap and wait walk it | `Reclone` and thread ends against `Write` |
| The writer's state | `write`, a write guard's drop, `clone` | `Write` against `Write` or `Reclone` |
| The tables | read guards; the write guard | `Read` and `Write`, through `TrackedCell` |

`Debug` does what `clone` and `Read` do, and clones after the threads start
are `Reclone`s.

## Sync

Each thread holds an `Arc` of the lock and does a list of `Read`, `Write` and
`ReadAcrossSwap`, as for unsync.

The lock's only per-thread state is the shard a thread reads on, picked by its
thread index (`types.rs`). So the tests run more threads than shards, for
threads to share a count, and more than one shard, for the writer to wait on
each.

### Why these ops

| Shared state | Touched by | Raced by |
|---|---|---|
| A shard's reader count | reads on the threads that use it, including those that back out; their guards' drops; the writer's wait | `Read` against another thread's `Write`, and against a `Read` on the same shard |
| The active table pointer | reads; the writer's swap | `Read` against another thread's `Write` |
| The writer's state | `write`, a write guard's drop | `Write` against `Write` |
| The tables | read guards; the write guard | `Read` and `Write`, through `TrackedCell` |

Cloning the `Arc` touches no lock state, moving it to a new thread is just
another thread, `num_shards` reads only what construction set, and `Debug`
and `compare_tables` do what `Write` and `Read` do. Stress runs `Reclone` and
`MoveHandle` on sync anyway, since they cost little there.

# Loom

Races are very difficult to test for: one in a million timing or potentially
never on the testing machine given differences in hardware (x86 vs ARM).
[loom](https://crates.io/crates/loom) finds them by deterministically
exploring every interleaving a program can experience (up to a bound on
preemptions).

Loom validates the protocol: a reader and the writer never use the same table
at once, reads never go backwards in time, the tables end equal, and the writer
always finishes.

The loom tests build with `--release`, so they leave out debug builds'
deadlock detection: a mistake there could only make a debug build panic wrongly
or deadlock, never race on a table. The unit tests cover it.

Since the search space for loom to check expands in a combinatorial manner
with the complexity of the program and the number of preemptions, the approach
is to generate many small programs which loom can check quickly. Few
preemptions are needed: in
[Iterative Context Bounding for Systematic Testing of Multithreaded Programs](https://www.microsoft.com/en-us/research/publication/iterative-context-bounding-for-systematic-testing-of-multithreaded-programs/),
each bug found was exposed with at most two context switches.

The generator is narrower than real code where that loses nothing. Handles are
cloned on main before the threads start. Programs with nothing to race, no
write or only one thread doing anything, are left out.

## Completeness

How can we be confident that our loom tests are sufficient?

### Events

The code is manually instrumented with events at points deemed interesting
(only compiled for loom and Miri). We assert that exhaustive_fast hits every
event; exhaustive_full is a superset of that.

### Mutations

We apply explicit code changes to the repo in order to test loom. Why?

1. Checking the checker: It is challenging to properly instrument code for
  loom, meaning the loom tests will pass simply because they are blind to
  errors. Adding in known bugs confirms that the code is instrumented
  properly for loom to catch issues. A mutant only counts as caught if loom
  reports the failure that mutant names; any other failure (e.g. an assert
  on a table's value) doesn't show that loom saw it.

1. Validating atomic operations: loom running on the existing code can show
  that none of the atomic operations are too weak. For the sake of performance
  though we also want to avoid using overly strict operations. Our mutants
  weaken each non-Relaxed ordering 1 step, and replace each RMW not in
  `EXEMPT` (loom_mutants.rs) with a load and a store.

1. Validating invariants: in addition to atomics, there are other invariants
  which the protocol relies on that we check (e.g. unsync_reader_id_reused).

1. Determining scopes: Which set of programs is sufficient? Our answer to that
  is taken from the above points. Our minimal scope is the smallest one whose
  programs catch every mutant (see Test Tiers).

Run via `cargo test --test loom_mutants`.

## Test Tiers

There are 3 tiers of testing, named `<primitive>::<tier>`:

- exhaustive_fast - the smallest scope needed to catch all mutants. Run via
  `cargo loom`.

- exhaustive_full - expands the scope in each dimension: preemptions, threads,
  ops, shards. Run in CI. Run via
  `tests/loom_parallel.sh $(nproc) <primitive>::exhaustive_full`.

- sampled_large - large programs with many preemptions. Each one can take
  a long time and there is a huge number of potential programs. This is
  run nightly. Run via
  `PROPTEST_CASES=1 tests/loom_parallel.sh $(nproc) <primitive>::sampled_large`.

If a bug is found in a larger scope it must be investigated and this may lead
to changing the scope for `exhaustive_fast`.

## GenMC

Loom checks a model of the code: its own types swapped in, the tables seen
only through `TrackedCell`, a bound on preemptions, and a memory model with gaps
(e.g. it treats SeqCst accesses as AcqRel). Miri's
[GenMC mode](https://github.com/rust-lang/miri/blob/master/doc/genmc.md)
explores every execution the Rust memory model allows on the uninstrumented
code, and reports a reader and the writer using a table at once as a data race.
It runs the `exhaustive_fast` programs (`genmc.rs`), so if it finds nothing,
there was nothing in them that loom missed.

It can't replace loom: it takes hours where loom takes milliseconds, and a wait
whose check fails ends that execution, so it only checks that some execution of
each program finishes, not that every one does. Its build uses std's `Mutex` in
place of parking_lot's, whose spinning multiplies the executions past what
GenMC can finish, and runs in release, as the sanitizers do.

It needs Miri built from source with GenMC, as the `miri` toolchain. genmc.yml
builds it and runs `genmc.sh`, before each release.

# Stress

Miri and the sanitizers only see the schedules a run takes. `tests/stress.rs`
makes overlaps common by looping threads over every op (see `Ops`) on one lock,
with two additions loom doesn't need: each write adds one twice, so a read can
catch half of one, and `ReadAcrossSwap` leaves the writer two readers to wait
on, then ends the wait in turn by dropping the guard, by taking a later guard,
and by dropping the reader.

The stress tests are the only ones here a plain `cargo test` runs, in debug,
so they also show that the debug assertions (including deadlock detection)
don't fire wrongly.

## Miri

Miri is a tool for checking unsafe Rust. It runs the code in an interpreter
checking for violations of Rust's aliasing rules at runtime (e.g. that nothing
still holds a reference to a table, or a `Box` of it, once the other side may
use it). Miri
runs in release, leaving out debug builds' deadlock detection, which is safe
Rust and so gives Miri nothing to find, while halving its time. Due to Miri's
performance cost we run it on a much smaller scope (`PASSES`), over many seeds
in CI, each of which must still hit every coverage event.

### Mutations

Wherever the code holds a table through a raw pointer or an `UnsafeCell`, it's
because the plain type (a reference, a `Box`, the value itself) would promise
Rust something that sharing the table breaks. Each mutant puts one plain type
back, and the stress tests must then fail with Miri's Undefined Behavior error.
In addition to the events, this gives us confidence in the stress tests'
completeness. Run via `cargo test --test miri_mutants`.

## Sanitizers

Loom and Miri both check a changed program: loom swaps in its own atomics,
threads and cells, and Miri interprets the code, both with `coverage` events
compiled in. The sanitizers check the code that ships, compiled natively. TSan
looks for data races: accesses that the program's atomics don't order. So it
confirms on the real build what loom checked on its model. ASan looks for memory
errors, such as using or freeing a table after it was freed.

TSan finds races from the orderings the code asks for, on any hardware. But
ARM's weaker memory model reorders accesses x86 keeps in order, so there a
too-weak ordering can actually corrupt a table, for ASan or the stress tests'
checks to catch. So CI runs ASan on ARM, and nightly also runs it on x86. CI
runs TSan on x86, since on ARM it crashes as it starts: `-Z build-std`
instruments the atomic helper functions that TSan's runtime calls while it
initializes.

Both run in release, as close to what ships as they can be. For TSan this also
matters for what it finds: debug builds add deadlock detection, whose SeqCst
atomic gives TSan happens-before edges that release doesn't have, and so could
hide a race.

# Updating Primitives

- A new branch in the protocol gets a `coverage` event.
- New shared state, or a new way to use a handle or guard, gets a row in the
  table in `Why these ops`, and an op if none reaches it, in both
  `programs/mod.rs` and `stress.rs`.
