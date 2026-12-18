//! Threads that loop over the ops of the loom models (`tests/loom.rs`) on one
//! lock, so that Miri and the sanitizers see their accesses overlap (see
//! "Stress" in tests/README.md).

#![cfg(not(loom))]

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;

#[cfg(miri)]
use active_standby::coverage::{self, Event};

/// Something a thread does with its own handle, as in `programs/mod.rs`.
/// `Reclone` and `MoveHandle` add no race to sync (see tests/README.md), but
/// cost little here.
#[derive(Clone, Copy)]
enum Op {
    /// Takes a guard, checks the value, and drops it.
    Read,
    /// Takes a write guard, adds one twice, and drops it.
    Write,
    /// Replaces the handle with a clone of it.
    Reclone,
    /// Moves the handle to a new thread, which carries on.
    MoveHandle,
    /// Leaves a read guard on the standby table, where other threads' writes
    /// must wait for it, then ends their wait.
    ReadAcrossSwap,
}

/// How a thread's `run` ends: with the paths it took, and the new thread it
/// moved to, if any, which the test joins. Not joined by the thread that moved,
/// so that threads replace each other rather than nest.
struct Exit {
    #[cfg(miri)]
    took: Vec<Event>,
    moved: Option<thread::JoinHandle<Exit>>,
}

/// What a thread holds to use the lock: its own unsync handle, or an `Arc` of
/// the sync lock.
trait Handle: Clone + Send + 'static {
    /// The paths a run must take. Only under Miri: natively, a run's schedules
    /// vary too much to require every path.
    #[cfg(miri)]
    const EVENTS: &'static [Event];
    fn read(&self) -> impl Deref<Target = u64>;
    fn write(&self) -> impl WriteGuard;
}

trait WriteGuard: Deref<Target = u64> {
    fn add_one(&mut self);
}

const OPS: [Op; 5] = [
    Op::Read,
    Op::Write,
    Op::ReadAcrossSwap,
    Op::Reclone,
    Op::MoveHandle,
];
const THREADS: usize = 4;
/// Each thread does at least this many passes over `OPS`, and keeps going
/// until every thread has, so that no thread's ops run alone. Miri is
/// thousands of times slower.
const PASSES: usize = if cfg!(miri) { 20 } else { 1000 };

/// The counters are Relaxed, so that they don't order the threads' accesses
/// to the lock, which would hide a race.
struct Shared {
    /// Threads that have done `PASSES` passes.
    finished: AtomicUsize,
    writes: AtomicU64,
}

/// A thread's handle, and its progress through `OPS`.
struct Thread<H: Handle> {
    handle: H,
    /// Reads never go back, and a thread sees its own writes.
    floor: u64,
    /// Each thread starts at a different op, so that the threads do different
    /// things at once.
    start: usize,
    step: usize,
    shared: Arc<Shared>,
}

impl Handle for active_standby::unsync::AsLockHandle<u64> {
    #[cfg(miri)]
    const EVENTS: &'static [Event] = coverage::UNSYNC;
    fn read(&self) -> impl Deref<Target = u64> {
        active_standby::unsync::AsLockHandle::read(self)
    }
    fn write(&self) -> impl WriteGuard {
        active_standby::unsync::AsLockHandle::write(self)
    }
}

impl Handle for Arc<active_standby::sync::AsLock<u64>> {
    #[cfg(miri)]
    const EVENTS: &'static [Event] = coverage::SYNC;
    fn read(&self) -> impl Deref<Target = u64> {
        active_standby::sync::AsLock::read(self)
    }
    fn write(&self) -> impl WriteGuard {
        active_standby::sync::AsLock::write(self)
    }
}

impl WriteGuard for active_standby::unsync::AsLockWriteGuard<'_, u64> {
    fn add_one(&mut self) {
        self.update_tables_closure(|table| *table += 1);
    }
}

impl WriteGuard for active_standby::sync::AsLockWriteGuard<'_, u64> {
    fn add_one(&mut self) {
        self.update_tables_closure(|table| *table += 1);
    }
}

impl<H: Handle> Drop for Thread<H> {
    fn drop(&mut self) {
        // Otherwise the other threads would wait for this one forever.
        if thread::panicking() {
            self.shared.finished.fetch_add(THREADS, Ordering::Relaxed);
        }
    }
}

impl<H: Handle> Thread<H> {
    /// Adds one twice, and returns what this thread reads after.
    fn write(&self) -> u64 {
        let mut guard = self.handle.write();
        guard.add_one();
        guard.add_one();
        self.shared.writes.fetch_add(1, Ordering::Relaxed);
        release_then_read(guard, &self.handle)
    }

    fn run(mut self) -> Exit {
        let steps = PASSES * OPS.len();
        loop {
            if self.step == steps {
                self.shared.finished.fetch_add(1, Ordering::Relaxed);
            }
            if self.step >= steps && self.shared.finished.load(Ordering::Relaxed) >= THREADS {
                return Self::exit(None);
            }
            let pass = self.step / OPS.len();
            let op = OPS[(self.start + self.step) % OPS.len()];
            self.step += 1;
            match op {
                Op::Read => {
                    let value = *self.handle.read();
                    self.floor = saw(self.floor, value);
                }
                Op::Write => {
                    let value = self.write();
                    self.floor = wrote(self.floor, value);
                }
                Op::Reclone => self.handle = self.handle.clone(),
                Op::MoveHandle => {
                    let next = thread::spawn(move || self.run());
                    return Self::exit(Some(next));
                }
                Op::ReadAcrossSwap => self.read_across_swap(pass),
            }
        }
    }

    fn exit(moved: Option<thread::JoinHandle<Exit>>) -> Exit {
        Exit {
            #[cfg(miri)]
            took: coverage::take(H::EVENTS)
                .into_iter()
                .filter(|&(_, count)| count > 0)
                .map(|(event, _)| event)
                .collect(),
            moved,
        }
    }

    fn read_across_swap(&mut self, pass: usize) {
        // Cloned first, since cloning an unsync handle takes the writer lock,
        // which `write` below holds.
        let spare = self.handle.clone();
        let mut write_guard = self.handle.write();
        // Taken under the writer lock, so that no other swap comes between it
        // and this one.
        let guard = self.handle.read();
        // And one through the spare's own reader, so that the next write waits
        // on two readers, which other threads' reads only sometimes add.
        let spare_guard = spare.read();
        let value = *guard;
        write_guard.add_one();
        write_guard.add_one();
        let written = *write_guard;
        drop(write_guard);
        drop(spare_guard);
        self.shared.writes.fetch_add(1, Ordering::Relaxed);
        assert_eq!(*guard, value, "the swap changed a guard's table");
        self.floor = wrote(saw(self.floor, value), written);
        // Ends the wait in each of the ways unsync's writer tells apart, in
        // turn: the guard dropped, a later guard taken, the reader dropped.
        match pass % 3 {
            0 => {
                let value = release_then_write(guard, self);
                self.floor = wrote(self.floor, value);
            }
            1 => {
                drop(guard);
                let value = *self.handle.read();
                self.floor = saw(self.floor, value);
            }
            _ => {
                drop(guard);
                self.handle = spare;
            }
        }
    }
}

/// Checks a value read against the thread's `Thread::floor`, and returns the
/// new floor. Every write adds one twice, so an odd value would be half of a
/// write's updates.
fn saw(floor: u64, value: u64) -> u64 {
    assert!(value.is_multiple_of(2), "read half of a write: {value}");
    assert!(value >= floor, "read {value} after {floor}");
    value
}

/// Checks a value written against the thread's `Thread::floor`, and returns
/// the new floor.
fn wrote(floor: u64, value: u64) -> u64 {
    assert!(value > floor, "wrote {value} after {floor}");
    value
}

/// Reads the table `guard` released while `guard` is still an argument, whose
/// references Miri protects until this returns.
fn release_then_read(guard: impl WriteGuard, handle: &impl Handle) -> u64 {
    drop(guard);
    *handle.read()
}

/// Writes the table `guard` released while `guard` is still an argument, whose
/// references Miri protects until this returns.
fn release_then_write<H: Handle>(guard: impl Deref<Target = u64>, thread: &Thread<H>) -> u64 {
    drop(guard);
    thread.write()
}

/// Runs `THREADS` threads on clones of `handle`, then checks that the tables
/// hold every write.
fn stress<H: Handle>(handle: &H) {
    let shared = Arc::new(Shared {
        finished: AtomicUsize::new(0),
        writes: AtomicU64::new(0),
    });
    let threads: Vec<_> = (0..THREADS)
        .map(|start| {
            let thread = Thread {
                handle: handle.clone(),
                floor: 0,
                start,
                step: 0,
                shared: Arc::clone(&shared),
            };
            thread::spawn(move || thread.run())
        })
        .collect();
    #[cfg(miri)]
    let mut missed = H::EVENTS.to_vec();
    for thread in threads {
        let mut next = Some(thread);
        while let Some(thread) = next {
            let exit = thread.join().unwrap();
            #[cfg(miri)]
            missed.retain(|event| !exit.took.contains(event));
            next = exit.moved;
        }
    }
    #[cfg(miri)]
    assert!(missed.is_empty(), "no thread took these paths: {missed:?}");

    let value = 2 * shared.writes.load(Ordering::Relaxed);
    assert_eq!(*handle.read(), value);
    // Swap, so that readers see the other table.
    drop(handle.write());
    assert_eq!(*handle.read(), value, "the tables diverged");
}

#[test]
fn sync() {
    // Fewer shards than threads, so that reads race both on one shard and
    // across shards.
    let lock = active_standby::sync::AsLock::with_shards(0, THREADS / 2);
    stress(&Arc::new(lock));
}

#[test]
fn unsync() {
    stress(&active_standby::unsync::AsLockHandle::new(0));
}
