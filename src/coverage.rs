//! Under loom and Miri, counts how often each interesting unsync protocol path
//! is taken, so that the generated loom models (`tests/loom.rs`) and the stress
//! test (`tests/stress.rs`) can check they reach every one.
//!
//! Under loom the counts are per OS thread: loom runs a model's threads as
//! coroutines on the thread that called `loom::model`, so parallel tests don't
//! mix them. Under Miri the threads are real, so the counts are global, and
//! Relaxed, so that counting doesn't order the threads and hide a race.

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

pub const ALL: [Event; 6] = [
    Event::WriteWaitedOnMultipleReaders,
    Event::WriteBlocked,
    Event::WaitEndedOnGuardDrop,
    Event::WaitEndedOnLaterGuard,
    Event::WaitEndedOnReaderDropped,
    Event::NewReaderWhileWaitPending,
];

#[cfg(loom)]
std::thread_local! {
    static COUNTS: std::cell::Cell<[u64; ALL.len()]> = const { std::cell::Cell::new([0; ALL.len()]) };
}

#[cfg(not(loom))]
static COUNTS: [std::sync::atomic::AtomicU64; ALL.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; ALL.len()];

pub(crate) fn hit(event: Event) {
    #[cfg(loom)]
    COUNTS.with(|counts| {
        let mut all = counts.get();
        all[event as usize] += 1;
        counts.set(all);
    });
    #[cfg(not(loom))]
    COUNTS[event as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Returns and zeroes the count of each event.
#[must_use]
pub fn take() -> Vec<(Event, u64)> {
    #[cfg(loom)]
    let counts = COUNTS.with(|counts| counts.replace([0; ALL.len()]));
    #[cfg(not(loom))]
    let counts = COUNTS
        .each_ref()
        .map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed));
    ALL.iter()
        .map(|&event| (event, counts[event as usize]))
        .collect()
}

pub fn reset() {
    let _ = take();
}
