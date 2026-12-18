//! The programs the loom models (tests/loom.rs) run, how they are generated,
//! and how a thread runs them. tests/genmc.rs runs the same programs on std's
//! threads.

// Each test that includes this module uses only part of it.
#![allow(dead_code)]

use active_standby::UpdateTables;
#[cfg(loom)]
use loom::{sync::Arc, thread};
use std::mem::ManuallyDrop;
use std::ops::Deref;
#[cfg(not(loom))]
use std::{sync::Arc, thread};

/// Something a thread does with its own handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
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
pub enum Primitive {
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
pub struct Program {
    pub primitive: Primitive,
    pub main: Vec<Op>,
    /// Each other thread's ops. Its handle is cloned on main.
    pub spawned: Vec<Vec<Op>>,
}

/// The programs an exhaustive run covers, and the bound it runs them at.
pub struct Scope {
    pub primitives: &'static [Primitive],
    /// Counting the threads `MoveHandle` starts. At most loom's limit of 5.
    pub max_threads: usize,
    /// Between all threads.
    pub max_ops: usize,
    pub ops: &'static [Op],
    pub preemption_bound: usize,
}

/// The smallest scope that takes every path and kills every sync mutant
/// (`tests/loom_mutants.rs`).
pub const SYNC_FAST: Scope = Scope {
    primitives: &[Primitive::Sync(1), Primitive::Sync(2)],
    max_threads: 2,
    max_ops: 3,
    ops: &[Op::Read, Op::ReadAcrossSwap],
    preemption_bound: 2,
};

/// The smallest scope that takes every path and kills every unsync mutant
/// (`tests/loom_mutants.rs`).
pub const UNSYNC_FAST: Scope = Scope {
    primitives: &[Primitive::Unsync],
    max_threads: 2,
    max_ops: 3,
    ops: &[Op::Read, Op::Reclone, Op::ReadAcrossSwap],
    preemption_bound: 1,
};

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
    pub fn concurrent_ops(&self) -> impl Iterator<Item = Op> + '_ {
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
    pub fn is_interesting(&self) -> bool {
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

pub fn run(program: &Program) {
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

pub fn programs(scope: &Scope) -> Vec<Program> {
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
