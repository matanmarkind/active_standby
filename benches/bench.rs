/// Benchmarks for the table, using criterion so they run on stable. (example
/// invocations in `tests/tests_script.sh`)
///
///     $ cargo bench                         # everything
///     $ cargo bench -- rguard_work/unsync   # filter by regex on the benchmark id
///
/// See the comment above `NUM_READERS` for what each benchmark measures.
///
/// Useful to also run this with tsan. In order to do that you need the rust src
/// code:
///
///     $ rustup component add --toolchain nightly rust-src
///
/// See historical benchmark results in "`active_standby/benches/records`/".
use active_standby::UpdateTables;
use criterion::{criterion_group, criterion_main, Bencher, BenchmarkId, Criterion, SamplingMode};
use more_asserts::assert_gt;
use parking_lot::RwLock;
use std::hint::{black_box, spin_loop};
use std::ops::{Deref, Range};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct AddOne {}
impl<'a> UpdateTables<'a, i32, ()> for AddOne {
    fn apply_first(&mut self, table: &'a mut i32) {
        *table += 1;
    }
    fn apply_second(mut self, table: &mut i32) {
        self.apply_first(table);
    }
}

pub mod unsync {
    active_standby::generate_unsync_aslockhandle!(i32);

    impl AsLockWriteGuard<'_> {
        pub fn add_one(&mut self) {
            self.guard.update_tables(super::AddOne {});
        }
    }
}

pub mod sync {
    active_standby::generate_sync_aslock!(i32);

    impl AsLockWriteGuard<'_> {
        pub fn add_one(&mut self) {
            self.guard.update_tables(super::AddOne {});
        }
    }
}

/// What the benchmarks need from each variant. `handle` is called once per
/// thread, since unsync needs a handle per thread.
trait Lock: Send + 'static {
    type ReadGuard<'a>: Deref<Target = i32>
    where
        Self: 'a;
    type WriteGuard<'a>
    where
        Self: 'a;

    const NAME: &'static str;
    fn handle(&self) -> Self;
    fn read(&self) -> Self::ReadGuard<'_>;
    fn write(&self) -> Self::WriteGuard<'_>;
    /// A deliberately tiny update, so a write measures the lock (and, for
    /// unsync and sync, logging the update to replay), not the update.
    fn update(guard: &mut Self::WriteGuard<'_>);
}

impl Lock for unsync::AsLockHandle {
    type ReadGuard<'a> = active_standby::unsync::AsLockReadGuard<'a, i32>;
    type WriteGuard<'a> = unsync::AsLockWriteGuard<'a>;
    const NAME: &'static str = "unsync";
    fn handle(&self) -> Self {
        self.clone()
    }
    fn read(&self) -> Self::ReadGuard<'_> {
        (**self).read()
    }
    fn write(&self) -> Self::WriteGuard<'_> {
        unsync::AsLockHandle::write(self)
    }
    fn update(guard: &mut Self::WriteGuard<'_>) {
        guard.add_one();
    }
}

impl Lock for Arc<sync::AsLock> {
    type ReadGuard<'a> = active_standby::sync::AsLockReadGuard<'a, i32>;
    type WriteGuard<'a> = sync::AsLockWriteGuard<'a>;
    const NAME: &'static str = "sync";
    fn handle(&self) -> Self {
        Arc::clone(self)
    }
    fn read(&self) -> Self::ReadGuard<'_> {
        (***self).read()
    }
    fn write(&self) -> Self::WriteGuard<'_> {
        sync::AsLock::write(self)
    }
    fn update(guard: &mut Self::WriteGuard<'_>) {
        guard.add_one();
    }
}

/// `left-right`, a crate with the same objectives, which offers `!Sync` read
/// handles. Each thread gets its own `ReadHandle`. Its `WriteHandle` is single
/// and not `Clone`, so threads share it behind a mutex, as unsync and sync also
/// lock for writes. A write is `append` (the tiny update) and, when the guard
/// is dropped, `publish`.
struct LeftRight {
    read: left_right::ReadHandle<i32>,
    write: Arc<parking_lot::Mutex<left_right::WriteHandle<i32, AddOne>>>,
}

impl left_right::Absorb<AddOne> for i32 {
    fn absorb_first(&mut self, _: &mut AddOne, _: &Self) {
        *self += 1;
    }
    fn sync_with(&mut self, first: &Self) {
        *self = *first;
    }
}

impl LeftRight {
    fn new(t: i32) -> LeftRight {
        let (write, read) = left_right::new_from_empty::<i32, AddOne>(t);
        LeftRight {
            read,
            write: Arc::new(parking_lot::Mutex::new(write)),
        }
    }
}

struct LeftRightWriteGuard<'a>(parking_lot::MutexGuard<'a, left_right::WriteHandle<i32, AddOne>>);

impl Drop for LeftRightWriteGuard<'_> {
    fn drop(&mut self) {
        self.0.publish();
    }
}

impl Lock for LeftRight {
    type ReadGuard<'a> = left_right::ReadGuard<'a, i32>;
    type WriteGuard<'a> = LeftRightWriteGuard<'a>;
    const NAME: &'static str = "left_right";
    fn handle(&self) -> Self {
        LeftRight {
            read: self.read.clone(),
            write: Arc::clone(&self.write),
        }
    }
    fn read(&self) -> Self::ReadGuard<'_> {
        self.read
            .enter()
            .expect("the write handle outlives the benchmark")
    }
    fn write(&self) -> Self::WriteGuard<'_> {
        LeftRightWriteGuard(self.write.lock())
    }
    fn update(guard: &mut Self::WriteGuard<'_>) {
        guard.0.append(AddOne {});
    }
}

impl Lock for Arc<RwLock<i32>> {
    type ReadGuard<'a> = parking_lot::RwLockReadGuard<'a, i32>;
    type WriteGuard<'a> = parking_lot::RwLockWriteGuard<'a, i32>;
    const NAME: &'static str = "rwlock";
    fn handle(&self) -> Self {
        Arc::clone(self)
    }
    fn read(&self) -> Self::ReadGuard<'_> {
        RwLock::read(self)
    }
    fn write(&self) -> Self::WriteGuard<'_> {
        RwLock::write(self)
    }
    fn update(guard: &mut Self::WriteGuard<'_>) {
        **guard += 1;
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

/// `SplitMix64`: a tiny, seedable generator, so every run draws the same
/// simulated work and can be replayed exactly. Not worth a `rand` dependency
/// for a few durations.
struct Rng(u64);

impl Rng {
    /// Base seed for all the work benchmarks. Each thread gets its own stream,
    /// derived from this and the thread's number.
    const SEED: u64 = 0x5eed_ac71_5e57_a2db;

    fn for_thread(thread: u64) -> Rng {
        let mut rng = Rng(Self::SEED ^ thread.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        rng.next();
        rng
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn duration(&mut self, range: &Range<Duration>) -> Duration {
        let nanos = |d: Duration| u64::try_from(d.as_nanos()).unwrap();
        let (lo, hi) = (nanos(range.start), nanos(range.end));
        Duration::from_nanos(lo + self.next() % (hi - lo))
    }
}

/// Simulated work: spin until `d` has passed. Not `thread::sleep`, which can't
/// wait as little as a few µs (Linux's default timer slack is ~50 µs) and
/// deschedules the thread, so its core would idle and its caches cool, unlike
/// a thread doing real work.
fn spin_for(d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        spin_loop();
    }
}

// Simulated work for the `*_work` benchmarks: how long each thread holds its
// guard, and how long it "thinks" between guards. Readers read often and
// briefly. The writer holds its guard longer and writes far less often, as in
// the read-heavy workloads active_standby is for.
const READ_HOLD: Range<Duration> = Duration::from_micros(1)..Duration::from_micros(2);
const READ_THINK: Range<Duration> = Duration::from_micros(1)..Duration::from_micros(5);
const WRITE_HOLD: Range<Duration> = Duration::from_micros(2)..Duration::from_micros(10);
const WRITE_THINK: Range<Duration> = Duration::from_micros(10)..Duration::from_micros(100);

// Each benchmark compares unsync v. sync v. `left-right` (see `LeftRight`) v. a
// plain `parking_lot::RwLock`.
// Benchmark ids are `{op}/{variant}/{N}`, with N background reader threads, N
// in {2, 14}: active_standby is for many concurrent readers.
//
// Every benchmark times only the lock, never the work done while holding a
// guard: for a read, taking the guard (including any wait for it) and dropping
// it; for a write, taking the guard (including waiting for readers and, for
// unsync and sync, replaying the last guard's updates), a tiny update, and
// dropping it (the swap).
//
// - `rguard_uncontended/{variant}`: a read with no other threads using the
//   lock. The read path's own cost, and the quietest number, so it shows small
//   regressions the contended benchmarks hide in noise. Unsync takes a guard
//   with a load, a store, a `SeqCst` fence (`mfence` on x86) and a load, and
//   drops it with a load and a store. Sync looks up its thread's shard, then
//   takes it with an atomic RMW, a `SeqCst` fence and a load, and drops it with
//   another RMW. A plain RwLock takes it with a CAS and drops it with an RMW.
//
// - `rguard_no_writer/{variant}/{N}`: a read while N threads read nonstop and
//   nothing writes. This isolates readers sharing cache lines. Unsync readers
//   share nothing writable. Sync readers each do their RMWs on their own cache
//   padded shard, so they rarely share a cache line. A plain RwLock has every
//   reader do its RMWs on the same lock word.
//
// - `rguard_contention/{variant}/{N}` and `wguard_contention/{variant}/{N}`: a
//   read, or a write, while N threads read nonstop and (for reads) 1 more
//   writes nonstop. Every thread takes and drops guards as fast as it can, so
//   this is the lock under maximum contention. Neither unsync nor sync reads
//   ever block on the writer, while a plain RwLock's do. The unsync writer
//   swaps each reader's own table pointer and checks its epoch; sync checks
//   every shard of the standby table; both wait only for readers still on the
//   standby table. A plain RwLock's writer waits for all readers.
//
// - `rguard_work/{variant}/{N}` and `wguard_work/{variant}/{N}`: the same, but
//   every thread, including the bench thread, holds each guard and thinks
//   between guards for a simulated time (`READ_HOLD` etc.), and the writer
//   writes far less often. This is closer to a real read-heavy workload. A
//   plain RwLock's readers now wait for the writer's whole hold, and its writer
//   for readers' holds; active_standby's readers never wait, and its writer
//   only for readers still on the standby table.
//
//   Timing each part costs 2 `Instant::now` calls (~20 ns each on Linux), the
//   same for every variant, so compare variants rather than reading the
//   numbers as absolute.
//
// For meaningful results keep N + 2 <= the number of cores.
const NUM_READERS: [u64; 2] = [2, 14];

#[derive(Clone, Copy)]
enum Op {
    ReadUncontended,
    ReadNoWriter,
    ReadContention,
    WriteContention,
    ReadWork,
    WriteWork,
}

impl Op {
    fn group_name(self) -> &'static str {
        match self {
            Op::ReadUncontended => "rguard_uncontended",
            Op::ReadNoWriter => "rguard_no_writer",
            Op::ReadContention => "rguard_contention",
            Op::WriteContention => "wguard_contention",
            Op::ReadWork => "rguard_work",
            Op::WriteWork => "wguard_work",
        }
    }

    fn work(self) -> bool {
        matches!(self, Op::ReadWork | Op::WriteWork)
    }
}

/// A read, holding the guard for `hold`. Returns the time spent taking and
/// dropping the guard, not the hold.
fn timed_read<L: Lock>(h: &L, hold: Duration) -> Duration {
    let start = Instant::now();
    let guard = h.read();
    let taken = Instant::now();
    assert_gt!(*guard, 0);
    spin_for(hold);
    let dropping = Instant::now();
    drop(guard);
    let dropped = Instant::now();
    (taken - start) + (dropped - dropping)
}

/// As `timed_read`, for a write with a tiny update.
fn timed_write<L: Lock>(h: &L, hold: Duration) -> Duration {
    let start = Instant::now();
    let mut guard = h.write();
    L::update(&mut guard);
    let taken = Instant::now();
    spin_for(hold);
    let dropping = Instant::now();
    drop(guard);
    let dropped = Instant::now();
    (taken - start) + (dropped - dropping)
}

/// Runs one benchmark. The background threads are started once, outside the
/// measured routine, since criterion calls the routine many times (warmup and
/// each sample) and respawning threads per call would skew the results.
fn bench<L: Lock>(c: &mut Criterion, op: Op, num_readers: u64, lock: &L) {
    let mut bg = Background::new();
    for reader in 0..num_readers {
        let h = lock.handle();
        if op.work() {
            let mut rng = Rng::for_thread(1 + reader);
            bg.spawn(move || {
                black_box(timed_read(&h, rng.duration(&READ_HOLD)));
                spin_for(rng.duration(&READ_THINK));
            });
        } else {
            bg.spawn(move || {
                black_box(*h.read());
            });
        }
    }
    let writer_thread = 1 + num_readers;
    match op {
        Op::ReadContention => {
            let w = lock.handle();
            bg.spawn(move || {
                let mut guard = w.write();
                L::update(&mut guard);
            });
        }
        Op::ReadWork => {
            let w = lock.handle();
            let mut rng = Rng::for_thread(writer_thread);
            bg.spawn(move || {
                black_box(timed_write(&w, rng.duration(&WRITE_HOLD)));
                spin_for(rng.duration(&WRITE_THINK));
            });
        }
        Op::ReadUncontended | Op::ReadNoWriter | Op::WriteContention | Op::WriteWork => {}
    }

    let h = lock.handle();
    // The bench thread is thread 0: a reader, or the writer for `wguard_*`.
    let mut rng = Rng::for_thread(0);
    let routine: Box<dyn FnMut(&mut Bencher)> = match op {
        Op::ReadUncontended | Op::ReadNoWriter | Op::ReadContention => {
            Box::new(|b| b.iter(|| assert_gt!(*h.read(), 0)))
        }
        Op::WriteContention => Box::new(|b| {
            b.iter(|| {
                let mut guard = h.write();
                L::update(&mut guard);
            });
        }),
        Op::ReadWork => Box::new(|b| {
            b.iter_custom(|iters| {
                (0..iters)
                    .map(|_| {
                        let t = timed_read(&h, rng.duration(&READ_HOLD));
                        spin_for(rng.duration(&READ_THINK));
                        t
                    })
                    .sum()
            });
        }),
        Op::WriteWork => Box::new(|b| {
            b.iter_custom(|iters| {
                (0..iters)
                    .map(|_| {
                        let t = timed_write(&h, rng.duration(&WRITE_HOLD));
                        spin_for(rng.duration(&WRITE_THINK));
                        t
                    })
                    .sum()
            });
        }),
    };

    let mut group = c.benchmark_group(op.group_name());
    if op.work() {
        // Criterion budgets by timed time, but here most of each iteration is
        // untimed work (holds and think times, 10-100x the lock's own cost),
        // so the default budgets would take minutes per benchmark.
        group
            .sampling_mode(SamplingMode::Flat)
            .sample_size(20)
            .warm_up_time(Duration::from_millis(50))
            .measurement_time(Duration::from_millis(200));
    }
    match op {
        Op::ReadUncontended => group.bench_function(L::NAME, routine),
        _ => group.bench_function(BenchmarkId::new(L::NAME, num_readers), routine),
    };
    drop(group);
    // Stop and join the background threads before the next benchmark starts.
    drop(bg);
}

fn variants(c: &mut Criterion, op: Op, num_readers: u64) {
    bench(c, op, num_readers, &unsync::AsLockHandle::new(1));
    bench(c, op, num_readers, &Arc::new(sync::AsLock::new(1)));
    bench(c, op, num_readers, &LeftRight::new(1));
    bench(c, op, num_readers, &Arc::new(RwLock::new(1)));
}

fn benchmarks(c: &mut Criterion) {
    variants(c, Op::ReadUncontended, 0);
    for op in [
        Op::ReadNoWriter,
        Op::ReadContention,
        Op::WriteContention,
        Op::ReadWork,
        Op::WriteWork,
    ] {
        for n in NUM_READERS {
            variants(c, op, n);
        }
    }
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
