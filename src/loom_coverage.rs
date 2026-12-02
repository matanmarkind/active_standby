//! Under loom, counts how often each interesting unsync protocol path is
//! taken, so the generated models in `tests/loom.rs` can check they reach
//! every one.
//!
//! The counts are per OS thread: loom runs a model's threads as coroutines on
//! the thread that called `loom::model`, so parallel tests don't mix them.

use std::cell::RefCell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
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

pub const ALL: &[Event] = &[
    Event::WriteWaitedOnMultipleReaders,
    Event::WriteBlocked,
    Event::WaitEndedOnGuardDrop,
    Event::WaitEndedOnLaterGuard,
    Event::WaitEndedOnReaderDropped,
    Event::NewReaderWhileWaitPending,
];

std::thread_local! {
    static COUNTS: RefCell<Vec<u64>> = RefCell::new(vec![0; ALL.len()]);
}

pub(crate) fn hit(event: Event) {
    COUNTS.with(|counts| counts.borrow_mut()[event as usize] += 1);
}

/// Returns and zeroes this thread's count of each event.
#[must_use]
pub fn take() -> Vec<(Event, u64)> {
    let counts =
        COUNTS.with(|counts| std::mem::replace(&mut *counts.borrow_mut(), vec![0; ALL.len()]));
    ALL.iter()
        .map(|&event| (event, counts[event as usize]))
        .collect()
}

pub fn reset() {
    let _ = take();
}
