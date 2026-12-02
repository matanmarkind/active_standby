# Generated loom models

The `unsync` loom models (`mod unsync_generated` in `tests/loom.rs`) generate
programs from a small set of ops, and loom explores every interleaving of each.
Loom only finds races in the programs it is given, so this explains how they
are chosen. "Main" is the thread running the model: it starts the other threads
and joins them at the end. The "Loom" section of the root README covers loom
itself.

## Ops

Each thread owns one handle and does a list of:

- `Read`: take a guard, check the value, drop it.
- `Write`: take a write guard, add one, drop it.
- `Reclone`: replace the handle with a clone of it.
- `MoveHandle`: run the rest of the thread's ops on a new thread.

Guards aren't `Send`, so no op sends one.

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

The rest of the API adds no new race: a write guard's other uses run under the
writer lock, `Debug` does what `clone` and `Read` do, and a panicking update
poisons the lock before any swap (the unit tests cover it).

The generator is narrower than real code where that loses nothing. Handles are
cloned on main before setup, since later clones are `Reclone`s. Programs with
nothing to race, no write once the threads start or only one thread doing
anything, are left out.

This is an argument, not a proof. Two checks back it: the exhaustive tiers fail
unless every path `coverage` counts is taken, and the mutants
(`tests/loom_mutants.py`) show that every ordering in `unsync` is needed by some
program in `exhaustive_fast`.

## Setup

Before starting the other threads, main may take one or two guards and then
write, leaving them on the standby table, and it drops them first once the
threads run. Most bugs need a guard on the standby table, which otherwise costs
one of loom's few preemptions. Two guards give the next write two readers to
wait on without a thread for each.

## Tiers

| | preemptions | threads | ops | which ops |
|---|---|---|---|---|
| `exhaustive_fast` | 1 | 2 | 3 in all | `Read`, `Write`, `Reclone` |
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

## Outside loom

`tests/stress.rs` runs the same ops for Miri and the sanitizers, which only see
the schedules a run happens to take. A program that does each op once almost
never overlaps two threads at the moment a bug needs, so its threads loop over
the ops until all of them have finished. Its extra op, `ReadAcrossSwap`, does
what the setup phase does here: it leaves a guard on the standby table, which a
`Read` only does when a swap happens to land inside it. It then ends the
waits on that guard in each of the three ways `coverage` tells apart. Under
Miri, it fails unless every path `coverage` counts is taken.
`tests/miri_mutants.py` checks it (see "Miri" in the root README).

## Changing the lock

- A new branch in the protocol gets a `coverage` event.
- New shared state, or a new way to use a handle or guard, gets a row in the
  table above, and an op if none reaches it, in both `tests/loom.rs` and
  `tests/stress.rs`.
