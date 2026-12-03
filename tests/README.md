This directory contains the primary correctness tests for active_standby. It
is built on 2 pillars:
- Tooling: Loom & Miri
- Simulations: Instead of trying to hand craft every potential scenario we
  use code to explore a huge set of potential scenarios.

# Loom

Bugs in this crate are basically races between readers and writers, which
are very difficult to test for: one in a million timing or potentially never
given differences in hardware (x86 vs ARM).
[loom](https://crates.io/crates/loom) finds them by deterministically exploring
every interleaving a program can experience, up to a bound on preemptions.

Since the search space for loom to check expands in a combinatorial manner
with the complexity of the program and the number of preemptions, the approach
is to generate many small programs which loom can check quickly.

Loom can't see the tables, which are plain memory; `TrackedCell`
(`src/types.rs`) is how it sees a reader and the writer use the same one.

## Completeness

How can we be confident that our loom tests are sufficient?

### Events

The code is manually instrumented with events at points deemed interesting
(only compiled for loom and Miri). We assert that the exhaustive tiers of
tests hit every event.

### Mutations

We apply explicit code changes to the repo in order to test loom. Why?

1. Checking the checker: It is challenging to properly instrument code for
  loom, meaning the loom tests will pass simply because they are blind to
  errors. Adding in known bugs confirms that the code is instrumented
  properly for loom to catch issues. A mutant only counts as caught if loom
  reports the failure that mutant names; any other failure (e.g. an assert
  on a table's value) doesn't show that loom saw it.

1. Validating orderings: loom running on the existing code can show that
  none of the atomic orderings are too weak. For the sake of performance
  though we also want to avoid using overly strict orderings. Our mutants are
  therefore weakening each atomic ordering 1 step, which we consider to be
  a fairly "complete" scope for mutations.

1. Validating RMWs: readers on a shard share its count, so its updates must
  be RMWs, and the primitives use RMWs nowhere else. A mutant replaces each
  RMW with a load and a store, and `EXEMPT` (tests/loom_mutants.rs) lists
  those no mutant checks, and why. A lost decrement leaves the count above 0,
  so a later write waits forever, a livelock. A lost increment, or a store
  that ends the Release sequence of other readers' decrements, lets a write
  mutate a table under a guard, a race. In every scope tried, loom reached the
  livelock first, so that is the failure these mutants must cause.

1. Validating invariants: a few mutants, which the coverage check doesn't
  require, break an invariant unsync documents beyond its atomics. It never
  reuses a reader's id: a write could then wait forever on a new reader, a
  livelock. And its writer waits on each guard held at the swap until it
  drops, and no longer: shorter is a race, longer a livelock.

1. Determining scopes: Which set of programs is sufficient? Our answer to that
  is taken from the above points. Our minimal scope is the smallest one whose
  programs catch every mutant, which sets the fastest tier (see Test Tiers).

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
  If it finds a bug, proptest shrinks the program; widen the exhaustive tiers
  to cover it.

## Ops

The set of ops and their semantics were selected based on the traits in
`tests/send_sync.rs`. So if those change (e.g. guards become `Send`) we would need to
update how the tests work.

A program may use the lock in any way safe Rust allows, except waiting on a
guard only the waiting thread could drop, which deadlocks by design (see the
`# Deadlocks` docs). So a thread's guard never outlives its op, and any
failure is a bug in the lock. Sharing a `&guard` with scoped threads adds no
race, since the scope ends before the guard drops.

The loom tests build with `--release`, so they leave out debug builds'
deadlock detection (see "Debug builds" in the top-level README): a mistake
there could only make a debug build panic wrongly or deadlock, never race on
a table. The unit tests cover it.

The ops must race each piece of shared state against every other access to it,
with each side on any thread the API lets it run on (see `Why these ops` for
each primitive).

Most bugs need a write to wait on a guard on the standby table. A `Read`
leaves its guard there only if a swap lands inside it, and then it takes
another write to wait on it. `ReadAcrossSwap` swaps with its guard held, so
the next write waits on it.

The rest of the API adds no new race: a write guard's other uses run under the
writer lock, and a panicking update poisons the lock before any swap (the unit
tests cover it).

The generator is narrower than real code where that loses nothing. Handles are
cloned on main before the threads start. Programs with nothing to race, no
write or only one thread doing anything, are left out.

### Unsync Ops

Each thread owns one handle and does a list of:

- `Read`: take a guard, check the value, drop it.
- `Write`: take a write guard, add one, drop it.
- `Reclone`: replace the handle with a clone of it.
- `MoveHandle`: run the rest of the thread's ops on a new thread.
- `ReadAcrossSwap`: take a guard while holding a write guard, add one, drop
  the write guard, then the guard.

#### Why these ops

| Shared state | Touched by | Raced by |
|---|---|---|
| A reader's epoch | its handle's reads; its guards' drops; the writer's swap and wait | `Read` against another thread's `Write` |
| A reader's table pointer | its handle's reads; the writer's swap | `Read` against another thread's `Write` |
| The list of readers | a clone adds, under the writer lock; a handle drop removes, without it; the writer's swap and wait walk it | `Reclone` and thread ends against `Write` |
| The writer's state | `write`, a write guard's drop, `clone` | `Write` against `Write` or `Reclone` |
| The tables | read guards; the write guard | `Read` and `Write`, through `TrackedCell` |

`Debug` does what `clone` and `Read` do, and clones after the threads start
are `Reclone`s.

### Sync Ops

Each thread holds an `Arc` of the lock and does a list of `Read`, `Write` and
`ReadAcrossSwap`, as for unsync.

The lock's only per-thread state is the shard a thread reads on. Under loom,
`thread_index` (`src/types.rs`) hands out indices in the order threads first
read, so with 2 shards the second thread to read counts on the other one, and
with more threads than shards some share a count.

#### Why these ops

| Shared state | Touched by | Raced by |
|---|---|---|
| A shard's reader count | reads on the threads that use it, including those that back out; their guards' drops; the writer's wait | `Read` against another thread's `Write`, and against a `Read` on the same shard |
| The active table pointer | reads; the writer's swap | `Read` against another thread's `Write` |
| The writer's state | `write`, a write guard's drop | `Write` against `Write` |
| The tables | read guards; the write guard | `Read` and `Write`, through `TrackedCell` |

Cloning the `Arc` touches no lock state, moving it to a new thread is just
another thread, `num_shards` reads only what construction set, and `Debug`
and `compare_tables` do what `Write` and `Read` do.

# Miri

Loom checks that readers and the writer never use a table at once, but not
Rust's aliasing rules: that nothing still holds a reference to a table, or a
`Box` of it, once the other side may use it. Miri checks those, but only on the
schedules a run takes, which rarely overlap two threads where a bug needs them
to. `tests/stress.rs` makes such overlaps common by looping threads over the
ops above on one lock. CI runs it under Miri, over many seeds, each of which
must take every path `coverage` counts, and under the sanitizers. Miri runs in
release too, leaving out debug builds' deadlock detection, which is safe Rust
and so gives Miri nothing to find, and halving its time.

## Mutations

`tests/miri_mutants.rs` checks the stress tests as `tests/loom_mutants.rs`
checks the models. Wherever the code holds a table through a raw pointer or an
`UnsafeCell`, it's because the plain type (a reference, a `Box`, the value
itself) would promise Rust something that sharing the table breaks. Each mutant
puts one plain type back, and the stress tests must then fail with Miri's
Undefined Behavior error. Every such field in `src/` must have a mutant. Run via
`cargo test --test miri_mutants`.

# Updating Primitives

- A new branch in the protocol gets a `coverage` event.
- New shared state, or a new way to use a handle or guard, gets a row in the
  table in `Why these ops`, and an op if none reaches it, in both
  `tests/loom.rs` and `tests/stress.rs`.
