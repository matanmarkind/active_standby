// If there are errors you need additional flags to use checkpointing (see
// docs). Example of what I did:
//
//      $ RUST_BACKTRACE=full cargo loom --features loom/checkpoint -- --nocapture

#![cfg(loom)]

// Generated models. See tests/README.md for what a program may do, and why
// these ops are enough.

use active_standby::loom_coverage::{self, Event};
use active_standby::UpdateTables;
use loom::sync::Arc;
use loom::thread;
use proptest::prelude::*;
use proptest::strategy::Union;
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::time::Duration;

/// Something a thread does with its own handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    /// Takes a guard, checks the value, and drops it.
    Read,
    /// Takes a write guard, adds one, and drops it.
    Write,
    /// Replaces the handle with a clone of it, dropping the old one.
    Reclone,
    /// Moves the handle to a new thread, which does the rest of this thread's
    /// ops. Joins that thread.
    MoveHandle,
    /// Takes a guard while holding a write guard, adds one, and drops the
    /// write guard, whose swap leaves the guard on the standby table. Then
    /// reads the guard's value and drops it.
    ReadAcrossSwap,
}

#[derive(Clone, Copy, Debug)]
enum Primitive {
    Unsync,
    /// With this many reader shards.
    Sync(usize),
}

/// What a thread holds to use the lock: its own unsync handle, or an `Arc` of
/// the sync lock.
trait Handle: Clone + Send + 'static {
    fn read(&self) -> impl Deref<Target = i32>;
    fn write(&self) -> impl WriteGuard;
}

trait WriteGuard: Deref<Target = i32> {
    fn add_one(&mut self);
}

#[derive(Clone, Debug)]
struct Program {
    primitive: Primitive,
    main: Vec<Op>,
    /// Each other thread's ops. Its handle is cloned on main.
    spawned: Vec<Vec<Op>>,
}

/// The programs an exhaustive run covers, and the bound it runs them at.
struct Scope {
    primitives: &'static [Primitive],
    /// Counting the threads `MoveHandle` starts. At most loom's limit of 5.
    max_threads: usize,
    /// Between all threads.
    max_ops: usize,
    ops: &'static [Op],
    preemption_bound: usize,
}

/// Leaks its value if dropped while panicking. Every lock handle a model
/// moves into a spawned thread goes in one: once a model fails, dropping
/// them can panic again (on loom primitives used outside the execution, or
/// on a mutex the failure poisoned), which aborts the process before the
/// failure is reported.
#[derive(Clone)]
struct LeakOnPanic<T>(ManuallyDrop<T>);

struct AddOne {}

/// A thread's handle, and what it has seen, to check its reads.
struct Thread<H> {
    handle: LeakOnPanic<H>,
    /// Reads never go back: once a reader sees an update it keeps seeing it,
    /// and a thread sees its own writes.
    floor: i32,
    /// Reads never see more updates than the program makes.
    max: i32,
}

impl<T> LeakOnPanic<T> {
    fn new(t: T) -> LeakOnPanic<T> {
        LeakOnPanic(ManuallyDrop::new(t))
    }
}

impl<T> Deref for LeakOnPanic<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Drop for LeakOnPanic<T> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            // SAFETY: Dropped once, here, and never used again.
            unsafe { ManuallyDrop::drop(&mut self.0) };
        }
    }
}

impl<'a> UpdateTables<'a, i32, ()> for AddOne {
    fn apply_first(&mut self, table: &'a mut i32) {
        *table += 1;
    }
    fn apply_second(mut self, table: &mut i32) {
        self.apply_first(table);
    }
}

impl Handle for active_standby::unsync::AsLockHandle<i32> {
    fn read(&self) -> impl Deref<Target = i32> {
        active_standby::unsync::AsLockHandle::read(self)
    }
    fn write(&self) -> impl WriteGuard {
        active_standby::unsync::AsLockHandle::write(self)
    }
}

impl Handle for Arc<active_standby::sync::AsLock<i32>> {
    fn read(&self) -> impl Deref<Target = i32> {
        active_standby::sync::AsLock::read(self)
    }
    fn write(&self) -> impl WriteGuard {
        active_standby::sync::AsLock::write(self)
    }
}

impl WriteGuard for active_standby::unsync::AsLockWriteGuard<'_, i32> {
    fn add_one(&mut self) {
        self.update_tables(AddOne {});
    }
}

impl WriteGuard for active_standby::sync::AsLockWriteGuard<'_, i32> {
    fn add_one(&mut self) {
        self.update_tables(AddOne {});
    }
}

impl Op {
    fn writes(self) -> bool {
        matches!(self, Op::Write | Op::ReadAcrossSwap)
    }
}

impl Program {
    fn concurrent_ops(&self) -> impl Iterator<Item = Op> + '_ {
        self.main
            .iter()
            .chain(self.spawned.iter().flatten())
            .copied()
    }

    fn num_threads(&self) -> usize {
        let helpers = self.concurrent_ops().filter(|&op| op == Op::MoveHandle);
        1 + self.spawned.len() + helpers.count()
    }

    fn total_updates(&self) -> i32 {
        i32::try_from(self.concurrent_ops().filter(|op| op.writes()).count()).unwrap()
    }

    /// Whether there is anything to race: a write, and some other thread
    /// doing something at the same time.
    fn is_interesting(&self) -> bool {
        let threads = usize::from(!self.main.is_empty()) + self.spawned.len();
        self.concurrent_ops().any(Op::writes) && threads >= 2
    }
}

impl<H: Handle> Thread<H> {
    fn new(handle: LeakOnPanic<H>, max: i32) -> Thread<H> {
        Thread {
            handle,
            floor: 0,
            max,
        }
    }

    fn check(&mut self, value: i32) {
        assert!(
            (self.floor..=self.max).contains(&value),
            "read {value}, expected {}..={}",
            self.floor,
            self.max
        );
        self.floor = value;
    }

    fn run(mut self, ops: &[Op]) -> Thread<H> {
        for (i, &op) in ops.iter().enumerate() {
            match op {
                Op::Read => {
                    let value = *self.handle.read();
                    self.check(value);
                }
                Op::Write => {
                    let mut wg = self.handle.write();
                    wg.add_one();
                    let value = *wg;
                    drop(wg);
                    self.check(value);
                }
                Op::Reclone => self.handle = self.handle.clone(),
                Op::ReadAcrossSwap => {
                    let mut wg = self.handle.write();
                    let guard = self.handle.read();
                    wg.add_one();
                    let written = *wg;
                    drop(wg);
                    let value = *guard;
                    drop(guard);
                    self.check(value);
                    self.check(written);
                }
                Op::MoveHandle => {
                    let rest = ops[i + 1..].to_vec();
                    return thread::spawn(move || self.run(&rest)).join().unwrap();
                }
            }
        }
        self
    }
}

fn run(program: &Program) {
    match program.primitive {
        Primitive::Unsync => {
            let handle = active_standby::unsync::AsLockHandle::from_identical(0, 0);
            run_with(program, handle);
        }
        Primitive::Sync(num_shards) => {
            let lock = active_standby::sync::AsLock::from_identical_with_shards(0, 0, num_shards);
            run_with(program, Arc::new(lock));
        }
    }
}

fn run_with<H: Handle>(program: &Program, handle: H) {
    let max = program.total_updates();
    let handle = LeakOnPanic::new(handle);
    let spawned_handles: Vec<_> = program.spawned.iter().map(|_| handle.clone()).collect();

    let mut joins = vec![];
    for (ops, handle) in program.spawned.iter().cloned().zip(spawned_handles) {
        joins.push(thread::spawn(move || {
            Thread::new(handle, max).run(&ops);
        }));
    }

    let main = Thread::new(handle, max).run(&program.main);
    for join in joins {
        join.join().unwrap();
    }

    assert_eq!(*main.handle.read(), max);
    // Swap, so that readers see the other table.
    drop(main.handle.write());
    assert_eq!(*main.handle.read(), max, "the tables diverged");
}

/// Runs `program` under loom, printing it if it fails. Past `max_duration`,
/// loom stops exploring and passes. `LOOM_MAX_PREEMPTIONS` and
/// `LOOM_MAX_DURATION` are ignored: each tier sets its own bounds.
fn check(program: &Program, preemption_bound: usize, max_duration: Option<Duration>) {
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(preemption_bound);
    builder.max_duration = max_duration;
    let model = program.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        builder.check(move || run(&model));
    }));
    if let Err(panic) = result {
        eprintln!("failing program, at {preemption_bound} preemptions: {program:#?}");
        std::panic::resume_unwind(panic);
    }
}

/// Every sequence of `ops` of at most `max_len` ops.
fn sequences(ops: &[Op], max_len: usize) -> Vec<Vec<Op>> {
    let mut all = vec![vec![]];
    let mut last: Vec<Vec<Op>> = vec![vec![]];
    for _ in 0..max_len {
        let mut next = vec![];
        for seq in &last {
            for &op in ops {
                let mut seq = seq.clone();
                seq.push(op);
                next.push(seq);
            }
        }
        all.extend(next.iter().cloned());
        last = next;
    }
    all
}

fn programs(scope: &Scope) -> Vec<Program> {
    let seqs = sequences(scope.ops, scope.max_ops);
    let nonempty: Vec<_> = seqs.iter().filter(|seq| !seq.is_empty()).collect();
    // At most two other threads, since loom's time grows steeply with each.
    // They are interchangeable, so take each unordered set once.
    let mut spawned_sets: Vec<Vec<Vec<Op>>> = vec![vec![]];
    for (i, &a) in nonempty.iter().enumerate() {
        spawned_sets.push(vec![a.clone()]);
        for &b in &nonempty[i..] {
            if a.len() + b.len() <= scope.max_ops {
                spawned_sets.push(vec![a.clone(), b.clone()]);
            }
        }
    }

    let mut programs = vec![];
    for &primitive in scope.primitives {
        for main in &seqs {
            for spawned in &spawned_sets {
                let len = main.len() + spawned.iter().map(Vec::len).sum::<usize>();
                if len > scope.max_ops {
                    continue;
                }
                let program = Program {
                    primitive,
                    main: main.clone(),
                    spawned: spawned.clone(),
                };
                if program.is_interesting() && program.num_threads() <= scope.max_threads {
                    programs.push(program);
                }
            }
        }
    }
    programs
}

/// Set to `index/count` to run only every `count`th program, from the
/// `index`th (counting from 1), so that copies of a test can split its
/// programs (see `tests/loom_parallel.sh`).
const SHARD: &str = "LOOM_EXHAUSTIVE_SHARD";

fn shard() -> Option<(usize, usize)> {
    let shard = std::env::var(SHARD).ok()?;
    let parsed = shard
        .split_once('/')
        .and_then(|(index, count)| Some((index.parse().ok()?, count.parse().ok()?)));
    match parsed {
        Some((index, count)) if (1..=count).contains(&index) => Some((index, count)),
        _ => panic!("{SHARD} must be index/count, with 1 <= index <= count: {shard}"),
    }
}

/// Runs every program in `scope`, or this copy's share of them (`SHARD`). If
/// it ran them all, fails if together they miss one of `events`.
fn exhaustive(scope: &Scope, events: &[Event]) {
    let (shard_index, shard_count) = shard().unwrap_or((1, 1));
    let programs: Vec<_> = programs(scope)
        .into_iter()
        .skip(shard_index - 1)
        .step_by(shard_count)
        .collect();
    let start = std::time::Instant::now();
    loom_coverage::reset();
    for program in &programs {
        check(program, scope.preemption_bound, None);
    }
    let counts = loom_coverage::take(events);
    eprintln!("{} programs in {:?}", programs.len(), start.elapsed());
    if shard_count > 1 {
        return;
    }
    for (event, count) in &counts {
        eprintln!("{count:>12}  {event:?}");
    }
    let missed: Vec<_> = counts.iter().filter(|(_, count)| *count == 0).collect();
    assert!(missed.is_empty(), "no program took these paths: {missed:?}");
}

// `sampled_large`: random programs from a scope too big to run exhaustively.
// LARGE_MAX_THREADS counts main and the threads ops start. A case that runs
// out of LARGE_MAX_DURATION fails, having explored only some of its
// schedules.
const LARGE_PREEMPTION_BOUND: usize = 3;
const LARGE_MAX_DURATION: Duration = Duration::from_hours(2);
const LARGE_MAX_THREADS: usize = 4;
const LARGE_MAX_OPS: usize = 8;
const LARGE_MAX_OPS_PER_THREAD: usize = 4;

/// Turns the ops that start a thread into `Read`s once `LARGE_MAX_THREADS`
/// is reached.
fn fit_thread_limit(mut program: Program) -> Program {
    let mut helpers_left = LARGE_MAX_THREADS - 1 - program.spawned.len();
    let ops = program
        .main
        .iter_mut()
        .chain(program.spawned.iter_mut().flatten());
    for op in ops {
        if *op == Op::MoveHandle {
            if helpers_left == 0 {
                *op = Op::Read;
            } else {
                helpers_left -= 1;
            }
        }
    }
    program
}

/// Programs on one of `primitives`, drawing each op by its weight in `ops`.
fn program(
    primitives: &'static [Primitive],
    ops: &'static [(u32, Op)],
) -> impl Strategy<Value = Program> {
    let weighted: Vec<_> = ops.iter().map(|&(weight, op)| (weight, Just(op))).collect();
    let op = Union::new_weighted(weighted);
    let primitive = prop::sample::select(primitives);
    let main = prop::collection::vec(op.clone(), 0..=LARGE_MAX_OPS_PER_THREAD);
    let thread = prop::collection::vec(op, 1..=LARGE_MAX_OPS_PER_THREAD);
    let spawned = prop::collection::vec(thread, 1..LARGE_MAX_THREADS);
    (primitive, main, spawned)
        .prop_map(|(primitive, main, spawned)| {
            fit_thread_limit(Program {
                primitive,
                main,
                spawned,
            })
        })
        .prop_filter("too many ops", |program| {
            program.concurrent_ops().count() <= LARGE_MAX_OPS
        })
        .prop_filter("nothing to race", Program::is_interesting)
}

/// Proptest's config from the `PROPTEST_*` environment variables, with
/// smaller defaults for the case count and shrink time.
fn config() -> ProptestConfig {
    let mut config = ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = 10;
    }
    // Each shrink step reruns loom, for up to LARGE_MAX_DURATION.
    if std::env::var_os("PROPTEST_MAX_SHRINK_TIME").is_none() {
        config.max_shrink_time = 10 * 60 * 1000;
    }
    config
}

fn check_large(program: &Program) {
    let start = std::time::Instant::now();
    check(program, LARGE_PREEMPTION_BOUND, Some(LARGE_MAX_DURATION));
    assert!(
        start.elapsed() < LARGE_MAX_DURATION,
        "not complete at {LARGE_PREEMPTION_BOUND} preemptions in \
         {LARGE_MAX_DURATION:?}, so the scope is too big"
    );
}

mod sync {
    use super::*;

    /// The smallest scope that takes every path and kills every sync mutant
    /// (`tests/loom_mutants.rs`).
    const FAST: Scope = Scope {
        primitives: &[Primitive::Sync(1), Primitive::Sync(2)],
        max_threads: 2,
        max_ops: 3,
        ops: &[Op::Read, Op::ReadAcrossSwap],
        preemption_bound: 2,
    };

    /// One step past `FAST` in each dimension. This also adds shard contention
    /// when there are more threads than shards.
    const FULL: Scope = Scope {
        primitives: &[Primitive::Sync(1), Primitive::Sync(2), Primitive::Sync(4)],
        max_threads: 3,
        max_ops: 4,
        ops: &[Op::Read, Op::Write, Op::ReadAcrossSwap],
        preemption_bound: 3,
    };

    const LARGE_PRIMITIVES: &[Primitive] = &[Primitive::Sync(1), Primitive::Sync(2)];
    const LARGE_OPS: &[(u32, Op)] = &[(4, Op::Read), (2, Op::Write), (2, Op::ReadAcrossSwap)];

    #[test]
    fn exhaustive_fast() {
        exhaustive(&FAST, loom_coverage::SYNC);
    }

    #[test]
    #[ignore = "too slow to run every time, CI runs it with tests/loom_parallel.sh"]
    fn exhaustive_full() {
        exhaustive(&FULL, loom_coverage::SYNC);
    }

    proptest! {
        #![proptest_config(config())]
        #[test]
        #[ignore = "a case can take minutes, the nightly workflow runs it"]
        fn sampled_large(program in program(LARGE_PRIMITIVES, LARGE_OPS)) {
            check_large(&program);
        }
    }
}

mod unsync {
    use super::*;

    /// The smallest scope that takes every path and kills every unsync mutant
    /// (`tests/loom_mutants.rs`).
    const FAST: Scope = Scope {
        primitives: &[Primitive::Unsync],
        max_threads: 2,
        max_ops: 3,
        ops: &[Op::Read, Op::Reclone, Op::ReadAcrossSwap],
        preemption_bound: 1,
    };

    /// One step past `FAST` in each dimension.
    const FULL: Scope = Scope {
        primitives: &[Primitive::Unsync],
        max_threads: 3,
        max_ops: 4,
        ops: &[
            Op::Read,
            Op::Write,
            Op::Reclone,
            Op::MoveHandle,
            Op::ReadAcrossSwap,
        ],
        preemption_bound: 2,
    };

    const LARGE_PRIMITIVES: &[Primitive] = &[Primitive::Unsync];
    const LARGE_OPS: &[(u32, Op)] = &[
        (4, Op::Read),
        (2, Op::Write),
        (2, Op::ReadAcrossSwap),
        (1, Op::Reclone),
        (1, Op::MoveHandle),
    ];

    #[test]
    fn exhaustive_fast() {
        exhaustive(&FAST, loom_coverage::UNSYNC);
    }

    #[test]
    #[ignore = "too slow to run every time, CI runs it with tests/loom_parallel.sh"]
    fn exhaustive_full() {
        exhaustive(&FULL, loom_coverage::UNSYNC);
    }

    proptest! {
        #![proptest_config(config())]
        #[test]
        #[ignore = "a case can take minutes, the nightly workflow runs it"]
        fn sampled_large(program in program(LARGE_PRIMITIVES, LARGE_OPS)) {
            check_large(&program);
        }
    }
}
