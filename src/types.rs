// Conditional compilation for using loom.
#[cfg(loom)]
pub(crate) use loom::hint::spin_loop;
#[cfg(loom)]
pub(crate) use loom::sync::Arc;
#[cfg(loom)]
pub(crate) use loom::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering, fence};

#[cfg(not(loom))]
pub(crate) use std::hint::spin_loop;
#[cfg(not(loom))]
pub(crate) use std::sync::Arc;
#[cfg(not(loom))]
pub(crate) use std::sync::atomic::{AtomicPtr, AtomicU16, AtomicU64, AtomicUsize, Ordering, fence};

// Wrap Mutex since loom's, std's and parking_lot's have different APIs (loom's
// and std's poison on error).
#[cfg(loom)]
type InnerMutex<T> = loom::sync::Mutex<T>;
#[cfg(loom)]
type InnerMutexGuard<'a, T> = loom::sync::MutexGuard<'a, T>;
// GenMC treats locking std's Mutex as one operation, but explores every atomic
// in parking_lot's spinning and parking, more executions than it can finish.
#[cfg(genmc)]
type InnerMutex<T> = std::sync::Mutex<T>;
#[cfg(genmc)]
type InnerMutexGuard<'a, T> = std::sync::MutexGuard<'a, T>;
#[cfg(not(any(loom, genmc)))]
type InnerMutex<T> = parking_lot::Mutex<T>;
#[cfg(not(any(loom, genmc)))]
type InnerMutexGuard<'a, T> = parking_lot::MutexGuard<'a, T>;

pub(crate) const REENTRANT: &str =
    "this thread already holds this lock's write guard, so taking it again would deadlock";

// The addresses of the `Mutex`es this thread holds, so that locking one again
// panics instead of deadlocking. The writer lock is held by write guards, which
// are `!Send`, so this list is exact. Once destroyed it is skipped, since
// accessing it would panic and abort a later thread local's destructor that
// locks; relocking there deadlocks instead.
#[cfg(not(loom))]
std::thread_local! {
    static HELD: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(loom)]
loom::thread_local! {
    static HELD: std::cell::RefCell<Vec<usize>> = std::cell::RefCell::new(Vec::new());
}

#[cfg(debug_assertions)]
pub(crate) const STALE_READ_GUARD: &str = "this thread holds a read guard taken before the last write guard was dropped, so waiting for it would deadlock";

// Each thread's live read guards, as the addresses of what the writer waits
// on (the slot) and of their table, so that waiting on one panics instead of
// deadlocking. Exact, since read guards are `!Send`. Skipped once destroyed, as
// `HELD` is.
#[cfg(all(debug_assertions, not(loom)))]
std::thread_local! {
    static READ_GUARDS: std::cell::RefCell<Vec<(usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(all(debug_assertions, loom))]
loom::thread_local! {
    static READ_GUARDS: std::cell::RefCell<Vec<(usize, usize)>> = std::cell::RefCell::new(Vec::new());
}

#[cfg(debug_assertions)]
pub(crate) fn track_read_guard(slot: usize, table: usize) {
    let _ = READ_GUARDS.try_with(|guards| guards.borrow_mut().push((slot, table)));
}

#[cfg(debug_assertions)]
pub(crate) fn untrack_read_guard(slot: usize) {
    let _ = READ_GUARDS.try_with(|guards| {
        let mut guards = guards.borrow_mut();
        let i = guards.iter().position(|&(s, _)| s == slot).unwrap();
        guards.swap_remove(i);
    });
}

/// Whether this thread holds a read guard, as `(slot, table)` (see
/// `READ_GUARDS`), for which `f` is true.
#[cfg(debug_assertions)]
pub(crate) fn holds_read_guard(f: impl Fn(usize, usize) -> bool) -> bool {
    READ_GUARDS
        .try_with(|guards| guards.borrow().iter().any(|&(slot, table)| f(slot, table)))
        .unwrap_or(false)
}

#[derive(Default)]
pub(crate) struct Mutex<T> {
    inner: InnerMutex<T>,
}

pub(crate) struct MutexGuard<'a, T> {
    inner: InnerMutexGuard<'a, T>,
    addr: usize,
}

impl<T> Mutex<T> {
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.lock_unless(|| false)
    }

    /// Like `lock`, but in debug builds, while another thread holds the
    /// mutex, also panics once `would_deadlock` returns true.
    pub fn lock_unless(&self, would_deadlock: impl Fn() -> bool) -> MutexGuard<'_, T> {
        let addr = std::ptr::from_ref(self) as usize;
        let reentrant = HELD
            .try_with(|held| held.borrow().contains(&addr))
            .unwrap_or(false);
        assert!(!reentrant, "{REENTRANT}");
        let inner = self.acquire(would_deadlock);
        let _ = HELD.try_with(|held| held.borrow_mut().push(addr));
        MutexGuard { inner, addr }
    }

    /// Rechecks `would_deadlock` every millisecond while waiting, since the
    /// holder may only start waiting on this thread after we start waiting on
    /// it.
    #[cfg(all(debug_assertions, not(any(loom, genmc))))]
    fn acquire(&self, would_deadlock: impl Fn() -> bool) -> InnerMutexGuard<'_, T> {
        loop {
            if let Some(inner) = self.inner.try_lock_for(std::time::Duration::from_millis(1)) {
                return inner;
            }
            assert!(!would_deadlock(), "{STALE_READ_GUARD}");
        }
    }

    #[cfg(not(all(debug_assertions, not(any(loom, genmc)))))]
    fn acquire(&self, _would_deadlock: impl Fn() -> bool) -> InnerMutexGuard<'_, T> {
        #[cfg(any(loom, genmc))]
        return self.inner.lock().unwrap();
        #[cfg(not(any(loom, genmc)))]
        return self.inner.lock();
    }

    pub fn new(t: T) -> Mutex<T> {
        Mutex {
            inner: InnerMutex::new(t),
        }
    }

    pub fn get_mut(&mut self) -> &mut T {
        #[cfg(any(loom, genmc))]
        return self.inner.get_mut().unwrap();
        #[cfg(not(any(loom, genmc)))]
        return self.inner.get_mut();
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        let _ = HELD.try_with(|held| {
            let mut held = held.borrow_mut();
            let i = held.iter().position(|&addr| addr == self.addr).unwrap();
            held.swap_remove(i);
        });
    }
}

impl<T> std::ops::Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> std::ops::DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

#[cfg(genmc)]
unsafe extern "Rust" {
    // Blocks the calling thread, ending the execution, if `condition` is
    // false.
    fn miri_genmc_assume(condition: bool);
}

/// How a writer waits for readers to leave a table. That usually takes
/// nanoseconds, but can take arbitrarily long: a reader may hold its guard for
/// a while, or be descheduled while holding it. Spinning through that would
/// burn a core, and on a busy machine take CPU from the very reader being waited
/// for. So `snooze` spins at first, then yields, then sleeps for exponentially
/// longer, up to 1 ms. That caps how late the writer notices a long-held guard
/// is gone at about 1 ms, for at most about a thousand wakeups per second.
///
/// While spinning, the caller re-checks after every spin hint, as std's locks
/// do before they sleep. Spinning exponentially longer between checks instead
/// was measurably slower: it overshoots the short waits that are the common
/// case.
pub(crate) struct Backoff {
    step: u32,
}

impl Backoff {
    pub(crate) fn new() -> Backoff {
        Backoff { step: 0 }
    }

    /// Wait before the caller checks again, longer each call.
    pub(crate) fn snooze(&mut self) {
        // Loom has no notion of time: each call is just a point where it may
        // switch threads.
        #[cfg(loom)]
        spin_loop();
        // SAFETY: In release builds a failed check only reads, and what ends
        // the wait stays true (epochs only grow, and ids aren't reused), so
        // the execution in which the first check passes covers this one.
        #[cfg(genmc)]
        unsafe {
            miri_genmc_assume(false);
        }
        #[cfg(not(any(loom, genmc)))]
        {
            /// Steps that are a single spin hint (std's locks also spin 100).
            const SPIN_STEPS: u32 = 100;
            /// Steps before this one yield the thread, the rest sleep.
            const YIELD_STEPS: u32 = SPIN_STEPS + 10;
            const MIN_SLEEP: std::time::Duration = std::time::Duration::from_micros(16);
            const MAX_SLEEP: std::time::Duration = std::time::Duration::from_millis(1);

            if self.step < SPIN_STEPS {
                spin_loop();
            } else if self.step < YIELD_STEPS {
                std::thread::yield_now();
            } else {
                // 16 µs, doubling each step up to 1 ms. The `min` only keeps
                // the shift from overflowing; `MAX_SLEEP` is reached long before.
                let doublings = (self.step - YIELD_STEPS).min(16);
                std::thread::sleep(MIN_SLEEP.saturating_mul(1 << doublings).min(MAX_SLEEP));
            }
        }
        self.step = self.step.saturating_add(1);
    }
}

// Loom only sees memory accesses made through its own types, but the tables are
// guarded by the primitives' own counters. On its own, loom can't tell if a
// reader and the writer use the same table at once, which is exactly the race
// the counters exist to prevent. So under loom the data is in loom's
// `UnsafeCell`, reached only through the pointers it hands out, which loom
// tracks from `read` or `write` until `end`. Loom fails the model if a read and
// a write of the same cell aren't ordered by happens-before. Outside loom the
// data is in a std `UnsafeCell`, and a handle is just the pointer.

/// Data that readers and the writer share, synchronized by the caller.
pub(crate) struct TrackedCell<T> {
    #[cfg(not(loom))]
    data: std::cell::UnsafeCell<T>,
    #[cfg(loom)]
    data: loom::cell::UnsafeCell<T>,
}

/// Shared access to a `TrackedCell`'s data, from `TrackedCell::read` to `end`.
pub(crate) struct TrackedRef<'a, T> {
    // Not a `&'a T`: a guard passed by value (e.g. to `drop`) would keep that
    // reference live until the call returns, but the writer may mutate the data
    // as soon as the guard's drop releases it. std's read guards do the same.
    #[cfg(not(loom))]
    data: std::ptr::NonNull<T>,
    // `None` after `end`, so that a deref after it fails the model.
    #[cfg(loom)]
    data: Option<loom::cell::ConstPtr<T>>,
    _data: std::marker::PhantomData<&'a T>,
}

/// Exclusive access to a `TrackedCell`'s data, from `TrackedCell::write` to
/// `end`.
pub(crate) struct TrackedMut<'a, T> {
    // Not a `&'a mut T`, for the reason on `TrackedRef::data`: readers may use
    // the data as soon as the write guard's drop swaps the tables.
    #[cfg(not(loom))]
    data: std::ptr::NonNull<T>,
    #[cfg(loom)]
    data: Option<loom::cell::MutPtr<T>>,
    _data: std::marker::PhantomData<&'a mut T>,
}

impl<T> TrackedCell<T> {
    pub(crate) fn new(data: T) -> TrackedCell<T> {
        TrackedCell {
            #[cfg(not(loom))]
            data: std::cell::UnsafeCell::new(data),
            #[cfg(loom)]
            data: loom::cell::UnsafeCell::new(data),
        }
    }

    // `track_caller` here and in `write` so that loom reports the caller's
    // location, not this one.

    /// # Safety
    ///
    /// No `TrackedMut` of this cell may be in use until the returned handle's
    /// `end`.
    #[track_caller]
    pub(crate) unsafe fn read(&self) -> TrackedRef<'_, T> {
        TrackedRef {
            #[cfg(not(loom))]
            data: std::ptr::NonNull::from(&self.data).cast(),
            #[cfg(loom)]
            data: Some(self.data.get()),
            _data: std::marker::PhantomData,
        }
    }

    /// # Safety
    ///
    /// No other handle of this cell may be in use until the returned handle's
    /// `end`.
    #[track_caller]
    pub(crate) unsafe fn write(&self) -> TrackedMut<'_, T> {
        TrackedMut {
            #[cfg(not(loom))]
            data: std::ptr::NonNull::from(&self.data).cast(),
            #[cfg(loom)]
            data: Some(self.data.get_mut()),
            _data: std::marker::PhantomData,
        }
    }
}

// Loom also records an access when a read or write ends, so `end` must come
// before the data is handed to the other side (the reader counter is released,
// or the tables are swapped), not when the guard's fields are dropped after.
//
// Loom stamps that record with the thread's clock, which only atomic ops and
// fences advance, not e.g. a mutex unlock. So `end` first advances it with an
// atomic load, or an access that ends right after an unlock would count as
// happening before it.
#[cfg_attr(
    not(loom),
    expect(clippy::unused_self, reason = "only used under loom")
)]
impl<T> TrackedRef<'_, T> {
    pub(crate) fn end(&mut self) {
        #[cfg(loom)]
        {
            AtomicUsize::new(0).load(Ordering::Relaxed);
            self.data = None;
        }
    }
}

#[cfg_attr(
    not(loom),
    expect(clippy::unused_self, reason = "only used under loom")
)]
impl<T> TrackedMut<'_, T> {
    pub(crate) fn end(&mut self) {
        #[cfg(loom)]
        {
            AtomicUsize::new(0).load(Ordering::Relaxed);
            self.data = None;
        }
    }
}

impl<T> std::ops::Deref for TrackedRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: The data outlives `'a`, and `read`'s caller guarantees no
        // writes until `end`, after which the guards no longer deref this.
        #[cfg(not(loom))]
        let data = unsafe { self.data.as_ref() };
        // SAFETY: As above.
        #[cfg(loom)]
        let data = unsafe { self.data.as_ref().expect("deref after `end`").deref() };
        data
    }
}

impl<T> std::ops::Deref for TrackedMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: The data outlives `'a`, and `write`'s caller guarantees no
        // other access until `end`, after which the guards no longer deref this.
        #[cfg(not(loom))]
        let data = unsafe { self.data.as_ref() };
        // Through the raw pointer, since `MutPtr::deref` would make a `&mut T`.
        #[cfg(loom)]
        let data = self.data.as_ref().expect("deref after `end`").with(|ptr| {
            // SAFETY: As above.
            unsafe { &*ptr }
        });
        data
    }
}

impl<T> std::ops::DerefMut for TrackedMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: As for `deref`.
        #[cfg(not(loom))]
        let data = unsafe { self.data.as_mut() };
        // SAFETY: As for `deref`.
        #[cfg(loom)]
        let data = unsafe { self.data.as_ref().expect("deref after `end`").deref() };
        data
    }
}

// SAFETY: `TrackedRef` only hands out `&T`, which is `Sync` when `T: Sync`. Its
// pointer (loom's `ConstPtr` under loom) makes it `!Sync` only because it's raw,
// and it's only used as a `&'a T`. This keeps the read guards `Sync`.
unsafe impl<T: Sync> Sync for TrackedRef<'_, T> {}

// Each thread that reads a `sync::AsLock` gets a small index, which picks its
// reader counter (shard): `thread_index & (num_shards - 1)`. The goal is to
// give concurrent readers different counters, so they don't contend.
//
// A thread claims the least used index the first time it reads and releases it
// when it exits, so exited threads' indices are reused. Threads can still end
// up sharing a shard, e.g. when more threads are alive than a lock has shards,
// or after many threads have come and gone. That is always correct; those
// threads just contend on one counter.

/// Number of distinct thread indices, and so the most shards a lock can use.
pub(crate) const NUM_THREAD_INDICES: usize = 1024;

/// Number of live threads holding each index. Only touched when a thread first
/// reads and when it exits, never on the read path, so it isn't cache padded.
/// `u16` keeps the table small (2 KiB); filling every index would take about
/// 67 million live threads.
#[cfg(not(loom))]
static THREADS_PER_INDEX: [AtomicU16; NUM_THREAD_INDICES] =
    [const { AtomicU16::new(0) }; NUM_THREAD_INDICES];

/// A thread's claimed index, released when the thread exits.
#[cfg(not(loom))]
struct ThreadIndex {
    index: usize,
    // The table the index was claimed from, and is released to.
    threads_per_index: &'static [AtomicU16],
}

#[cfg(not(loom))]
impl ThreadIndex {
    fn claim(threads_per_index: &'static [AtomicU16]) -> ThreadIndex {
        ThreadIndex {
            index: claim_thread_index(threads_per_index),
            threads_per_index,
        }
    }
}

#[cfg(not(loom))]
impl Drop for ThreadIndex {
    fn drop(&mut self) {
        release_thread_index(self.threads_per_index, self.index);
    }
}

/// Claim the lowest index with the fewest threads on it.
///
/// Panics if every index is full, which is out of reach in practice (see
/// `THREADS_PER_INDEX`).
#[cfg(not(loom))]
fn claim_thread_index(threads_per_index: &[AtomicU16]) -> usize {
    // Every access here is Relaxed: the counts only guide which shard a thread
    // reads on, and guard no data, so no other memory needs to be ordered
    // around them. They still stay exact, since each claim and release is a
    // single atomic RMW whatever its ordering. A stale load can only make the
    // CAS below fail (and rescan) or steer a thread to a busier index, which
    // costs contention but never correctness.
    loop {
        let mut best_index = 0;
        let mut best_count = u16::MAX;
        for (index, count) in threads_per_index.iter().enumerate() {
            let count = count.load(Ordering::Relaxed);
            if count < best_count {
                best_index = index;
                best_count = count;
                if count == 0 {
                    break;
                }
            }
        }
        let new_count = best_count
            .checked_add(1)
            .expect("every AsLock thread index is full");

        // Scanning and incrementing aren't atomic, so another thread may have
        // claimed this index in between; if so, rescan.
        if threads_per_index[best_index]
            .compare_exchange(best_count, new_count, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return best_index;
        }
    }
}

#[cfg(not(loom))]
fn release_thread_index(threads_per_index: &[AtomicU16], index: usize) {
    // Relaxed, as in `claim_thread_index`.
    threads_per_index[index].fetch_sub(1, Ordering::Relaxed);
}

#[cfg(not(loom))]
std::thread_local! {
    static THREAD_INDEX: ThreadIndex = ThreadIndex::claim(&THREADS_PER_INDEX);
}

#[cfg(not(loom))]
pub(crate) fn thread_index() -> usize {
    // `try_with` fails if called from another thread local's destructor after
    // this one was destroyed. Any index is correct, so fall back to 0.
    THREAD_INDEX.try_with(|i| i.index).unwrap_or(0)
}

// Loom doesn't run the allocator above, and doesn't need to. It can't: loom
// needs its own thread locals and statics, so that they reset between
// executions, and a static array of loom atomics can't be built. Scanning 1024
// atomics would also multiply the interleavings loom explores. And it needn't:
// the index only picks a shard, and any shard is correct, so nothing the
// allocator does can cause a race for loom to find. Its unit tests below cover
// it instead.
//
// Under loom, indices are handed out in order, one per thread. This also lets
// a model know which shard each of its threads uses.
#[cfg(loom)]
loom::lazy_static! {
    static ref NEXT_THREAD_INDEX: AtomicUsize = AtomicUsize::new(0);
}
#[cfg(loom)]
loom::thread_local! {
    // Relaxed: the RMW alone makes the indices unique, and they guard no data.
    static THREAD_INDEX: usize = NEXT_THREAD_INDEX.fetch_add(1, Ordering::Relaxed);
}
#[cfg(loom)]
pub(crate) fn thread_index() -> usize {
    THREAD_INDEX.with(|i| *i)
}

#[cfg(all(test, not(loom)))]
#[path = "types_test.rs"]
mod thread_index_test;

/// An update to the tables, applied once to each of the two tables.
///
/// `apply_first` runs immediately on the standby table, while the write guard
/// is held, and its return value is handed back to the caller of
/// `update_tables`. `apply_second` is stored and replayed later on the other
/// table, when the next write guard is created. Readers always see one of the
/// two tables, so both calls must leave their table in exactly the same state.
///
/// Nothing in the type system enforces this; it is a contract the implementor
/// must uphold. Any change that reaches only one table makes the tables diverge
/// silently: readers see different data depending on which table is active,
/// and every later update is applied on top of two different states. In
/// particular:
///
/// - `apply_first` and `apply_second` must make the same change, and that
///   change must be deterministic (no randomness, clocks, or outside state that
///   can differ between the two calls).
/// - The return value of `apply_first` must not be used to mutate the table.
///   The `'a` lifetime lets the return value borrow from the table, which is
///   what allows updates like `Vec::drain` to return a `Drain<'a, T>`. It also
///   allows returning `&'a mut` into the table, which the compiler accepts but
///   which breaks the tables:
///
/// ```
/// use active_standby::{sync::AsLock, UpdateTables};
///
/// // Don't do this.
/// struct FirstMut;
/// impl<'a> UpdateTables<'a, Vec<i32>, &'a mut i32> for FirstMut {
///     fn apply_first(&mut self, table: &'a mut Vec<i32>) -> &'a mut i32 {
///         &mut table[0]
///     }
///     fn apply_second(self, _table: &mut Vec<i32>) {}
/// }
///
/// let lock = AsLock::new(vec![1]);
/// *lock.write().update_tables(FirstMut) = 5; // Only one table is changed.
/// assert_eq!(*lock.read(), vec![5]);
///
/// drop(lock.write()); // Swaps the tables again.
/// assert_eq!(*lock.read(), vec![1]); // The tables have diverged.
///
/// // A test can check for this.
/// lock.compare_tables(|active, standby| assert_ne!(active, standby));
/// ```
///
/// The same goes for a return value whose `Drop` finishes the update, like the
/// `Drain` from `Vec::drain`, which puts the tail back when dropped: it must be
/// dropped, not leaked with `mem::forget`, or the first table is left
/// unfinished while `apply_second` makes the whole change.
///
/// - Avoid interior mutability (`Cell`, `RefCell`, `Mutex`, atomics, ...) in
///   the table's elements, including behind an `Arc`. Anything that can mutate
///   an element through a shared reference, or through a value cloned out of
///   the table, changes it outside of `UpdateTables`, so only one table sees
///   the change (or, with a shared `Arc`, the change happens once instead of
///   twice).
///
/// Storing `Arc<T>` elements to avoid keeping two copies of large values is
/// fine, as long as no update mutates the `T` they point to, and updates only
/// insert and remove elements.
///
/// Tests can check that updates keep the tables identical with
/// [`sync::AsLock::compare_tables`](crate::sync::AsLock::compare_tables) or
/// [`unsync::AsLockHandle::compare_tables`](crate::unsync::AsLockHandle::compare_tables).
///
/// An update may panic. If it panics partway through updating a table, that
/// table may be left half-updated, so the lock is poisoned: readers keep the
/// table they had, and every later `write` panics. A panic while holding the
/// write guard, but outside an update, doesn't poison the lock.
pub trait UpdateTables<'a, T, R> {
    fn apply_first(&mut self, table: &'a mut T) -> R;

    /// There is no default implementation that calls `apply_first`, because
    /// `apply_second` can't carry the `'a` lifetime: every update would then
    /// have its own type, and the stored updates waiting to be replayed could
    /// not be kept in a single list.
    fn apply_second(self, table: &mut T);
}

/// The write guard of either flavor, so that the updates a table supports can
/// be written once, for both, as a trait with a blanket impl:
///
/// ```
/// use active_standby::{WriteGuard, sync, unsync};
/// use std::collections::HashMap;
///
/// #[derive(Clone, Default)]
/// pub struct Scores {
///     pub total: u64,
///     by_player: HashMap<String, u64>,
/// }
///
/// impl Scores {
///     fn add(&mut self, player: String, points: u64) {
///         self.total += points;
///         *self.by_player.entry(player).or_default() += points;
///     }
/// }
///
/// pub trait ScoresWriteGuardExt: WriteGuard<Table = Scores> {
///     fn add(&mut self, player: String, points: u64) {
///         self.update_tables_with((player, points), |scores, (player, points)| {
///             scores.add(player, points);
///         });
///     }
/// }
///
/// impl<G: WriteGuard<Table = Scores>> ScoresWriteGuardExt for G {}
///
/// let lock = sync::AsLock::<Scores>::default();
/// lock.write().add("a".to_string(), 2);
/// assert_eq!(lock.read().total, 2);
///
/// let handle = unsync::AsLockHandle::<Scores>::default();
/// handle.write().add("b".to_string(), 3);
/// assert_eq!(handle.read().total, 3);
/// ```
///
/// Callers must import such a trait. If the table has a method of the same
/// name, rustc otherwise finds that one through the guard's `Deref`, and
/// reports a missing `DerefMut` rather than suggesting the import.
///
/// Only this crate's write guards can implement `WriteGuard`, so that adding a
/// method to it is a minor change:
///
/// ```compile_fail,E0277
/// struct MyGuard;
///
/// impl active_standby::WriteGuard for MyGuard {
///     type Table = ();
///
///     fn update_tables<'a, R>(
///         &'a mut self,
///         _update: impl active_standby::UpdateTables<'a, (), R> + 'static + Send,
///     ) -> R {
///         unimplemented!()
///     }
/// }
/// ```
pub trait WriteGuard: sealed::Sealed {
    /// The type of the tables this guard updates.
    type Table;

    /// See [`sync::AsLockWriteGuard::update_tables`](crate::sync::AsLockWriteGuard::update_tables).
    fn update_tables<'a, R>(
        &'a mut self,
        update: impl UpdateTables<'a, Self::Table, R> + 'static + Send,
    ) -> R;

    /// See [`sync::AsLockWriteGuard::update_tables_closure`](crate::sync::AsLockWriteGuard::update_tables_closure).
    fn update_tables_closure<R>(
        &mut self,
        update: impl Fn(&mut Self::Table) -> R + 'static + Send,
    ) -> R {
        self.update_tables_with((), move |table, ()| update(table))
    }

    /// See [`sync::AsLockWriteGuard::update_tables_with`](crate::sync::AsLockWriteGuard::update_tables_with).
    fn update_tables_with<A, R>(
        &mut self,
        args: A,
        update: impl Fn(&mut Self::Table, A) -> R + 'static + Send,
    ) -> R
    where
        A: 'static + Clone + Send,
    {
        self.update_tables(WithArgs { args, update })
    }
}

pub(crate) mod sealed {
    pub trait Sealed {}
}

struct WithArgs<A, F> {
    args: A,
    update: F,
}

impl<'a, T, A, R, F> UpdateTables<'a, T, R> for WithArgs<A, F>
where
    A: Clone,
    F: Fn(&mut T, A) -> R,
{
    fn apply_first(&mut self, table: &'a mut T) -> R {
        (self.update)(table, self.args.clone())
    }

    fn apply_second(self, table: &mut T) {
        (self.update)(table, self.args);
    }
}
