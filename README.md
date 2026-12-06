A library for high concurrency reads.

This library is named after the 2 (identical) tables that are held internally:
- Active - the table that all Readers view. It is never write locked, so
  readers never face contention.
- Standby - the table that writers mutate. A writer should face minimal
  contention retrieving this table since Readers move to the Active table
  whenever calling `.read()`.

Users of this crate face 2 choices:
1. Unsync vs Sync - we recommend using Sync for ergonomics. Unsync offers
   stricter guarantees on performance, but, as shown in benchmarks, the
   difference in practice is tiny.
2. Primitives vs Collections - The crate offers prebuilt collections (e.g.
   `AsVec`) for common data types. Alternatively you can wrap any data using
   the primitives (and generate macros) yourself.

The cost of minimizing contention is:
1. Memory - There are 2 copies of the data, so that one will always be free.
2. CPU - The writer must apply all updates twice, once to each table. Lock
   contention for the writer should be less than with a plain `RwLock` due to
   Readers using the `active_table`.

Below is a sampling from running the benchmarks. For more detail see
[benches/README.md](benches/README.md).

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

### Example

```rust
use active_standby::sync::AsLock;
use std::sync::Arc;
use std::thread;

let table = Arc::new(AsLock::new(vec![1]));
let table2 = Arc::clone(&table);

let reader = thread::spawn(move || {
    while *table2.read() != vec![1, 2] {
        thread::yield_now();
    }
});

table.write().update_tables_closure(|table| table.push(2));
reader.join().unwrap();
```

For unsync, see the example on `unsync::AsLockHandle`. For collections, see
`sync::collections` and `unsync::collections`, and to build your own,
`generate_sync_aslock!` and `generate_unsync_aslockhandle!`.

# Testing

## Testing code that uses `active_standby`

Debug builds panic, instead of deadlocking, when a thread would wait on a read
guard only it could drop, so run your own tests in debug too (see the
`# Deadlocks` docs of `sync::AsLock::write`, `unsync::AsLockHandle::write` and
`AsLockHandle`'s `clone`). Locking a lock whose write guard the thread already
holds panics in every build.

Built with `--cfg loom`, `active_standby` is instrumented for
[loom](https://crates.io/crates/loom), so a loom model of your code also
explores `active_standby`'s own synchronization. In that build, use it only
inside `loom::model`, and depend on loom 0.7, the version `active_standby`
uses, so that both share one loom.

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
