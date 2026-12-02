This directory contains the primary correctness tests for active_standby. It
is built on 2 pillars:
- Tooling: Loom & Miri
- Simulations: Instead of trying to hand craft every potential scenario we
  use code to explore a huge set of potential scenarios.

# Loom

Loom is a tool which takes a program and tests every potential interleaving of
operations (pre-emptions). It runs deterministically on the program it is given.
Since the search space for loom to checks expands in a combinatorial manner
with the complexity of the program and the number of pre-emptions, the approach
is to generate many different programs which loom can check.

## Ops

Each thread owns one handle and does a list of:

- `Read`: take a guard, check the value, drop it.
- `Write`: take a write guard, add one, drop it.
- `Reclone`: replace the handle with a clone of it.
- `MoveHandle`: run the rest of the thread's ops on a new thread.
- `ReadAcrossSwap`: take a guard while holding a write guard, add one, drop
  the write guard, then the guard.

The set of ops and their semantics were selected based on the traits in
`send_sync.rs`. So if those change (e.g. guards become `Send`) we would need to
update how the tests work.

A program may use the lock in any way safe Rust allows, except waiting on a
guard only the waiting thread could drop, which deadlocks by design (see
`write` and `clone`). So a thread's guard never outlives its op, and any
failure is a bug in the lock.

## Why these ops

The ops must race each piece of shared state against every other access to it,
with each side on any thread the API lets it run on:

| Shared state | Touched by | Raced by |
|---|---|---|
| A reader's epoch | its handle's reads; its guards' drops; the writer's swap and wait | `Read` against another thread's `Write` |
| A reader's table pointer | its handle's reads; the writer's swap | `Read` against another thread's `Write` |
| The list of readers | a clone adds, under the writer lock; a handle drop removes, without it; the writer's swap and wait walk it | `Reclone` and thread ends against `Write` |
| The writer's state | `write`, a write guard's drop, `clone` | `Write` against `Write` or `Reclone` |
| The tables | read guards; the write guard | `Read` and `Write`, through `TrackedCell` |

Most bugs need a write to wait on a guard on the standby table. A `Read`
leaves its guard there only if a swap lands inside it, and then it takes
another write to wait on it. `ReadAcrossSwap` swaps with its guard held, so
the next write waits on it.

The rest of the API adds no new race: a write guard's other uses run under the
writer lock, `Debug` does what `clone` and `Read` do, and a panicking update
poisons the lock before any swap (the unit tests cover it).

The generator is narrower than real code where that loses nothing. Handles are
cloned on main before the threads start, since later clones are `Reclone`s.
Programs with nothing to race, no write or only one thread doing anything, are
left out.

This is an argument, not a proof. Two checks back it: the exhaustive tiers fail
unless every path `loom_coverage` counts is taken, and the mutants
(`tests/loom_mutants.py`) show that every ordering in `unsync` is needed by some
program in `exhaustive_fast`.

## Tiers

| | preemptions | threads | ops | which ops |
|---|---|---|---|---|
| `exhaustive_fast` | 1 | 2 | 3 in all | `Read`, `Reclone`, `ReadAcrossSwap` |
| `exhaustive_full` | 2 | 3 | 5 in all | all |
| `sampled_large` | 3 | 4 | 8 in all | all |

Threads include the ones `MoveHandle` starts. `exhaustive_fast`
is the smallest scope that takes every path and kills every mutant, and
`exhaustive_full` is a margin over it. `sampled_large` looks past both, and
proptest shrinks a failing program: if it finds a bug, widen the exhaustive
tiers to cover it. The larger two are `#[ignore]`d. CI runs `exhaustive_full`
split over 4 cores, and `sampled_large` nightly
(`.github/workflows/loom-nightly.yml`).

    RUSTFLAGS="--cfg loom" cargo +nightly test --test loom --release
    tests/loom_parallel.sh $(nproc) exhaustive_full
    PROPTEST_CASES=1 tests/loom_parallel.sh $(nproc) sampled_large

## Changing the lock

- A new branch in the protocol gets a `loom_coverage` event.
- New shared state, or a new way to use a handle or guard, gets a row in the
  table above, and an op if none reaches it.
