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

There are 2 flavors/modules:
1. Lockless - the performance variant. This centers around the `AsLockHandle`,
   which is conceptually similar to `Arc<RwLock>`, but requires a separate
   `AsLockHandle` per thread/task (it is `Send` but not `Sync`), and reads are
   not reentrant. In exchange, readers share no writable memory, so read
   throughput scales with the number of cores.
2. Sync - the convenience variant. This centers around using an `AsLock`, which
   is `Sync` and is meant to feel like a `RwLock`: put it in an `Arc` (or a
   `static`) and call `read()` from anywhere. Use this when you can't pass a
   handle to each thread/task. Like lockless, reads never block on a writer.
   Readers announce themselves on a per-thread, cache padded shard of the
   reader count (one shard per core by default, see `AsLock::with_shards`), so
   concurrent readers rarely touch the same cache line and reads scale with the
   number of cores. Taking and dropping a read guard still each cost an atomic
   read-modify-write, which lockless reads avoid. You still cannot gain direct
   write access to the underlying table due to the need to keep them identical.

The benchmarks show the difference. Each runs N background threads reading
nonstop (16-core x86_64, criterion means, see `benches/records/bench-3_0_0.txt`).

`rguard/*`: time to take a read guard, with 1 more thread writing nonstop:

| N readers | lockless | sync   | `parking_lot::RwLock` |
|-----------|----------|--------|-----------------------|
| 1         | 19 ns    | 150 ns | 322 ns                |
| 6         | 15 ns    | 696 ns | 2.4 µs                |
| 14        | 17 ns    | 3.6 µs | 6.1 µs                |

`wguard/*`: time to take a write guard and apply an update (single writer):

| N readers | lockless | sync   | `parking_lot::RwLock` |
|-----------|----------|--------|-----------------------|
| 1         | 194 ns   | 128 ns | 25 ns                 |
| 6         | 1.5 µs   | 928 ns | 604 ns                |
| 14        | 3.7 µs   | 5.0 µs | 6.0 µs                |

Lockless reads stay flat as readers are added, and sync reads stay ahead of a
plain `RwLock` since they never wait on the writer. The price is paid by the
writer, which must wait for readers to leave the table it is about to update.

The cost of minimizing contention is:
1. Memory - Internally there are 2 copies of the underlying type the user
   created. This is needed to allow there to always be a table that Readers can
   access without contention.
2. CPU - The writer must apply all updates twice, once to each table. Lock
   contention for the writer should be less than with a plain RwLock due to
   Readers using the active_table, so it's possible that write times themselves
   will drop.

### Example
Example of the 3 usage patterns: build your own wrapper, use prebuilt
collections, and use the primitives. Each of these can be done with both sync
and lockless.
```rust
use std::thread::sleep;
use std::time::Duration;
use std::sync::Arc;

// Create wrapper class so that users can interact with the active_standby
// struct via a RwLock-like interface. See the implementation of the
// collections for more examples.
mod wrapper {
    use active_standby::UpdateTables;

    active_standby::generate_lockless_aslockhandle!(i32);

    struct AddOne {}

    impl<'a> UpdateTables<'a, i32, ()> for AddOne {
        fn apply_first(&mut self, table: &'a mut i32) {
            *table = *table + 1;
        }
        fn apply_second(mut self, table: &mut i32) {
            self.apply_first(table);
        }
    }

    // Client's must implement the mutable interface that they want to
    // offer users. Non mutable functions are automatic via Deref.
    impl<'w> AsLockWriteGuard<'w> {
        pub fn add_one(&mut self) {
            self.guard.update_tables(AddOne {})
        }
    }
}

pub fn run_wrapper() {
    let table = wrapper::AsLockHandle::new(0);
    let table2 = table.clone();

    let handle = std::thread::spawn(move || {
        while *table2.read() != 1 {
            sleep(Duration::from_micros(100));
        }
    });

    table.write().add_one();
    handle.join();
}

// Use a premade collection which wraps `AsLock<Vec<T>>`, to provide an
// interface akin to `RwLock<Vec<T>>`.
pub fn run_collection() {
    use active_standby::sync::collections::AsVec;

    let table = Arc::new(AsVec::default());
    let table2 = Arc::clone(&table);

    let handle = std::thread::spawn(move || {
        while *table2.read() != vec![1] {
            sleep(Duration::from_micros(100));
        }
    });

    table.write().push(1);
    handle.join();
}

// Use the raw AsLock interface to update the underlying data.
pub fn run_primitive() {
    use active_standby::sync::AsLock;

    // If the entries in your table are large, you may want to hold only
    // 1 copy shared by both tables. This is safe so long as you never
    // mutate the shared data; only remove and replace it in the table.
    let table = Arc::new(AsLock::new(vec![Arc::new(1)]));
    let table2 = Arc::clone(&table);

    let handle = std::thread::spawn(move || {
        while *table2.read() != vec![Arc::new(2)] {
            sleep(Duration::from_micros(100));
        }
    });

    table.write().update_tables_closure(|table| {
        // Update the entry in the table, not the shared value behind the
        // Arc.
        table[0] = Arc::new(2);
    });
    handle.join();
}

fn main() {
    run_wrapper();
    run_collection();
    run_primitive();
}
```
## Testing
There are a number of tests that come with active_standby (see
tests/tests_script.sh for examples):

[unittests](https://doc.rust-lang.org/book/ch11-01-writing-tests.html)

[benchmarks](https://crates.io/crates/criterion)

[loom](https://crates.io/crates/loom)

[LLVM Sanitizers](https://doc.rust-lang.org/beta/unstable-book/compiler-flags/sanitizer.html)

[Miri](https://github.com/rust-lang/miri)
### Loom

Most bugs in this crate would be races between readers and the writer that
show up once in millions of runs, if at all, on the machine running the
tests. [loom](https://crates.io/crates/loom) finds them by running small
models (`tests/loom.rs`) under every interleaving of their threads, up to a
bound, and failing if two accesses to the same memory aren't ordered by
happens-before.

Loom only sees accesses made through its own types, though, and both
primitives hand out plain references into tables it knows nothing about. So
the code tells loom about them by hand (see `src/types.rs`):

- `TrackedCell`: each table's data can only be reached through a handle that,
  under loom, holds a read or write access on a loom `UnsafeCell<()>` for as
  long as it can touch the table. This is what lets loom see a reader and the
  writer using the same table at once, which is the bug the rest of the code
  exists to prevent. Outside loom the handle is just a reference.
- `loom_seq_cst_fence`: `sync::AsLock` relies on its `SeqCst` accesses forming
  a single total order. Loom treats `SeqCst` accesses as `AcqRel`, but does
  model `SeqCst` fences, so under loom a fence stands in for that order.

What loom can't check: whether the `SeqCst` accesses in `sync::AsLock` are
really needed (that rests on the argument in `AsLock::read`), and some
behaviors of the C++ memory model it doesn't explore (see loom's README). The
multi-thread models also bound preemptions to finish in reasonable time.

#### Checking the checker

All of this is easy to get subtly wrong, and wrong looks the same as right: a
guard that ends its access too early, or a handle on the wrong table, makes
loom blind to the race, and the models keep passing.
`tests/loom_mutants.sh` checks that they don't. It applies known bugs
(mutants) one at a time, such as a writer that doesn't wait for readers, a
missing fence, or a `Release` weakened to `Relaxed`. The models must fail on
each with one of loom's errors for a table read and written at once, proving
that loom saw the race. Failing any other way, e.g. an assert on a table's
value, doesn't count.

The mutants are hand picked text replacements on a copy of the crate, rather
than generated by a tool such as `cargo-mutants`. Those tools mutate operators
and function bodies, not memory orderings, which are the most important
mutants here, and every mutant costs a full run of the slow loom models.
Writing the mutants into the source behind a `cfg` would keep them in sync
with the code, but would also ship deliberate bugs in the crate. Instead,
each replacement must match exactly once, so a mutant whose target code
changed is reported as broken rather than silently doing nothing.