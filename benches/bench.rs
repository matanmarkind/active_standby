/// Benchmarks for the table, using criterion so they run on stable. (example
/// invocations in `tests/tests_script.sh`)
///
///     $ cargo bench                    # everything
///     $ cargo bench -- rguard/lockless # filter by regex on the benchmark id
///
/// See the comment above `contention` for what each benchmark measures.
///
/// Useful to also run this with tsan. In order to do that you need the rust src
/// code:
///
///     $ rustup component add --toolchain nightly rust-src
///
/// See historical benchmark results in "`active_standby/benches/records`/".
use active_standby::UpdateTables;
use criterion::{criterion_group, criterion_main, Bencher, BenchmarkId, Criterion};
use more_asserts::assert_gt;
use parking_lot::RwLock;
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct AddOne {}
impl<'a> UpdateTables<'a, i32, ()> for AddOne {
    fn apply_first(&mut self, table: &'a mut i32) {
        *table += 1;
    }
    fn apply_second(mut self, table: &mut i32) {
        self.apply_first(table);
    }
}

struct SetZero {}
impl UpdateTables<'_, i32, ()> for SetZero {
    fn apply_first(&mut self, table: &mut i32) {
        *table = 0;
    }
    fn apply_second(mut self, table: &mut i32) {
        self.apply_first(table);
    }
}

pub mod lockless {
    active_standby::generate_lockless_aslockhandle!(i32);

    impl AsLockWriteGuard<'_> {
        pub fn add_one(&mut self) {
            self.guard.update_tables(super::AddOne {});
        }
        pub fn set_zero(&mut self) {
            self.guard.update_tables(super::SetZero {});
        }
    }
}

pub mod sync {
    active_standby::generate_sync_aslock!(i32);

    impl AsLockWriteGuard<'_> {
        pub fn add_one(&mut self) {
            self.guard.update_tables(super::AddOne {});
        }
        pub fn set_zero(&mut self) {
            self.guard.update_tables(super::SetZero {});
        }
    }
}

/// Background threads which each run their closure in a loop until this is
/// dropped, at which point they are stopped and joined. This keeps benches from
/// leaking threads that would steal CPU from later benches.
struct Background {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Background {
    fn new() -> Background {
        Background {
            stop: Arc::new(AtomicBool::new(false)),
            threads: vec![],
        }
    }

    fn spawn(&mut self, mut f: impl FnMut() + Send + 'static) {
        let stop = Arc::clone(&self.stop);
        self.threads.push(std::thread::spawn(move || {
            // Relaxed: the flag only says when to stop, and publishes no other
            // data. The store is still seen promptly, and `join` orders
            // everything the thread did before `drop` returns.
            while !stop.load(Ordering::Relaxed) {
                f();
            }
        }));
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        // Relaxed, see `spawn`.
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            t.join().unwrap();
        }
    }
}

// Each benchmark compares lockless v. sync v. a plain `parking_lot::RwLock`.
//
// - `rguard_uncontended/{variant}`: time to take a read guard with no other
//   threads using the lock: no background readers and no writer. This is the
//   baseline cost of a read, e.g. if only 1 thread ever reads. Each iteration
//   takes and drops a guard. Lockless takes it with a load, a store, a `SeqCst`
//   fence (`mfence` on x86) and a load, and drops it with a load and a store.
//   Sync looks up its thread's shard, then takes it with a load, an atomic RMW
//   and a load, and drops it with another RMW. A plain RwLock takes it with a
//   CAS and drops it with an RMW.
//
// The rest use the same setup: N background threads reading nonstop, N in
// {1, 6, 14}. Benchmark ids are `{op}/{variant}/{N}`.
//
// - `rguard_no_writer/{variant}/{N}`: time to take a read guard while nothing
//   writes. This shows how reads scale with concurrent readers alone. Lockless
//   readers share nothing writable. Sync readers each do their RMWs on their
//   own cache padded shard, so they rarely share a cache line. A plain RwLock
//   has every reader do its RMWs on the same lock word.
//
// - `rguard/{variant}/{N}`: time to take a read guard, while 1 more background
//   thread writes nonstop. This is the workload active_standby exists for.
//   Lockless readers only write their own epoch counter, so they share nothing
//   writable and reads stay flat as N grows. Sync readers do an atomic RMW on
//   a per-thread, cache padded shard of the reader count, so they rarely share
//   a cache line, but pay for the RMW. A plain RwLock has every reader do an
//   atomic RMW on the same lock word, so that cache line bounces between cores.
//   Neither lockless nor sync reads ever block on the writer, which a plain
//   RwLock's do.
//
//   N = 1 is an unusual case: with only 1 reader in its way, the writer
//   rarely waits and swaps the tables as fast as it can (every few hundred
//   ns), while real read-heavy workloads write rarely. Each swap invalidates
//   the active table pointer in every reader's cache, so reads here can be
//   slower than with more readers, who slow the writer down. Read it as "reads
//   under very frequent writes", not as the cost of a lone reader; that is
//   `rguard_uncontended`.
// - `wguard/{variant}/{N}`: time to take a write guard and apply an update; the
//   bench thread is the only writer. This shows the cost of each design: the
//   lockless writer waits for every reader to leave the old table, sync only
//   waits for readers still on the standby table, and a plain RwLock waits for
//   all readers.
//
// For meaningful results keep N + 2 <= the number of cores.
const NUM_READERS: [u32; 3] = [1, 6, 14];

#[derive(Clone, Copy)]
enum Op {
    ReadUncontended,
    ReadNoWriter,
    Read,
    Write,
}

impl Op {
    fn group_name(self) -> &'static str {
        match self {
            Op::ReadUncontended => "rguard_uncontended",
            Op::ReadNoWriter => "rguard_no_writer",
            Op::Read => "rguard",
            Op::Write => "wguard",
        }
    }
}

/// Runs one benchmark. The background threads are started once, outside the
/// measured routine, since criterion calls the routine many times (warmup and
/// each sample) and respawning threads per call would skew the results.
fn contention<H: Send + 'static>(
    c: &mut Criterion,
    op: Op,
    variant: &str,
    num_readers: u32,
    // Called once per thread, since lockless needs a handle per thread.
    make_handle: impl Fn() -> H,
    read: fn(&H) -> i32,
    write: fn(&H),
) {
    let mut bg = Background::new();
    for _ in 0..num_readers {
        let h = make_handle();
        bg.spawn(move || {
            black_box(read(&h));
        });
    }

    let h = make_handle();
    let routine: Box<dyn FnMut(&mut Bencher)> = match op {
        Op::ReadUncontended | Op::ReadNoWriter => Box::new(|b| b.iter(|| assert_gt!(read(&h), 0))),
        Op::Read => {
            let w = make_handle();
            bg.spawn(move || write(&w));
            Box::new(|b| b.iter(|| assert_gt!(read(&h), 0)))
        }
        Op::Write => Box::new(|b| b.iter(|| write(&h))),
    };

    let mut group = c.benchmark_group(op.group_name());
    match op {
        Op::ReadUncontended => group.bench_function(variant, routine),
        Op::ReadNoWriter | Op::Read | Op::Write => {
            group.bench_function(BenchmarkId::new(variant, num_readers), routine)
        }
    };
    drop(group);
    // Stop and join the background threads before the next benchmark starts.
    drop(bg);
}

fn lockless(c: &mut Criterion, op: Op, num_readers: u32) {
    let table = lockless::AsLockHandle::new(1);
    contention(
        c,
        op,
        "lockless",
        num_readers,
        || table.clone(),
        |h| *h.read(),
        |h| h.write().add_one(),
    );
}

fn sync(c: &mut Criterion, op: Op, num_readers: u32) {
    let table = Arc::new(sync::AsLock::new(1));
    contention(
        c,
        op,
        "sync",
        num_readers,
        || Arc::clone(&table),
        |h| *h.read(),
        |h| h.write().add_one(),
    );
}

fn rwlock(c: &mut Criterion, op: Op, num_readers: u32) {
    let table = Arc::new(RwLock::new(1));
    contention(
        c,
        op,
        "rwlock",
        num_readers,
        || Arc::clone(&table),
        |h| *h.read(),
        |h| *h.write() += 1,
    );
}

fn benchmarks(c: &mut Criterion) {
    for variant in [lockless, sync, rwlock] {
        variant(c, Op::ReadUncontended, 0);
    }
    for op in [Op::ReadNoWriter, Op::Read, Op::Write] {
        for variant in [lockless, sync, rwlock] {
            for n in NUM_READERS {
                variant(c, op, n);
            }
        }
    }
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
