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
   the primitives yourself, either for direct use or to build your own
   collections.

The cost of minimizing contention is:
1. Memory - There are 2 copies of the data, so that one will always be free.
2. CPU - The writer must apply all updates twice, once to each table. Lock
   contention for the writer should be less than with a plain `RwLock` due to
   Readers using the `active_table`.

Below is a sampling from running the benchmarks. For more detail see
[benches/README.md](benches/README.md).

Read:

| N readers | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
|-----------|----------|----------|--------------|-----------------------|
| 2         | 47–53 ns | 58–65 ns | 52–56 ns     | 1–1.5 µs              |
| 14        | 49–52 ns | 61–66 ns | 53–56 ns     | 1.9–2.3 µs            |

Write:

| N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
|-----------|------------|------------|--------------|-----------------------|
| 2         | 440–505 ns | 252–358 ns | 288–351 ns   | 4.6–5.4 µs            |
| 14        | 2–4.8 µs   | 400–614 ns | 554–649 ns   | 23–30 µs              |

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
`sync::collections` and `unsync::collections`, and to add methods to your own
table's write guards, `WriteGuard`.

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

# Releasing

1. Bump the version in `Cargo.toml`.
2. Update the benchmarks via `benches/record.sh`; update `README.md`, `lib.rs`,
  and `benches/README.md`.
3. Run `tests_script.sh`, `genmc.yml`, and `nightly.yml`.
4. Merge to main.
5. cargo publish.
6. Tag the commit: `vX.Y.Z`
