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
Example of the 3 usage patterns: build your own wrapper, use prebuilt
collections, and use the primitives. Each of these can also be done with
unsync.
```rust
use std::thread::sleep;
use std::time::Duration;
use std::sync::Arc;

// Create wrapper class so that users can interact with the active_standby
// struct via a RwLock-like interface. See the implementation of the
// collections for more examples.
mod wrapper {
    use active_standby::UpdateTables;

    active_standby::generate_sync_aslock!(i32);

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
    let table = Arc::new(wrapper::AsLock::new(0));
    let table2 = Arc::clone(&table);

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
happens-before. The `unsync` models are generated from a small set of ops
(see `tests/README.md`).

Loom only sees accesses made through its own types, though, and both
primitives hand out plain references into tables it knows nothing about. So
the code tells loom about them by hand (see `src/types.rs`):

- `TrackedCell`: each table's data can only be reached through a handle that,
  under loom, holds a read or write access on a loom `UnsafeCell<()>` for as
  long as it can touch the table. This is what lets loom see a reader and the
  writer using the same table at once, which is the bug the rest of the code
  exists to prevent. Outside loom the handle is just a reference.

Both primitives also order their reader/writer handshake with `SeqCst`
fences rather than `SeqCst` accesses, because loom models `SeqCst` fences but
treats `SeqCst` accesses as `AcqRel`. With fences, the models check the
ordering the real code relies on. `SeqCst` accesses would save an `mfence`
per sync read on x86, but loom could then only check a loom-only stand-in.

What loom can't check: some behaviors of the C++ memory model it doesn't
explore (see loom's README). The multi-thread models also bound preemptions
to finish in reasonable time.

#### Checking the checker

All of this is easy to get subtly wrong, and wrong looks the same as right: a
guard that ends its access too early, or a handle on the wrong table, makes
loom blind to the race, and the models keep passing.
`tests/loom_mutants.py` checks that they don't. It applies known bugs
(mutants) one at a time, such as a writer that doesn't wait for readers, a
missing fence, or a `Release` weakened to `Relaxed`. The models must fail on
each with one of loom's errors for a table read and written at once, proving
that loom saw the race. Failing any other way, e.g. an assert on a table's
value, doesn't count. The script also checks that every non-`Relaxed`
ordering in `src/` is weakened by some mutant, so a new ordering can't land
without a mutant showing that the models need it. In `unsync`, the mutant must
weaken only that ordering, by one step (e.g. `Release` to `Relaxed`), which
also shows it is no stronger than needed.

The mutants are hand picked text replacements on a copy of the crate, rather
than generated by a tool such as `cargo-mutants`. Those tools mutate operators
and function bodies, not memory orderings, which are the most important
mutants here, and every mutant costs a full run of the slow loom models.
Writing the mutants into the source behind a `cfg` would keep them in sync
with the code, but would also ship deliberate bugs in the crate. Instead,
each replacement must match exactly once, so a mutant whose target code
changed is reported as broken rather than silently doing nothing.

### Miri

Loom checks that readers and the writer never use a table at once. It doesn't
check that the code follows Rust's rules for references while they share it:
that nothing still holds a reference to a table, or a `Box` of it, once the
other side may use it. Miri checks those rules, but only on the schedules a run
happens to take, which rarely overlap two threads at the moment a bug needs.
`tests/stress.rs` makes such overlaps common: its threads loop over every op on
one lock until all of them have finished. CI runs it under 16 Miri seeds, and
under the sanitizers.

`tests/miri_mutants.py` checks it the way `tests/loom_mutants.py` checks the
models. Wherever the code holds a table through a raw pointer or an
`UnsafeCell`, it's because the plain type (a reference, a `Box`, the value
itself) would promise Rust something that sharing the table breaks. Each
mutant puts one plain type back, and the stress test must then fail with
Miri's Undefined Behavior error.
Every such field in `src/` needs a mutant, so a new one can't land without one
showing that it's needed.
