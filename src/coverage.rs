//! Under loom and Miri, counts how often each interesting protocol path is
//! taken, so that the generated loom models (`tests/loom.rs`) and the stress
//! tests (`tests/stress.rs`) can check they reach every one.
//!
//! The counts are per OS thread, so that counting never orders two threads and
//! hides a race. Loom runs a model's threads as coroutines on the thread that
//! called `loom::model`, so that thread sees all of a model's counts. The
//! stress tests' threads are real, so each takes its own and passes them back
//! through `join`.

use std::cell::RefCell;

/// Each event is in exactly one of `SYNC` and `UNSYNC`, so that `NUM_EVENTS`
/// counts them all and an event indexes its count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    // sync::AsLock
    /// A read found the tables swapped after it announced itself on a shard,
    /// and retried.
    ReadRetried,
    /// A write found a reader on a shard of the standby table, and had to
    /// check it again.
    WriteWaitedOnShard,

    // unsync::AsLockHandle
    /// A write started with two or more readers to wait on.
    WriteWaitedOnMultipleReaders,
    /// A write checked the readers it waits on, and had to check again.
    WriteBlocked,
    /// A wait on a reader ended because it dropped the guard.
    WaitEndedOnGuardDrop,
    /// A wait on a reader ended after it had dropped the guard and taken
    /// another.
    WaitEndedOnLaterGuard,
    /// A wait on a reader ended because the reader was dropped.
    WaitEndedOnReaderDropped,
    /// A reader was created while the next write had readers to wait on, the
    /// only time reusing a reader's id could go wrong (see `Readers`).
    NewReaderWhileWaitPending,
}

/// The events of `sync::AsLock`.
pub const SYNC: &[Event] = &[Event::ReadRetried, Event::WriteWaitedOnShard];
/// The events of `unsync::AsLockHandle`.
pub const UNSYNC: &[Event] = &[
    Event::WriteWaitedOnMultipleReaders,
    Event::WriteBlocked,
    Event::WaitEndedOnGuardDrop,
    Event::WaitEndedOnLaterGuard,
    Event::WaitEndedOnReaderDropped,
    Event::NewReaderWhileWaitPending,
];

const NUM_EVENTS: usize = SYNC.len() + UNSYNC.len();

std::thread_local! {
    static COUNTS: RefCell<[u64; NUM_EVENTS]> = const { RefCell::new([0; NUM_EVENTS]) };
}

pub(crate) fn hit(event: Event) {
    COUNTS.with(|counts| counts.borrow_mut()[event as usize] += 1);
}

/// Returns this thread's count of each of `events`, and zeroes every count.
#[must_use]
pub fn take(events: &[Event]) -> Vec<(Event, u64)> {
    let counts =
        COUNTS.with(|counts| std::mem::replace(&mut *counts.borrow_mut(), [0; NUM_EVENTS]));
    events
        .iter()
        .map(|&event| (event, counts[event as usize]))
        .collect()
}

pub fn reset() {
    let _ = take(&[]);
}
