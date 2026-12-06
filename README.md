A library for high concurrency reads.

This library is named after the 2 (identical) tables that are held internally:
- Active - this is the table that all Readers view. This table will never be
  write locked, so readers never face contention.
- Standby - this is the table that writers mutate. A writer should face minimal
  contention retrieving this table since Readers move to the Active table
  whenever calling `.read()`.

There are 2 ways to use this crate:
1. Direct interaction with `AsLock`/`AsLockHandle`. This is more flexible 
   since users can pass in any struct they want and mutate it however they
   choose. All updates though, will need to be done by passing a function
   instead of via mutable methods (`UpdateTables` trait).
2. Using collections which are built out of the primitives but which provide an
   API similar to `RwLock<T>`; writers can directly call to methods without
   having to provide a mutator function.

Use the `sync` module. Its `AsLock` is `Sync` and is meant to feel like a
`RwLock`: put it in an `Arc` (or a `static`) and call `read()` from anywhere.
Reads never block on a writer, and scale with the number of cores, since
readers announce themselves on a per-thread, cache padded shard of the reader
count (one shard per core by default, see `AsLock::with_shards`). You cannot
gain direct write access to the underlying table, due to the need to keep the
two tables identical.

The crate also has an `unsync` module, whose `AsLockHandle` needs a separate
handle per thread/task (it is `Send` but not `Sync`, hence the name) and
whose reads are not reentrant. In exchange it makes stronger promises, such as
wait-free reads. See [benches/README.md](benches/README.md#why-keep-unsync) for
when it's worth it. Before 3.0.0, unsync was named lockless.

The benchmarks below (16-core x86_64) have every thread hold each guard and
think between guards for a simulated time (readers hold 1-2 µs and think 1-5
µs, the writer holds 2-10 µs and thinks 10-100 µs), with N threads reading and
1 writing. They time only taking and dropping a guard. Each cell is the range
over 4 runs, since this machine is noisy. [`left-right`](https://crates.io/crates/left-right)
is a crate with the same objectives, which offers `!Sync` read handles. See
[benches/README.md](benches/README.md) for the other benchmarks and details.

Read:

| N readers | unsync   | sync      | `left-right` | `parking_lot::RwLock` |
|-----------|----------|-----------|--------------|-----------------------|
| 2         | 31–45 ns | 40–58 ns  | 37–50 ns     | 735–815 ns            |
| 14        | 54–88 ns | 74–100 ns | 71–105 ns    | 2–3.2 µs              |

Write:

| N readers | unsync     | sync        | `left-right` | `parking_lot::RwLock` |
|-----------|------------|-------------|--------------|-----------------------|
| 2         | 149–184 ns | 134–159 ns  | 155–379 ns   | 2.4–2.6 µs            |
| 14        | 0.8–2.3 µs | 0.54–5.1 µs | 1–2 µs       | 24–120 µs             |

Reads never wait on the writer, so they stay within about 100 ns, while a
plain `RwLock`'s readers wait out the writer's holds and its writer waits out
every reader's.

The cost of minimizing contention is:
1. Memory - Internally there are 2 copies of the underlying type the user
   created. This is needed to allow there to always be a table that Readers can
   access without contention.
2. CPU - The writer must apply all updates twice, once to each table. Lock
   contention for the writer should be less than with a plain RwLock due to
   Readers using the active_table, so it's possible that write times themselves
   will drop.

### Example

```rust
use active_standby::sync::AsLock;
use std::sync::Arc;
use std::thread;

// If the entries in your table are large, you may want to hold only 1 copy
// shared by both tables. This is safe so long as you never mutate the
// shared data; only remove and replace it in the table.
let table = Arc::new(AsLock::new(vec![Arc::new(1)]));
let table2 = Arc::clone(&table);

let reader = thread::spawn(move || {
    while *table2.read()[0] != 2 {
        thread::yield_now();
    }
});

let two = Arc::new(2);
table.write().update_tables_closure(move |table| {
    // Update the entry in the table, not the shared value behind the Arc.
    table[0] = Arc::clone(&two);
});
reader.join().unwrap();
```

For unsync, see the example on `unsync::AsLockHandle`. For collections, see
`sync::collections` and `unsync::collections`, and to build your own,
`generate_sync_aslock!` and `generate_unsync_aslockhandle!`.

# Testing

## Testing code that uses active_standby

Debug builds panic, instead of deadlocking, when a thread would wait on a read
guard only it could drop, so run your own tests in debug too (see the
`# Deadlocks` docs of `sync::AsLock::write`, `unsync::AsLockHandle::write` and
`AsLockHandle`'s `clone`). Locking a lock whose write guard the thread already
holds panics in every build.

Built with `--cfg loom`, active_standby is instrumented for
[loom](https://crates.io/crates/loom), so a loom model of your code also
explores active_standby's own synchronization. In that build, use it only
inside `loom::model`, and depend on loom 0.7, the version active_standby uses,
so that both share one loom.

## How active_standby is tested

There are a number of tests that come with active_standby (see
`tests/tests_script.sh` for examples). The primary correctness testing for
this crate is described in detail in `tests/README.md`.

Testability has shaped the code in `src/`. Under loom and Miri, `coverage.rs`
counts which protocol paths the tests reach, and debug builds add the deadlock
checks above. It has shaped the code that ships too:
- The tables are held in a `TrackedCell`, so that loom can see who uses them.
- The read/write handshake pairs `fence(SeqCst)` with weaker accesses instead
  of using `SeqCst` accesses, which loom
  [doesn't model](https://github.com/tokio-rs/loom/issues/180), so that the
  loom models check the orderings production relies on.
