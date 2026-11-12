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
use criterion::{criterion_group, criterion_main, BenchmarkId, Bencher, Criterion};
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
            while !stop.load(Ordering::Relaxed) {
                f();
            }
        }));
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            t.join().unwrap();
        }
    }
}

// Every benchmark uses the same setup: N background threads reading nonstop,
// N in {1, 6, 14}. Each compares lockless v. sync v. a plain
// `parking_lot::RwLock`. Benchmark ids are `{op}/{variant}/{N}`.
//
// - `rguard/{variant}/{N}`: time to take a read guard, while 1 more background
//   thread writes nonstop. This is the workload active_standby exists for.
//   Lockless readers only write their own epoch counter, so they share nothing
//   writable and reads stay flat as N grows. Sync (and a plain RwLock) has
//   every reader do an atomic RMW on the same lock word, so that cache line
//   bounces between cores. Sync reads never block on the writer though, which
//   a plain RwLock does.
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
    Read,
    Write,
}

impl Op {
    fn group_name(self) -> &'static str {
        match self {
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
        Op::Read => {
            let w = make_handle();
            bg.spawn(move || write(&w));
            Box::new(|b| b.iter(|| assert_gt!(read(&h), 0)))
        }
        Op::Write => Box::new(|b| b.iter(|| write(&h))),
    };

    c.benchmark_group(op.group_name())
        .bench_function(BenchmarkId::new(variant, num_readers), routine);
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
    for op in [Op::Read, Op::Write] {
        for variant in [lockless, sync, rwlock] {
            for n in NUM_READERS {
                variant(c, op, n);
            }
        }
    }
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
