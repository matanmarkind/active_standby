//! Threads that loop over every op on one `unsync` lock, so that their
//! accesses overlap as often as possible. Miri and the sanitizers only see the
//! schedules a run happens to take, so they need many overlaps per run; the
//! loom models (`tests/loom.rs`) run each op once, since loom tries every
//! schedule. Under Miri, each seed takes different schedules.

#![cfg(not(loom))]

use active_standby::unsync::{AsLockHandle, AsLockReadGuard, AsLockWriteGuard};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

/// Something a thread does with its own handle. The first four are the ops of
/// the loom models.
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
    /// must wait for it, then ends their wait. Most bugs need a guard there,
    /// and a `Read` only leaves one when a swap lands inside it, which is rare.
    ReadAcrossSwap,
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
struct Lane {
    handle: AsLockHandle<u64>,
    /// Reads never go back, and a thread sees its own writes.
    floor: u64,
    /// Each thread starts at a different op, so that the threads do different
    /// things at once.
    start: usize,
    step: usize,
    shared: Arc<Shared>,
}

impl Drop for Lane {
    fn drop(&mut self) {
        // Otherwise the other threads would wait for this one forever.
        if thread::panicking() {
            self.shared.finished.fetch_add(THREADS, Ordering::Relaxed);
        }
    }
}

/// Checks a value read, against the thread's `Lane::floor`. Every write adds
/// one twice, so an odd value would be half of a write's updates.
fn saw(floor: &mut u64, value: u64) {
    assert!(value.is_multiple_of(2), "read half of a write: {value}");
    assert!(value >= *floor, "read {value} after {floor}");
    *floor = value;
}

/// Checks a value written, against the thread's `Lane::floor`.
fn wrote(floor: &mut u64, value: u64) {
    assert!(value > *floor, "wrote {value} after {floor}");
    *floor = value;
}

fn add_one_twice(guard: &mut AsLockWriteGuard<'_, u64>) {
    guard.update_tables_closure(|table| *table += 1);
    guard.update_tables_closure(|table| *table += 1);
}

/// Adds one twice, and returns what this thread reads after.
fn write(handle: &AsLockHandle<u64>, shared: &Shared) -> u64 {
    let mut guard = handle.write();
    add_one_twice(&mut guard);
    shared.writes.fetch_add(1, Ordering::Relaxed);
    release_then_read(guard, handle)
}

/// Drops `guard` and then reads, as callers often do, so that reading the table
/// the guard released happens while the guard is still this function's
/// argument.
fn release_then_read(guard: AsLockWriteGuard<'_, u64>, handle: &AsLockHandle<u64>) -> u64 {
    drop(guard);
    *handle.read()
}

/// Drops `guard` and then writes, as callers often do, so that writing the
/// table the guard released happens while the guard is still this function's
/// argument.
fn release_then_write(
    guard: AsLockReadGuard<'_, u64>,
    handle: &AsLockHandle<u64>,
    shared: &Shared,
) -> u64 {
    drop(guard);
    write(handle, shared)
}

fn run(mut lane: Lane) {
    loop {
        let steps = PASSES * OPS.len();
        if lane.step == steps {
            lane.shared.finished.fetch_add(1, Ordering::Relaxed);
        }
        if lane.step >= steps && lane.shared.finished.load(Ordering::Relaxed) >= THREADS {
            return;
        }
        let pass = lane.step / OPS.len();
        let op = OPS[(lane.start + lane.step) % OPS.len()];
        lane.step += 1;
        match op {
            Op::Read => {
                let value = *lane.handle.read();
                saw(&mut lane.floor, value);
            }
            Op::Write => {
                let value = write(&lane.handle, &lane.shared);
                wrote(&mut lane.floor, value);
            }
            Op::Reclone => lane.handle = lane.handle.clone(),
            Op::MoveHandle => return thread::spawn(move || run(lane)).join().unwrap(),
            Op::ReadAcrossSwap => {
                // Cloned first, since cloning takes the writer lock, which
                // `write` below holds.
                let spare = lane.handle.clone();
                let mut write_guard = lane.handle.write();
                // Taken under the writer lock, so that no other swap comes
                // between it and this one.
                let guard = lane.handle.read();
                let value = *guard;
                add_one_twice(&mut write_guard);
                let written = *write_guard;
                drop(write_guard);
                lane.shared.writes.fetch_add(1, Ordering::Relaxed);
                assert_eq!(*guard, value, "the swap changed a guard's table");
                saw(&mut lane.floor, value);
                wrote(&mut lane.floor, written);
                // Ends the wait in each of the ways the writer tells apart, in
                // turn: the guard dropped, a later guard taken, the reader
                // dropped.
                match pass % 3 {
                    0 => {
                        let value = release_then_write(guard, &lane.handle, &lane.shared);
                        wrote(&mut lane.floor, value);
                    }
                    1 => {
                        drop(guard);
                        let value = *lane.handle.read();
                        saw(&mut lane.floor, value);
                    }
                    _ => {
                        drop(guard);
                        lane.handle = spare;
                    }
                }
            }
        }
    }
}

#[test]
fn unsync() {
    let handle = AsLockHandle::new(0);
    let shared = Arc::new(Shared {
        finished: AtomicUsize::new(0),
        writes: AtomicU64::new(0),
    });
    let threads: Vec<_> = (0..THREADS)
        .map(|start| {
            let lane = Lane {
                handle: handle.clone(),
                floor: 0,
                start,
                step: 0,
                shared: Arc::clone(&shared),
            };
            thread::spawn(move || run(lane))
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }

    let value = 2 * shared.writes.load(Ordering::Relaxed);
    assert_eq!(*handle.read(), value);
    // Swap, so that readers see the other table.
    drop(handle.write());
    assert_eq!(*handle.read(), value, "the tables diverged");

    // Only under Miri: natively a run's schedules vary too much to require
    // every path.
    #[cfg(miri)]
    {
        let counts = active_standby::coverage::take();
        let missed: Vec<_> = counts.iter().filter(|(_, count)| *count == 0).collect();
        assert!(missed.is_empty(), "no thread took these paths: {missed:?}");
    }
}
